use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result, anyhow, ensure};
use mupdf::color::AnnotationColor;
use mupdf::pdf::{
    AnnotationFlags, AnnotationQuadPoints, Encryption, PdfAnnotation, PdfAnnotationType,
    PdfDocument, PdfWriteOptions, Permission, WidgetType,
};
use mupdf::{Point, Quad};

use crate::domain::annotation::{
    AnnotationDeleteRequest, AnnotationId, AnnotationKind, AnnotationPageRequest,
    AnnotationPageSnapshot, AnnotationSnapshot, AnnotationSummary, AnnotationUpdateRequest,
    HighlightIndexBatch, HighlightIndexPage, HighlightIndexRequest, PdfAnnotationColor,
};
use crate::domain::document::{EditAction, HighlightCapability};
use crate::domain::selection::{PagePoint, PageQuad};

use super::{MuPdfBackend, load_page_bounds, page_number, page_quad_from_mupdf};

// PDF の数値オブジェクトは増分更新のシリアライズ時に座標を丸めることがある。
// PDF ポイントの 100 分の 1 は対応するズーム範囲の表示ピクセル精度を下回りつつ、
// 実質的に異なる Quad は検出できる。
const PDF_COORDINATE_TOLERANCE: f32 = 0.01;

// PDF ライターは正規化した色と不透明度の数値を丸めることがある。1000 分の 1 は
// 8 ビットチャネルの 1 段階を下回りつつ、目に見える置換は検出できる。
const PDF_PROPERTY_TOLERANCE: f32 = 0.001;

#[derive(Clone, Debug)]
pub(super) struct PendingEdit {
    action: EditAction,
    undo: UndoEdit,
    expected: ExpectedAnnotationMutation,
}

#[derive(Clone, Debug)]
enum UndoEdit {
    DeleteCreatedAnnotation(AnnotationId),
    RestoreDocument(Vec<u8>),
}

#[derive(Clone, Debug)]
enum ExpectedAnnotationMutation {
    Present(ExpectedAnnotationState),
    Absent(AnnotationId),
}

#[derive(Clone, Debug)]
struct ExpectedAnnotationState {
    id: AnnotationId,
    quads: Vec<PageQuad>,
    contents: String,
    color: Option<PdfAnnotationColor>,
    opacity: f32,
}

impl MuPdfBackend {
    // =================================================================
    // ページ注釈とハイライト一覧の取得
    // =================================================================
    /// リビジョンに束縛された 1 ページ分の編集可能な注釈メタデータを読み取る。
    pub(in crate::pdf) fn annotation_page(
        &self,
        request: AnnotationPageRequest,
    ) -> Result<Option<AnnotationPageSnapshot>> {
        if request.expected_revision != self.revision {
            return Ok(None);
        }
        let page = self
            .document
            .load_pdf_page(page_number(request.page_index, self.page_bounds.len())?)?;
        let document_allows_edits = self.highlight_capability.is_allowed();
        let mut annotations = Vec::new();
        for annotation in page.annotations() {
            let Some(summary) =
                annotation_summary(request.page_index, &annotation, document_allows_edits)?
            else {
                continue;
            };
            annotations.push(AnnotationSnapshot {
                id: summary.id,
                kind: summary.kind,
                quads: annotation
                    .quad_points()?
                    .iter()
                    .map(page_quad_from_mupdf)
                    .collect(),
                contents: summary.contents,
                color: summary.color,
                opacity: annotation.opacity()?,
                can_edit_contents: summary.can_edit_contents,
                can_edit_color: summary.can_edit_color,
                can_delete: summary.can_delete,
            });
        }
        Ok(Some(AnnotationPageSnapshot {
            page_index: request.page_index,
            revision: self.revision,
            annotations,
        }))
    }

