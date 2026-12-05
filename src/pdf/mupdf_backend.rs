use std::fs;
use std::path::PathBuf;
#[cfg(debug_assertions)]
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use mupdf::pdf::PdfDocument;
use mupdf::{DisplayList, Quad};

use crate::domain::document::{DocumentInfo, DocumentVersion, HighlightCapability, PageRect};
use crate::domain::lifecycle::same_file_identity;
use crate::domain::selection::{PagePoint, PageQuad};

use self::annotations::{PendingEdit, determine_highlight_capability, highlight_count};
use self::file_version::stable_open_version;

mod annotations;
mod content;
mod file_version;
mod raster;
mod save;
#[cfg(test)]
mod tests;

pub(crate) use file_version::{read_document_version, read_optional_document_version};

pub(in crate::pdf) struct MuPdfBackend {
    path: PathBuf,
    document: PdfDocument,
    page_bounds: Vec<PageRect>,
    version: DocumentVersion,
    #[cfg(debug_assertions)]
    open_time: Duration,
    revision: u64,
    highlight_capability: HighlightCapability,
    pending_edits: Vec<PendingEdit>,
    display_list: Option<CachedDisplayList>,
    // バイト列から開いた復旧用ドキュメントは元のパスと安全に関連付けられないため、
    // 検証に成功して新しいパス関連ドキュメントを設定するまでは、再試行にも全書き換えの
    // 経路を使う。
    incremental_association_lost: bool,
}

struct CachedDisplayList {
    page_index: usize,
    revision: u64,
    list: DisplayList,
}

impl MuPdfBackend {
    // =================================================================
    // 文書を開く・再読み込み・参照先の更新
    // =================================================================
    /// PDF を開き、所有ワーカー上で軽量なページ形状を読み取る。
    pub(in crate::pdf) fn open(path: PathBuf) -> Result<Self> {
        let version_before_open = read_document_version(&path)?;
        // 通常表示では MuPDF にパスを渡さない。Windows ではその FILE* が rename を拒否する
        // ため、検証済みのバイト列を所有して開き、ファイルハンドルの寿命をこの読み取りだけにする。
        let bytes =
            fs::read(&path).with_context(|| format!("failed to read PDF: {}", path.display()))?;
        // 起動時間はデバッグ表示専用なので、リリースでは計測自体を省く。
        #[cfg(debug_assertions)]
        let open_started = Instant::now();
        let document = PdfDocument::from_bytes(&bytes)
            .with_context(|| format!("failed to open PDF: {}", path.display()))?;
        ensure!(
            !document.needs_password()?,
            "PDF requires a password; password-protected documents are not supported"
        );
        let page_bounds = load_page_bounds(&document)?;
        ensure!(!page_bounds.is_empty(), "PDF contains no pages");
        let highlight_capability = determine_highlight_capability(&document, &path)?;
        let version_after_open = read_document_version(&path)?;
        let version = stable_open_version(version_before_open, version_after_open)?;
        #[cfg(debug_assertions)]
        let open_time = open_started.elapsed();

        Ok(Self {
            path,
            document,
            page_bounds,
            version,
            #[cfg(debug_assertions)]
            open_time,
            revision: 0,
            highlight_capability,
            pending_edits: Vec::new(),
            display_list: None,
            incremental_association_lost: true,
        })
    }

    /// 外部更新を完全に検証してから入れ替える。失敗時は呼び出し側の表示を維持する。
    pub(in crate::pdf) fn reload(&mut self, path: PathBuf) -> Result<DocumentInfo> {
        let mut replacement = Self::open(path)?;
        replacement.revision = self.revision.wrapping_add(1);
        let info = replacement.info()?;
        *self = replacement;
        Ok(info)
    }

