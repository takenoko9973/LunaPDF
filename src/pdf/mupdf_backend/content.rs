use std::time::Instant;

use anyhow::{Result, ensure};
use mupdf::pdf::{PdfDestination, PdfDocument, PdfObject, PdfPage};
use mupdf::text_page::SearchHitResponse;
use mupdf::{Outline, Quad, TextBlockContent, TextPageFlags};

use crate::domain::document::{OutlineItem, SearchMatch, SearchPageResult};
use crate::domain::selection::{
    GlyphSnapshot, PageLink, PageLinkTarget, PagePoint, PageQuad, SelectionSnapshot,
    TextPageSnapshot, TextSnapshotRequest, for_each_selection_quad, selected_glyphs,
    selection_text,
};
use crate::platform::external_http_url;

use super::{MuPdfBackend, page_number, page_quad_from_mupdf};

// 16,384 個の Quad で 1 ページのスナップショットを約 512 KiB に制限しながら、
// 高密度な文書を網羅する。このバイト指向の上限内では論理的なヒット境界を保持する。
const SEARCH_QUAD_CAPACITY: usize = 16_384;

impl MuPdfBackend {
    // =================================================================
    // 目次の取得
    // =================================================================
    /// 検証済みの内部ページ対象だけを含む Rust 所有の階層を返す。
    pub(in crate::pdf) fn load_outline(&self) -> Result<Vec<OutlineItem>> {
        let outlines = self.document.outlines()?;
        Ok(outlines
            .into_iter()
            .map(|outline| outline_item(outline, self.page_bounds.len()))
            .collect())
    }

    // =================================================================
    // ページ検索とテキスト選択
    // =================================================================
    /// ページ単位で検索し、ページ処理の間にフォアグラウンド描画を実行できるようにする。
    pub(in crate::pdf) fn search_page(
        &mut self,
        page_index: usize,
        query: &str,
        generation: u64,
    ) -> Result<SearchPageResult> {
        ensure!(!query.is_empty(), "cannot search for an empty string");
        page_number(page_index, self.page_bounds.len())?;
        let revision = self.revision;
        let text_page = self
            .display_list(page_index)?
            .to_text_page(TextPageFlags::empty())?;
        struct PageSearchMatches {
            matches: Vec<SearchMatch>,
            quad_count: usize,
            truncated: bool,
        }
        let mut result = PageSearchMatches {
            matches: Vec::new(),
            quad_count: 0,
            truncated: false,
        };
        text_page.search_cb(query, &mut result, |result, quads| {
            let Some(next_quad_count) = result.quad_count.checked_add(quads.len()) else {
                result.truncated = true;
                return SearchHitResponse::AbortSearch;
            };
            if next_quad_count > SEARCH_QUAD_CAPACITY {
                // メモリ境界で複数行のヒットを分割しない。部分的なヒットにすると、ナビゲーションと
                // 描画結果が一致しなくなる。
                result.truncated = true;
                return SearchHitResponse::AbortSearch;
            }
            result.quad_count = next_quad_count;
            result.matches.push(SearchMatch {
                quads: quads.iter().map(page_quad_from_mupdf).collect(),
            });
            SearchHitResponse::ContinueSearch
        })?;
        Ok(SearchPageResult {
            page_index,
            generation,
            revision,
            matches: result.matches,
            truncated: result.truncated,
        })
    }

    /// 現在表示中の 1 ページについて Rust 所有のテキストスナップショットを抽出する。
    pub(in crate::pdf) fn text_snapshot(
        &self,
        request: TextSnapshotRequest,
    ) -> Result<Option<TextPageSnapshot>> {
        // 注釈の変更がキュー済みの抽出処理を追い越すことがある。UI はリビジョンで
        // スナップショットを識別するため、古い処理は割り当て前に破棄する。
        if request.expected_revision != self.revision {
            return Ok(None);
        }
        load_text_snapshot(&self.document, request, self.page_bounds.len()).map(Some)
    }

    pub(in crate::pdf) fn select(
        &self,
        page_index: usize,
        generation: u64,
        start: PagePoint,
        end: PagePoint,
    ) -> Result<SelectionSnapshot> {
        let page = self
            .document
            .load_pdf_page(page_number(page_index, self.page_bounds.len())?)?;
        let extraction_started = Instant::now();
        let (glyphs, _) = extract_page_text(&page)?;
        let extraction_time = extraction_started.elapsed();
        // ドラッグプレビューは既にポインター位置をスナップショットの字形へ解決している。
        // ここで MuPDF の点選択を再実行すると端点の字形が除外されるため、確定表示、コピー、
        // Highlight は全て同じ範囲から導出する。
        let selected = selected_glyphs(&glyphs, start, end).unwrap_or_default();
        let mut selection_quads = Vec::new();
        for_each_selection_quad(selected, |quad| selection_quads.push(quad));

        Ok(SelectionSnapshot {
            page_index,
            generation,
            text: selection_text(selected),
            display_quads: selection_quads.clone(),
            quads: selection_quads,
            extraction_time,
        })
    }
}