    /// 永続的な Highlight リスト用に、上限付きでリビジョンに束縛されたバッチを読み取る。
    ///
    /// サイドバーの行は PDF 注釈の Quad を描画しないため、形状は意図的に省略する。
    /// バッチをページ単位に制限してキャンセル遅延を抑える。
    pub(in crate::pdf) fn highlight_index_batch(
        &self,
        request: HighlightIndexRequest,
    ) -> Result<Option<HighlightIndexBatch>> {
        if request.expected_revision != self.revision {
            return Ok(None);
        }
        ensure!(
            request.page_count > 0,
            "Highlight index batch must contain at least one page"
        );
        let last_page = request
            .first_page
            .checked_add(request.page_count)
            .context("Highlight index batch page range overflowed")?;
        ensure!(
            last_page <= self.page_bounds.len(),
            "Highlight index batch exceeds the document page count"
        );

        let document_allows_edits = self.highlight_capability.is_allowed();
        let mut pages = Vec::with_capacity(request.page_count);
        for page_index in request.first_page..last_page {
            let started_at = Instant::now();
            let page = self
                .document
                .load_pdf_page(page_number(page_index, self.page_bounds.len())?)?;
            let mut highlights = Vec::new();
            for annotation in page.annotations() {
                if let Some(summary) =
                    annotation_summary(page_index, &annotation, document_allows_edits)?
                {
                    highlights.push(summary);
                }
            }
            pages.push(HighlightIndexPage {
                page_index,
                highlights,
                scan_time: started_at.elapsed(),
            });
        }

        Ok(Some(HighlightIndexBatch {
            generation: request.generation,
            revision: self.revision,
            total_pages: self.page_bounds.len(),
            pages,
        }))
    }

    // =================================================================
    // 注釈の作成・更新・削除
    // =================================================================
    /// メモリ上に 1 つの Highlight を作成し、座標や順序を調べずにこの操作を Undo するために
    /// 必要な MuPDF の正確な識別子を返す。
    pub(in crate::pdf) fn create_highlight(
        &mut self,
        page_index: usize,
        quads: &[PageQuad],
    ) -> Result<EditAction> {
        ensure!(!quads.is_empty(), "cannot highlight an empty selection");
        ensure!(
            self.highlight_capability.is_allowed(),
            "Highlight editing is disabled: {}",
            self.highlight_capability
                .restriction()
                .expect("a disallowed capability has a reason")
        );
        let page_number = page_number(page_index, self.page_bounds.len())?;
        let annotation_quads = quads.iter().map(mupdf_quad_from_page).collect::<Vec<_>>();
        let mut page = self.document.load_pdf_page(page_number)?;
        let mut annotation =
            page.add_highlight_annotation(AnnotationQuadPoints::new(annotation_quads))?;
        annotation.set_color(AnnotationColor::Rgb {
            red: 1.0,
            green: 1.0,
            blue: 0.0,
        })?;
        let annotation_xref = annotation.xref()?;
        // PDF の xref は正の間接オブジェクト番号であり、0 ではアプリケーション所有の注釈を
        // Undo 用に安定して識別できない。
        ensure!(
            annotation_xref > 0,
            "MuPDF returned an invalid xref for the created Highlight"
        );
        annotation.update()?;
        page.update()?;
        let annotation_id = AnnotationId {
            page_index,
            xref: annotation_xref,
        };
        let action = EditAction::CreateHighlight {
            page_index,
            annotation_xref,
        };
        let expected = expected_annotation_state_from_annotation(annotation_id, &annotation)?;
        self.pending_edits.push(PendingEdit {
            action: action.clone(),
            undo: UndoEdit::DeleteCreatedAnnotation(annotation_id),
            expected: ExpectedAnnotationMutation::Present(expected),
        });
        self.display_list = None;
        self.revision += 1;
        Ok(action)
    }