    /// 同一 file identity を保った名前変更だけを新しい保存先へ反映する。
    pub(in crate::pdf) fn rebind_path(&mut self, path: PathBuf) -> Result<DocumentInfo> {
        let previous_path = self.path.clone();
        let previous_version = self.version;
        let version = read_document_version(&path)?;
        ensure!(
            same_file_identity(version, previous_version),
            "the renamed path does not identify the open PDF"
        );
        self.path = path;
        // rename と同時に内容が再生成された場合は、パスだけを先に追従させる。
        // ここで新しいメタデータを確定すると、UIが安定性を確認する前に旧表示を
        // 新版として扱ってしまうため、同じversionの場合だけ更新する。
        if version == previous_version {
            self.version = version;
        }
        match self.info() {
            Ok(info) => Ok(info),
            Err(error) => {
                self.path = previous_path;
                self.version = previous_version;
                Err(error.context("failed to build document info after path rebind"))
            }
        }
    }
    // =================================================================
    // 文書情報
    // =================================================================
    pub(in crate::pdf) fn info(&self) -> Result<DocumentInfo> {
        Ok(DocumentInfo {
            path: self.path.clone(),
            page_bounds: self.page_bounds.clone(),
            #[cfg(any(debug_assertions, test))]
            highlight_count: highlight_count(&self.document)?,
            #[cfg(any(debug_assertions, test))]
            can_save_incrementally: self.should_save_incrementally(),
            highlight_capability: self.highlight_capability,
            // MuPDF は Undo 操作後も xref の `dirty` ビットを保持する。アプリケーションの
            // `dirty` 状態は有効な編集ログに従わせ、LIFO で全て Undo したときに古いビットを
            // 信頼せずクリーンなタブへ戻せるようにする。
            dirty: !self.pending_edits.is_empty(),
            revision: self.revision,
            #[cfg(debug_assertions)]
            open_time: self.open_time,
            #[cfg(debug_assertions)]
            physical_memory_bytes: physical_memory_bytes(),
            version: self.version,
        })
    }

    // =================================================================
    // ページの表示リスト
    // =================================================================
    fn display_list(&mut self, page_index: usize) -> Result<&DisplayList> {
        let cache_is_current = self.display_list.as_ref().is_some_and(|cached| {
            cached.page_index == page_index && cached.revision == self.revision
        });
        if !cache_is_current {
            let page_number = page_number(page_index, self.page_bounds.len())?;
            let page = self.document.load_pdf_page(page_number)?;
            let list = page.to_display_list(true)?;
            self.display_list = Some(CachedDisplayList {
                page_index,
                revision: self.revision,
                list,
            });
        }
        Ok(&self
            .display_list
            .as_ref()
            .expect("display list was populated above")
            .list)
    }
}

// =================================================================
// ページ境界・座標の変換
// =================================================================
fn load_page_bounds(document: &PdfDocument) -> Result<Vec<PageRect>> {
    let page_count =
        usize::try_from(document.page_count()?).context("MuPDF returned a negative page count")?;
    let mut page_bounds = Vec::with_capacity(page_count);
    for page_index in 0..page_count {
        let page = document.load_pdf_page(page_number(page_index, page_count)?)?;
        // MuPDF の Page::bounds は PDF の継承可能な /Rotate (0/90/180/270) を反映する。
        // したがって印刷候補の追加回転は、この最終表示寸法に対する0/90/270だけでよく、
        // intrinsic Rotate=180 を追加候補として二重に適用してはならない。
        let bounds = page.bounds()?;
        page_bounds.push(PageRect {
            x0: bounds.x0,
            y0: bounds.y0,
            x1: bounds.x1,
            y1: bounds.y1,
        });
    }
    Ok(page_bounds)
}

fn page_number(page_index: usize, page_count: usize) -> Result<i32> {
    ensure!(
        page_index < page_count,
        "page index {page_index} is outside the document's {page_count} pages"
    );
    i32::try_from(page_index).context("page index exceeds MuPDF's supported range")
}

fn page_quad_from_mupdf(quad: &Quad) -> PageQuad {
    PageQuad {
        upper_left: PagePoint::new(quad.ul.x, quad.ul.y),
        upper_right: PagePoint::new(quad.ur.x, quad.ur.y),
        lower_left: PagePoint::new(quad.ll.x, quad.ll.y),
        lower_right: PagePoint::new(quad.lr.x, quad.lr.y),
    }
}

// =================================================================
// 診断情報
// =================================================================
#[cfg(any(debug_assertions, test))]
fn physical_memory_bytes() -> Option<usize> {
    memory_stats::memory_stats().map(|stats| stats.physical_mem)
}
