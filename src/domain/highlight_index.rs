use std::collections::BTreeMap;

use super::annotation::{AnnotationSummary, HighlightIndexBatch, HighlightIndexRequest};

// リリース性能マトリクスでは、8 ページが最初の結果とキャンセル境界を最短にし、
// 全体のスキャン時間も増やさなかった。
pub(crate) const HIGHLIGHT_INDEX_BATCH_PAGES: usize = 8;

pub(crate) struct HighlightIndexState {
    pub(crate) generation: u64,
    pub(crate) revision: Option<u64>,
    pub(crate) total_pages: usize,
    pub(crate) pages: BTreeMap<usize, Vec<AnnotationSummary>>,
    pub(crate) in_flight: Option<HighlightIndexRequest>,
    pub(crate) refresh_page: Option<usize>,
    pub(crate) started: bool,
    pub(crate) error: Option<String>,
}

impl HighlightIndexState {
    pub(crate) fn initialize(&mut self, revision: u64, total_pages: usize) {
        self.started = true;
        self.revision = Some(revision);
        self.total_pages = total_pages;
    }

    pub(crate) fn reset(&mut self, revision: u64, total_pages: usize) -> Option<u64> {
        if !self.started {
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        self.revision = Some(revision);
        self.total_pages = total_pages;
        self.pages.clear();
        self.in_flight = None;
        self.refresh_page = None;
        self.error = None;
        Some(self.generation)
    }

    pub(crate) fn refresh(
        &mut self,
        page_index: usize,
        revision: u64,
        total_pages: usize,
    ) -> Option<u64> {
        if !self.started {
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        self.revision = Some(revision);
        self.total_pages = total_pages;
        self.pages
            .retain(|indexed_page, _| *indexed_page < total_pages);
        self.pages.remove(&page_index);
        self.in_flight = None;
        self.refresh_page = (page_index < total_pages).then_some(page_index);
        self.error = None;
        Some(self.generation)
    }

    pub(crate) fn cancel(&mut self) -> Option<u64> {
        self.refresh_page = None;
        if !self.started {
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        self.in_flight = None;
        Some(self.generation)
    }
}

impl Default for HighlightIndexState {
    fn default() -> Self {
        Self {
            generation: 1,
            revision: None,
            total_pages: 0,
            pages: BTreeMap::new(),
            in_flight: None,
            refresh_page: None,
            started: false,
            error: None,
        }
    }
}

pub(crate) fn next_highlight_index_request(
    index: &HighlightIndexState,
) -> Option<HighlightIndexRequest> {
    if !index.started || index.in_flight.is_some() || index.error.is_some() {
        return None;
    }
    let revision = index.revision?;
    let (first_page, page_count) = if let Some(page_index) = index.refresh_page {
        (page_index, 1)
    } else {
        let first_page =
            (0..index.total_pages).find(|page_index| !index.pages.contains_key(page_index))?;
        let page_count = (first_page..index.total_pages)
            .take_while(|page_index| !index.pages.contains_key(page_index))
            .take(HIGHLIGHT_INDEX_BATCH_PAGES)
            .count();
        (first_page, page_count)
    };
    Some(HighlightIndexRequest {
        generation: index.generation,
        expected_revision: revision,
        first_page,
        page_count,
    })
}

/// 保留中の要求と完全に一致する応答の場合だけページ行を置き換える。
pub(crate) fn apply_highlight_index_batch(
    index: &mut HighlightIndexState,
    batch: HighlightIndexBatch,
) -> bool {
    let request = HighlightIndexRequest {
        generation: batch.generation,
        expected_revision: batch.revision,
        first_page: batch
            .pages
            .first()
            .map_or(batch.total_pages, |page| page.page_index),
        page_count: batch.pages.len(),
    };
    let current = index.in_flight == Some(request)
        && index.generation == batch.generation
        && index.revision == Some(batch.revision)
        && index.total_pages == batch.total_pages;
    if !current {
        return false;
    }

    index.in_flight = None;
    for page in batch.pages {
        if index.refresh_page == Some(page.page_index) {
            index.refresh_page = None;
        }
        index.pages.insert(page.page_index, page.highlights);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn highlight_index_batches_only_the_first_contiguous_missing_pages() {
        let mut state = HighlightIndexState {
            started: true,
            revision: Some(7),
            total_pages: 40,
            ..HighlightIndexState::default()
        };

        let first = next_highlight_index_request(&state).unwrap();
        assert_eq!(first.first_page, 0);
        assert_eq!(first.page_count, HIGHLIGHT_INDEX_BATCH_PAGES);

        for page_index in 0..HIGHLIGHT_INDEX_BATCH_PAGES {
            state.pages.insert(page_index, Vec::new());
        }
        state
            .pages
            .insert(HIGHLIGHT_INDEX_BATCH_PAGES + 2, Vec::new());
        let second = next_highlight_index_request(&state).unwrap();
        assert_eq!(second.first_page, HIGHLIGHT_INDEX_BATCH_PAGES);
        assert_eq!(second.page_count, 2);
    }

    #[test]
    fn edited_highlight_page_is_refreshed_as_one_page_batch() {
        let mut state = HighlightIndexState {
            generation: 4,
            revision: Some(8),
            total_pages: 100,
            refresh_page: Some(73),
            started: true,
            ..HighlightIndexState::default()
        };
        state.pages.insert(0, Vec::new());

        let request = next_highlight_index_request(&state).unwrap();

        assert_eq!(
            request,
            HighlightIndexRequest {
                generation: 4,
                expected_revision: 8,
                first_page: 73,
                page_count: 1,
            }
        );
    }

    #[test]
    fn highlight_index_replaces_repeated_pages_and_rejects_stale_batches() {
        let request = HighlightIndexRequest {
            generation: 3,
            expected_revision: 7,
            first_page: 0,
            page_count: 1,
        };
        let mut state = HighlightIndexState {
            generation: 3,
            revision: Some(7),
            total_pages: 2,
            in_flight: Some(request),
            started: true,
            ..HighlightIndexState::default()
        };
        let page = crate::domain::annotation::HighlightIndexPage {
            page_index: 0,
            highlights: Vec::new(),
            scan_time: Duration::ZERO,
        };

        assert!(apply_highlight_index_batch(
            &mut state,
            HighlightIndexBatch {
                generation: 3,
                revision: 7,
                total_pages: 2,
                pages: vec![page.clone()],
            }
        ));
        assert_eq!(state.pages.len(), 1);

        state.in_flight = Some(request);
        assert!(apply_highlight_index_batch(
            &mut state,
            HighlightIndexBatch {
                generation: 3,
                revision: 7,
                total_pages: 2,
                pages: vec![page],
            }
        ));
        assert_eq!(state.pages.len(), 1);

        state.in_flight = Some(HighlightIndexRequest {
            generation: 4,
            ..request
        });
        assert!(!apply_highlight_index_batch(
            &mut state,
            HighlightIndexBatch {
                generation: 3,
                revision: 7,
                total_pages: 2,
                pages: Vec::new(),
            }
        ));
        assert_eq!(state.pages.len(), 1);
    }
}