// =================================================================
// 目次項目の変換
// =================================================================
fn outline_item(outline: Outline, page_count: usize) -> OutlineItem {
    let page_index = outline
        .dest
        .and_then(|destination| usize::try_from(destination.loc.page_number).ok())
        .filter(|page_index| *page_index < page_count);
    OutlineItem {
        title: outline.title,
        page_index,
        children: outline
            .down
            .into_iter()
            .map(|child| outline_item(child, page_count))
            .collect(),
    }
}

// =================================================================
// ページテキストとリンクの抽出
// =================================================================
fn load_text_snapshot(
    document: &PdfDocument,
    request: TextSnapshotRequest,
    page_count: usize,
) -> Result<TextPageSnapshot> {
    let page_index = request.page_index;
    let page = document.load_pdf_page(page_number(page_index, page_count)?)?;
    let (glyphs, mut non_text_targets) = extract_page_text(&page)?;

    let mut links = Vec::new();
    for link in page.resolved_links()? {
        let link = link?;
        let quad = page_quad_from_mupdf(&Quad::from(link.bounds));
        if let Some(PdfDestination::Page { page, .. }) = link.action.destination()
            && (*page as usize) < page_count
        {
            links.push(PageLink {
                quad,
                target: PageLinkTarget::InternalPage {
                    page_index: *page as usize,
                },
            });
        } else {
            non_text_targets.push(quad);
        }
    }

    // MuPDF の解決処理は URI の前に基底 URI を補い、PDF を指す URL を別種の
    // アクションに変換することがある。HTTP(S) の判定には注釈に記録された URI を使う。
    let page_ctm = page.ctm()?;
    for annotation in page.link_annotations()? {
        let annotation = annotation?;
        let Ok(bounds) = annotation.rect(Some(&page_ctm)) else {
            continue;
        };
        if let Some(url) = link_annotation_http_url(&annotation.into_inner())? {
            links.push(PageLink {
                quad: page_quad_from_mupdf(&Quad::from(bounds)),
                target: PageLinkTarget::ExternalUrl(url),
            });
        }
    }
    for widget in page.widgets() {
        non_text_targets.push(page_quad_from_mupdf(&Quad::from(
            widget.annotation().bounds()?,
        )));
    }

    Ok(TextPageSnapshot {
        page_index,
        revision: request.expected_revision,
        glyphs,
        links,
        non_text_targets,
    })
}

fn extract_page_text(page: &PdfPage) -> Result<(Vec<GlyphSnapshot>, Vec<PageQuad>)> {
    // 空のフラグで MuPDF 標準の抽出ベースラインを記録する。Typst 固有のバウンディングボックス
    // 調整には、まず文書化された比較が必要である。
    let text_page = page.to_text_page(TextPageFlags::empty())?;
    let structured = text_page.structured();
    let mut glyphs = Vec::new();
    let mut image_quads = Vec::new();
    let mut line_index = 0;

    for block in structured.blocks {
        match block.content {
            TextBlockContent::Text { lines } => {
                for line in lines {
                    glyphs.extend(line.chars.into_iter().map(|character| GlyphSnapshot {
                        character: character.ch,
                        quad: page_quad_from_mupdf(&character.quad),
                        line_index,
                    }));
                    line_index += 1;
                }
            }
            TextBlockContent::Image { .. } => {
                image_quads.push(page_quad_from_mupdf(&Quad::from(block.bounds)));
            }
            TextBlockContent::Other => {}
        }
    }
    Ok((glyphs, image_quads))
}

fn link_annotation_http_url(annotation: &PdfObject) -> Result<Option<String>> {
    if annotation.get_dict("Dest")?.is_some() {
        return Ok(None);
    }
    let action = if let Some(action) = annotation.get_dict("A")? {
        Some(action)
    } else if let Some(additional) = annotation.get_dict("AA")? {
        match additional.get_dict("D")? {
            Some(action) => Some(action),
            None => additional.get_dict("U")?,
        }
    } else {
        None
    };
    let Some(action) = action else {
        return Ok(None);
    };
    let is_uri = action
        .get_dict("S")?
        .and_then(|kind| kind.as_name().ok())
        .is_some_and(|kind| kind == b"URI");
    if !is_uri {
        return Ok(None);
    }
    let uri = action
        .get_dict("URI")?
        .and_then(|value| value.as_bytes().ok());
    Ok(uri
        .as_deref()
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .and_then(external_http_url)
        .map(str::to_owned))
}

#[cfg(test)]
#[path = "tests/content.rs"]
mod tests;