    /// 正確なリビジョンに束縛された 1 つの注釈 xref の対応フィールドを更新する。
    pub(in crate::pdf) fn update_annotation(
        &mut self,
        request: AnnotationUpdateRequest,
    ) -> Result<EditAction> {
        ensure!(
            request.expected_revision == self.revision,
            "annotation update revision is stale"
        );
        ensure!(
            request.contents.is_some() || request.color.is_some(),
            "annotation update contains no changed fields"
        );
        ensure!(
            self.highlight_capability.is_allowed(),
            "annotation editing is disabled: {}",
            self.highlight_capability
                .restriction()
                .expect("a disallowed capability has a reason")
        );
        let flags = self.validate_highlight_target(request.id)?;
        let properties_locked =
            flags.intersects(AnnotationFlags::IS_READ_ONLY | AnnotationFlags::IS_LOCKED);
        let contents_locked =
            properties_locked || flags.contains(AnnotationFlags::IS_LOCKED_CONTENTS);
        ensure!(
            request.contents.is_none() || !contents_locked,
            "annotation Contents is locked"
        );
        ensure!(
            request.color.is_none() || !properties_locked,
            "annotation color is locked"
        );

        let undo_document = self.document_snapshot_for_undo()?;
        if let Err(error) = self.apply_annotation_update(&request) {
            return self.rollback_failed_mutation(undo_document, error);
        }
        let expected = match self.expected_annotation_state(request.id) {
            Ok(expected) => expected,
            Err(error) => return self.rollback_failed_mutation(undo_document, error),
        };
        self.display_list = None;
        self.revision += 1;
        let action = EditAction::UpdateAnnotation {
            annotation_id: request.id,
            revision_after: self.revision,
        };
        self.pending_edits.push(PendingEdit {
            action: action.clone(),
            undo: UndoEdit::RestoreDocument(undo_document),
            expected: ExpectedAnnotationMutation::Present(expected),
        });
        Ok(action)
    }

    /// 正確なリビジョンに束縛された 1 つの注釈を削除し、正確な Undo スナップショットを保持する。
    pub(in crate::pdf) fn delete_annotation(
        &mut self,
        request: AnnotationDeleteRequest,
    ) -> Result<EditAction> {
        ensure!(
            request.expected_revision == self.revision,
            "annotation delete revision is stale"
        );
        ensure!(
            self.highlight_capability.is_allowed(),
            "annotation deletion is disabled: {}",
            self.highlight_capability
                .restriction()
                .expect("a disallowed capability has a reason")
        );
        let flags = self.validate_highlight_target(request.id)?;
        ensure!(
            !flags.intersects(AnnotationFlags::IS_READ_ONLY | AnnotationFlags::IS_LOCKED),
            "annotation deletion is locked"
        );

        let undo_document = self.document_snapshot_for_undo()?;
        if let Err(error) = self.apply_annotation_delete(request.id) {
            return self.rollback_failed_mutation(undo_document, error);
        }
        self.display_list = None;
        self.revision += 1;
        let action = EditAction::DeleteAnnotation {
            annotation_id: request.id,
            revision_after: self.revision,
        };
        self.pending_edits.push(PendingEdit {
            action: action.clone(),
            undo: UndoEdit::RestoreDocument(undo_document),
            expected: ExpectedAnnotationMutation::Absent(request.id),
        });
        Ok(action)
    }

    fn validate_highlight_target(&self, id: AnnotationId) -> Result<AnnotationFlags> {
        ensure!(id.xref > 0, "annotation xref must be positive");
        let page_number = page_number(id.page_index, self.page_bounds.len())?;
        let page = self.document.load_pdf_page(page_number)?;
        for annotation in page.annotations() {
            if annotation.xref()? != id.xref {
                continue;
            }
            ensure!(
                annotation.r#type()? == PdfAnnotationType::Highlight,
                "annotation xref {} is not a Highlight",
                id.xref
            );
            return Ok(annotation.flags()?);
        }
        Err(anyhow!(
            "Highlight xref {} was not found on page {}",
            id.xref,
            id.page_index + 1
        ))
    }

    fn apply_annotation_update(&mut self, request: &AnnotationUpdateRequest) -> Result<()> {
        let page_number = page_number(request.id.page_index, self.page_bounds.len())?;
        let mut page = self.document.load_pdf_page(page_number)?;
        for mut annotation in page.annotations() {
            if annotation.xref()? != request.id.xref {
                continue;
            }
            if let Some(contents) = &request.contents {
                annotation.set_contents(contents)?;
            }
            if let Some(color) = request.color {
                annotation.set_color(annotation_color_to_mupdf(color))?;
            }
            annotation.update()?;
            page.update()?;
            return Ok(());
        }
        Err(anyhow!(
            "Highlight xref {} disappeared before update",
            request.id.xref
        ))
    }

    fn apply_annotation_delete(&mut self, id: AnnotationId) -> Result<()> {
        let page_number = page_number(id.page_index, self.page_bounds.len())?;
        let mut page = self.document.load_pdf_page(page_number)?;
        for annotation in page.annotations() {
            if annotation.xref()? != id.xref {
                continue;
            }
            page.delete_annotation(annotation)?;
            page.update()?;
            return Ok(());
        }
        Err(anyhow!(
            "Highlight xref {} disappeared before deletion",
            id.xref
        ))
    }

    fn expected_annotation_state(&self, id: AnnotationId) -> Result<ExpectedAnnotationState> {
        let page_number = page_number(id.page_index, self.page_bounds.len())?;
        let page = self.document.load_pdf_page(page_number)?;
        for annotation in page.annotations() {
            if annotation.xref()? != id.xref {
                continue;
            }
            ensure!(
                annotation.r#type()? == PdfAnnotationType::Highlight,
                "annotation xref {} changed type after mutation",
                id.xref
            );
            return expected_annotation_state_from_annotation(id, &annotation);
        }
        Err(anyhow!(
            "Highlight xref {} disappeared after mutation",
            id.xref
        ))
    }

    // =================================================================
    // 注釈編集のロールバックと取り消し
    // =================================================================
    /// 保存されていないアプリケーション編集のうち、最新のものだけを Undo する。
    ///
    /// Create は正確な xref で反転する。Update と delete は変更前の PDF スナップショットを
    /// 復元し、不完全なアプリケーションモデルから外部の外観ストリームやメタデータを再構築
    /// しない。
    pub(in crate::pdf) fn undo(&mut self, action: EditAction) -> Result<()> {
        let pending = self
            .pending_edits
            .last()
            .context("there is no unsaved application edit to undo")?;
        ensure!(
            pending.action == action,
            "edit action is not the latest unsaved application edit"
        );
        let undo = pending.undo.clone();
        match undo {
            UndoEdit::DeleteCreatedAnnotation(id) => {
                self.validate_highlight_target(id)?;
                self.apply_annotation_delete(id)?;
            }
            UndoEdit::RestoreDocument(bytes) => {
                self.restore_document_snapshot(&bytes)?;
            }
        }
        self.pending_edits.pop();
        self.display_list = None;
        self.revision += 1;
        Ok(())
    }

    fn document_snapshot_for_undo(&self) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        let mut options = PdfWriteOptions::default();
        options
            .set_incremental(false)
            // Undo 用バイト列では現在のセキュリティ設定を保持する必要がある。ライターの
            // デフォルトオプションではスナップショットから暗号化が除去される。
            .set_encryption(Encryption::Keep);
        self.document
            .write_to_with_options(&mut bytes, options)
            .context("failed to snapshot the PDF before annotation mutation")?;
        Ok(bytes)
    }

    fn restore_document_snapshot(&mut self, bytes: &[u8]) -> Result<()> {
        let document = PdfDocument::from_bytes(bytes)
            .context("failed to reopen the pre-mutation PDF snapshot")?;
        let page_bounds = load_page_bounds(&document)?;
        ensure!(
            page_bounds.len() == self.page_bounds.len(),
            "undo snapshot page count changed"
        );
        self.document = document;
        self.page_bounds = page_bounds;
        self.display_list = None;
        // メモリを基盤とする復元済みドキュメントでは MuPDF のパス関連増分ライターを安全に
        // 使用できないため、次の保存では検証済みの全書き換えを使う必要がある。
        self.incremental_association_lost = true;
        Ok(())
    }

    fn rollback_failed_mutation(
        &mut self,
        undo_document: Vec<u8>,
        mutation_error: anyhow::Error,
    ) -> Result<EditAction> {
        match self.restore_document_snapshot(&undo_document) {
            Ok(()) => Err(mutation_error),
            Err(rollback_error) => Err(anyhow!(
                "{mutation_error:#}; additionally failed to restore the pre-mutation PDF: {rollback_error:#}"
            )),
        }
    }
}

// =================================================================
// ハイライト編集可否の判定
// =================================================================
pub(super) fn determine_highlight_capability(
    document: &PdfDocument,
    path: &Path,
) -> Result<HighlightCapability> {
    let file_is_read_only = fs::metadata(path)?.permissions().readonly();
    let annotation_allowed = document.permissions().contains(Permission::ANNOTATE);
    let has_signed_signature = document_has_signed_signature(document)?;
    Ok(highlight_capability_from_constraints(
        file_is_read_only,
        annotation_allowed,
        has_signed_signature,
    ))
}

fn highlight_capability_from_constraints(
    file_is_read_only: bool,
    annotation_allowed: bool,
    has_signed_signature: bool,
) -> HighlightCapability {
    // これらのチェックは、ユーザーが最も直接対処できる制限の順に並べている。
    // 保存戦略が全ファイル一時コピーを検証してアトミック置換するため、増分非対応のドキュメントも
    // 編集可能なままである。
    if file_is_read_only {
        HighlightCapability::ReadOnlyFile
    } else if !annotation_allowed {
        HighlightCapability::AnnotationPermissionDenied
    } else if has_signed_signature {
        HighlightCapability::SignedDocument
    } else {
        HighlightCapability::Allowed
    }
}

fn document_has_signed_signature(document: &PdfDocument) -> Result<bool> {
    let page_count =
        usize::try_from(document.page_count()?).context("MuPDF returned a negative page count")?;
    for page_index in 0..page_count {
        let page = document.load_pdf_page(page_number(page_index, page_count)?)?;
        for widget in page.widgets() {
            if widget.r#type()? == WidgetType::Signature && widget.is_signed()? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

// =================================================================
// 注釈情報と色・四角形の変換
// =================================================================
fn annotation_summary(
    page_index: usize,
    annotation: &PdfAnnotation,
    document_allows_edits: bool,
) -> Result<Option<AnnotationSummary>> {
    if annotation.r#type()? != PdfAnnotationType::Highlight {
        return Ok(None);
    }
    let xref = annotation.xref()?;
    ensure!(
        xref > 0,
        "MuPDF returned an invalid xref for an existing Highlight"
    );
    let flags = annotation.flags()?;
    let properties_locked =
        flags.intersects(AnnotationFlags::IS_READ_ONLY | AnnotationFlags::IS_LOCKED);
    let contents_locked = properties_locked || flags.contains(AnnotationFlags::IS_LOCKED_CONTENTS);
    Ok(Some(AnnotationSummary {
        id: AnnotationId { page_index, xref },
        kind: AnnotationKind::Highlight,
        contents: annotation_contents(annotation)?.to_owned(),
        color: annotation_color(annotation)?,
        can_edit_contents: document_allows_edits && !contents_locked,
        can_edit_color: document_allows_edits && !properties_locked,
        can_delete: document_allows_edits && !properties_locked,
    }))
}

fn annotation_contents(annotation: &PdfAnnotation) -> Result<&str> {
    // PDF では Contents を省略できるが、アプリケーションの注釈境界は所有 String を使う。
    // 欠損と空文字をここで一度だけ正規化し、一覧・編集・保存後検証の解釈を一致させる。
    Ok(annotation.contents()?.unwrap_or_default())
}

fn annotation_color(annotation: &PdfAnnotation) -> Result<Option<PdfAnnotationColor>> {
    Ok(annotation.color()?.map(annotation_color_from_mupdf))
}

fn expected_annotation_state_from_annotation(
    id: AnnotationId,
    annotation: &PdfAnnotation,
) -> Result<ExpectedAnnotationState> {
    Ok(ExpectedAnnotationState {
        id,
        quads: annotation
            .quad_points()?
            .iter()
            .map(page_quad_from_mupdf)
            .collect(),
        contents: annotation_contents(annotation)?.to_owned(),
        color: annotation_color(annotation)?,
        opacity: annotation.opacity()?,
    })
}

fn annotation_color_from_mupdf(color: AnnotationColor) -> PdfAnnotationColor {
    match color {
        AnnotationColor::Gray(gray) => PdfAnnotationColor::Gray(gray),
        AnnotationColor::Rgb { red, green, blue } => PdfAnnotationColor::Rgb { red, green, blue },
        AnnotationColor::Cmyk {
            cyan,
            magenta,
            yellow,
            key,
        } => PdfAnnotationColor::Cmyk {
            cyan,
            magenta,
            yellow,
            key,
        },
    }
}

fn annotation_color_to_mupdf(color: PdfAnnotationColor) -> AnnotationColor {
    match color {
        PdfAnnotationColor::Gray(gray) => AnnotationColor::Gray(gray),
        PdfAnnotationColor::Rgb { red, green, blue } => AnnotationColor::Rgb { red, green, blue },
        PdfAnnotationColor::Cmyk {
            cyan,
            magenta,
            yellow,
            key,
        } => AnnotationColor::Cmyk {
            cyan,
            magenta,
            yellow,
            key,
        },
    }
}

fn mupdf_quad_from_page(quad: &PageQuad) -> Quad {
    Quad::new(
        Point::new(quad.upper_left.x, quad.upper_left.y),
        Point::new(quad.upper_right.x, quad.upper_right.y),
        Point::new(quad.lower_left.x, quad.lower_left.y),
        Point::new(quad.lower_right.x, quad.lower_right.y),
    )
}

// =================================================================
// 保存後の注釈編集結果の検証
// =================================================================
pub(super) fn highlight_count(document: &PdfDocument) -> Result<usize> {
    let page_count =
        usize::try_from(document.page_count()?).context("MuPDF returned a negative page count")?;
    let mut count = 0;
    for page_index in 0..page_count {
        let page = document.load_pdf_page(page_number(page_index, page_count)?)?;
        for annotation in page.annotations() {
            if annotation.r#type()? == PdfAnnotationType::Highlight {
                count += 1;
            }
        }
    }
    Ok(count)
}

pub(super) fn verify_pending_annotations(
    document: &PdfDocument,
    pending_edits: &[PendingEdit],
) -> Result<()> {
    let mut verified_ids = HashSet::new();
    for pending in pending_edits.iter().rev() {
        let id = match &pending.expected {
            ExpectedAnnotationMutation::Present(state) => state.id,
            ExpectedAnnotationMutation::Absent(id) => *id,
        };
        // 保存されていない複数の操作が 1 つの注釈を対象にできる。最新の期待状態だけが最終 PDF を
        // 表し、以前のエントリは LIFO Undo のためだけに残るため、同時状態として検証してはならない。
        if verified_ids.insert(id) {
            verify_annotation_mutation(document, &pending.expected)?;
        }
    }
    Ok(())
}

fn verify_annotation_mutation(
    document: &PdfDocument,
    expected: &ExpectedAnnotationMutation,
) -> Result<()> {
    let id = match expected {
        ExpectedAnnotationMutation::Present(state) => state.id,
        ExpectedAnnotationMutation::Absent(id) => *id,
    };
    let page_count =
        usize::try_from(document.page_count()?).context("MuPDF returned a negative page count")?;
    let page = document.load_pdf_page(page_number(id.page_index, page_count)?)?;
    for annotation in page.annotations() {
        if annotation.xref()? != id.xref {
            continue;
        }
        match expected {
            ExpectedAnnotationMutation::Absent(_) => {
                return Err(anyhow!(
                    "saved PDF still contains deleted annotation xref {} on page {}",
                    id.xref,
                    id.page_index + 1
                ));
            }
            ExpectedAnnotationMutation::Present(state) => {
                ensure!(
                    annotation.r#type()? == PdfAnnotationType::Highlight,
                    "saved annotation xref {} changed type",
                    id.xref
                );
                let actual_quads = annotation.quad_points()?;
                ensure!(
                    actual_quads.len() == state.quads.len()
                        && actual_quads
                            .iter()
                            .zip(&state.quads)
                            .all(|(actual, expected)| quad_matches(actual, expected)),
                    "saved annotation xref {} changed Quad geometry",
                    id.xref
                );
                ensure!(
                    annotation_contents(&annotation)? == state.contents,
                    "saved annotation xref {} changed Contents",
                    id.xref
                );
                let color = annotation_color(&annotation)?;
                ensure!(
                    annotation_colors_match(color, state.color),
                    "saved annotation xref {} changed color",
                    id.xref
                );
                ensure!(
                    (annotation.opacity()? - state.opacity).abs() <= PDF_PROPERTY_TOLERANCE,
                    "saved annotation xref {} changed opacity",
                    id.xref
                );
                return Ok(());
            }
        }
    }
    match expected {
        ExpectedAnnotationMutation::Present(_) => Err(anyhow!(
            "saved PDF does not contain annotation xref {} on page {}",
            id.xref,
            id.page_index + 1
        )),
        ExpectedAnnotationMutation::Absent(_) => Ok(()),
    }
}

fn annotation_colors_match(
    actual: Option<PdfAnnotationColor>,
    expected: Option<PdfAnnotationColor>,
) -> bool {
    match (actual, expected) {
        (None, None) => true,
        (Some(PdfAnnotationColor::Gray(actual)), Some(PdfAnnotationColor::Gray(expected))) => {
            property_matches(actual, expected)
        }
        (
            Some(PdfAnnotationColor::Rgb {
                red: actual_red,
                green: actual_green,
                blue: actual_blue,
            }),
            Some(PdfAnnotationColor::Rgb {
                red: expected_red,
                green: expected_green,
                blue: expected_blue,
            }),
        ) => {
            property_matches(actual_red, expected_red)
                && property_matches(actual_green, expected_green)
                && property_matches(actual_blue, expected_blue)
        }
        (
            Some(PdfAnnotationColor::Cmyk {
                cyan: actual_cyan,
                magenta: actual_magenta,
                yellow: actual_yellow,
                key: actual_key,
            }),
            Some(PdfAnnotationColor::Cmyk {
                cyan: expected_cyan,
                magenta: expected_magenta,
                yellow: expected_yellow,
                key: expected_key,
            }),
        ) => {
            property_matches(actual_cyan, expected_cyan)
                && property_matches(actual_magenta, expected_magenta)
                && property_matches(actual_yellow, expected_yellow)
                && property_matches(actual_key, expected_key)
        }
        _ => false,
    }
}

fn property_matches(actual: f32, expected: f32) -> bool {
    (actual - expected).abs() <= PDF_PROPERTY_TOLERANCE
}

fn quad_matches(actual: &Quad, expected: &PageQuad) -> bool {
    point_matches(&actual.ul, expected.upper_left)
        && point_matches(&actual.ur, expected.upper_right)
        && point_matches(&actual.ll, expected.lower_left)
        && point_matches(&actual.lr, expected.lower_right)
}

fn point_matches(actual: &Point, expected: PagePoint) -> bool {
    (actual.x - expected.x).abs() <= PDF_COORDINATE_TOLERANCE
        && (actual.y - expected.y).abs() <= PDF_COORDINATE_TOLERANCE
}

#[cfg(test)]
#[path = "tests/annotations.rs"]
mod tests;
