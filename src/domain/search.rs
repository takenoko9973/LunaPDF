use std::collections::BTreeMap;
use std::ops::Bound::{Excluded, Unbounded};

use super::document::{PageAnchor, PageRect, SearchMatch, SearchPageResult};

#[derive(Default)]
pub(crate) struct SearchState {
    pub(crate) query: String,
    pub(crate) generation: u64,
    pages: BTreeMap<usize, Vec<SearchMatch>>,
    match_count: usize,
    // Fenwick 木。ページごとの件数を保持し、途中のページに結果が届いても順位を求められる。
    page_counts: Vec<usize>,
    received_pages: Vec<bool>,
    pub(crate) selected: Option<SearchCursor>,
    pub(crate) completed_pages: usize,
    pub(crate) truncated: bool,
    pub(crate) in_progress: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SearchCursor {
    pub(crate) page_index: usize,
    pub(crate) match_index: usize,
}

impl SearchState {
    pub(crate) fn pages(&self) -> &BTreeMap<usize, Vec<SearchMatch>> {
        &self.pages
    }

    pub(crate) fn match_count(&self) -> usize {
        self.match_count
    }

    pub(crate) fn ordinal(&self, cursor: SearchCursor) -> Option<usize> {
        self.pages
            .get(&cursor.page_index)?
            .get(cursor.match_index)?;
        let mut ordinal = cursor.match_index + 1;
        let mut index = cursor.page_index;
        while index > 0 {
            ordinal += self.page_counts[index];
            index &= index - 1;
        }
        Some(ordinal)
    }

    pub(crate) fn record_matches(
        &mut self,
        page_index: usize,
        matches: Vec<SearchMatch>,
        page_count: usize,
    ) {
        if page_index >= page_count {
            return;
        }
        if self.page_counts.len() < page_count + 1 {
            self.page_counts.resize(page_count + 1, 0);
        }
        let count = matches.len();
        let previous_count = if matches.is_empty() {
            self.pages
                .remove(&page_index)
                .map_or(0, |matches| matches.len())
        } else {
            self.pages
                .insert(page_index, matches)
                .map_or(0, |matches| matches.len())
        };
        if self
            .selected
            .is_some_and(|cursor| cursor.page_index == page_index && cursor.match_index >= count)
        {
            self.selected = None;
        }
        if previous_count == count {
            return;
        }
        self.match_count = self.match_count - previous_count + count;
        let mut index = page_index + 1;
        while index < self.page_counts.len() {
            self.page_counts[index] = self.page_counts[index] - previous_count + count;
            index += index & index.wrapping_neg();
        }
    }

    pub(crate) fn needs_restart(&self, page_count: usize) -> bool {
        !self.query.trim().is_empty() && !self.in_progress && self.completed_pages < page_count
    }
    pub(crate) fn reset(&mut self, in_progress: bool) -> u64 {
        self.interrupt();
        self.pages.clear();
        self.match_count = 0;
        self.page_counts = Vec::new();
        self.received_pages = Vec::new();
        self.selected = None;
        self.completed_pages = 0;
        self.truncated = false;
        self.in_progress = in_progress;
        self.generation
    }

    pub(crate) fn interrupt(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.in_progress = false;
        self.generation
    }

    pub(crate) fn receive_page(
        &mut self,
        result: SearchPageResult,
        current_revision: Option<u64>,
        page_count: usize,
    ) {
        if !search_result_is_current(
            result.generation,
            self.generation,
            result.revision,
            current_revision,
        ) {
            return;
        }
        if result.page_index >= page_count {
            return;
        }
        if self.received_pages.len() < page_count {
            self.received_pages.resize(page_count, false);
        }
        if !self.received_pages[result.page_index] {
            self.received_pages[result.page_index] = true;
            self.completed_pages = self.completed_pages.saturating_add(1);
        }
        self.truncated |= result.truncated;
        self.record_matches(result.page_index, result.matches, page_count);
        if self.completed_pages >= page_count {
            self.in_progress = false;
        }
    }
}

pub(crate) fn search_page_order(current_page: usize, page_count: usize) -> Vec<usize> {
    if page_count == 0 {
        return Vec::new();
    }
    let current_page = current_page.min(page_count - 1);
    let mut pages = Vec::with_capacity(page_count);
    pages.push(current_page);
    for distance in 1..page_count {
        if let Some(page) = current_page.checked_add(distance)
            && page < page_count
        {
            pages.push(page);
        }
        if let Some(page) = current_page.checked_sub(distance) {
            pages.push(page);
        }
    }
    pages
}

pub(crate) fn next_search_match(
    pages: &BTreeMap<usize, Vec<SearchMatch>>,
    selected: Option<SearchCursor>,
    current_page: usize,
    forward: bool,
) -> Option<SearchCursor> {
    if let Some(cursor) = selected
        && let Some(matches) = pages.get(&cursor.page_index)
        && cursor.match_index < matches.len()
    {
        if forward {
            if cursor.match_index + 1 < matches.len() {
                return Some(SearchCursor {
                    match_index: cursor.match_index + 1,
                    ..cursor
                });
            }
            return first_search_cursor(pages.range((Excluded(cursor.page_index), Unbounded)))
                .or_else(|| first_search_cursor(pages.iter()));
        }
        if let Some(match_index) = cursor.match_index.checked_sub(1) {
            return Some(SearchCursor {
                match_index,
                ..cursor
            });
        }
        return last_search_cursor(pages.range(..cursor.page_index))
            .or_else(|| last_search_cursor(pages.iter()));
    }
    if forward {
        first_search_cursor(pages.range(current_page..))
            .or_else(|| first_search_cursor(pages.iter()))
    } else {
        last_search_cursor(pages.range(..=current_page))
            .or_else(|| last_search_cursor(pages.iter()))
    }
}

fn first_search_cursor<'a>(
    mut pages: impl Iterator<Item = (&'a usize, &'a Vec<SearchMatch>)>,
) -> Option<SearchCursor> {
    let (&page_index, _) = pages.find(|(_, matches)| !matches.is_empty())?;
    Some(SearchCursor {
        page_index,
        match_index: 0,
    })
}

fn last_search_cursor<'a>(
    pages: impl DoubleEndedIterator<Item = (&'a usize, &'a Vec<SearchMatch>)>,
) -> Option<SearchCursor> {
    let (&page_index, matches) = pages.rev().find(|(_, matches)| !matches.is_empty())?;
    Some(SearchCursor {
        page_index,
        match_index: matches.len() - 1,
    })
}

pub(crate) fn search_match_anchor(
    page_index: usize,
    search_match: &SearchMatch,
    page_bounds: PageRect,
) -> Option<PageAnchor> {
    let first = search_match.quads.first()?.bounds();
    let (x0, y0, x1, y1) =
        search_match
            .quads
            .iter()
            .skip(1)
            .fold(first, |(x0, y0, x1, y1), quad| {
                let bounds = quad.bounds();
                (
                    x0.min(bounds.0),
                    y0.min(bounds.1),
                    x1.max(bounds.2),
                    y1.max(bounds.3),
                )
            });
    // 全行の Quad の和集合を中央に置き、複数行のヒットを 1 つの結果として移動する。
    // クランプでページ端の PDF 座標の小さな丸め誤差を収める。
    let x = (((x0 + x1) / 2.0 - page_bounds.x0) / page_bounds.width()).clamp(0.0, 1.0);
    let y = (((y0 + y1) / 2.0 - page_bounds.y0) / page_bounds.height()).clamp(0.0, 1.0);
    (x.is_finite() && y.is_finite()).then_some(PageAnchor {
        page_index,
        page_x_fraction: x,
        page_y_fraction: y,
    })
}

pub(crate) fn search_result_is_current(
    result_generation: u64,
    current_generation: u64,
    result_revision: u64,
    current_revision: Option<u64>,
) -> bool {
    result_generation == current_generation && current_revision == Some(result_revision)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::selection::{PagePoint, PageQuad};

    #[test]
    fn search_starts_at_current_page_and_alternates_forward_and_backward() {
        assert_eq!(search_page_order(3, 7), [3, 4, 2, 5, 1, 6, 0]);
        assert!(search_page_order(0, 0).is_empty());
    }

    #[test]
    fn search_navigation_visits_each_logical_match_and_wraps() {
        let search_match = || SearchMatch { quads: Vec::new() };
        let pages = BTreeMap::from([
            (1, vec![search_match()]),
            (4, vec![search_match(), search_match()]),
            (8, vec![search_match()]),
        ]);
        let first_on_page_four = SearchCursor {
            page_index: 4,
            match_index: 0,
        };
        let second_on_page_four = SearchCursor {
            page_index: 4,
            match_index: 1,
        };

        assert_eq!(
            next_search_match(&pages, None, 4, true),
            Some(first_on_page_four)
        );
        assert_eq!(
            next_search_match(&pages, None, 4, false),
            Some(second_on_page_four)
        );
        assert_eq!(
            next_search_match(&pages, None, 0, false),
            Some(SearchCursor {
                page_index: 8,
                match_index: 0,
            })
        );
        assert_eq!(
            next_search_match(&pages, Some(first_on_page_four), 4, true),
            Some(second_on_page_four)
        );
        assert_eq!(
            next_search_match(&pages, Some(second_on_page_four), 4, false),
            Some(first_on_page_four)
        );
        assert_eq!(
            next_search_match(
                &pages,
                Some(SearchCursor {
                    page_index: 8,
                    match_index: 0,
                }),
                8,
                true,
            ),
            Some(SearchCursor {
                page_index: 1,
                match_index: 0,
            })
        );
        assert_eq!(
            next_search_match(&pages, Some(first_on_page_four), 4, false),
            Some(SearchCursor {
                page_index: 1,
                match_index: 0
            })
        );
        assert_eq!(
            next_search_match(
                &pages,
                Some(SearchCursor {
                    page_index: 1,
                    match_index: 0
                }),
                1,
                false
            ),
            Some(SearchCursor {
                page_index: 8,
                match_index: 0
            })
        );
    }

    #[test]
    fn search_counts_follow_out_of_order_and_replaced_page_results() {
        let mut search = SearchState::default();
        let cursor = SearchCursor {
            page_index: 8,
            match_index: 0,
        };
        for (page_index, count, expected_total, expected_ordinal, expected_completed) in [
            (8, 2, 2, 1, 1),
            (2, 3, 5, 4, 2),
            (0, 1, 6, 5, 3),
            (2, 1, 4, 3, 3),
            (2, 0, 3, 2, 3),
        ] {
            search.receive_page(
                SearchPageResult {
                    page_index,
                    generation: 0,
                    revision: 1,
                    matches: vec![SearchMatch { quads: Vec::new() }; count],
                    truncated: false,
                },
                Some(1),
                10,
            );
            assert_eq!(search.match_count(), expected_total);
            assert_eq!(search.ordinal(cursor), Some(expected_ordinal));
            assert_eq!(search.completed_pages, expected_completed);
        }
        assert!(!search.pages().contains_key(&2));

        let mut two_page = SearchState {
            in_progress: true,
            ..SearchState::default()
        };
        two_page.receive_page(
            SearchPageResult {
                page_index: 0,
                generation: 0,
                revision: 1,
                matches: vec![SearchMatch { quads: Vec::new() }],
                truncated: false,
            },
            Some(1),
            2,
        );
        two_page.selected = Some(SearchCursor {
            page_index: 0,
            match_index: 0,
        });
        two_page.receive_page(
            SearchPageResult {
                page_index: 0,
                generation: 0,
                revision: 1,
                matches: Vec::new(),
                truncated: false,
            },
            Some(1),
            2,
        );
        assert!(two_page.in_progress);
        assert_eq!(two_page.completed_pages, 1);
        assert_eq!(two_page.match_count(), 0);
        assert_eq!(two_page.selected, None);

        search.reset(false);
        assert_eq!(search.match_count(), 0);
        assert_eq!(search.ordinal(cursor), None);
    }

    #[test]
    fn multi_quad_search_match_uses_the_union_center() {
        let search_match = SearchMatch {
            quads: vec![
                PageQuad {
                    upper_left: PagePoint::new(10.0, 20.0),
                    upper_right: PagePoint::new(30.0, 20.0),
                    lower_left: PagePoint::new(10.0, 30.0),
                    lower_right: PagePoint::new(30.0, 30.0),
                },
                PageQuad {
                    upper_left: PagePoint::new(50.0, 60.0),
                    upper_right: PagePoint::new(70.0, 60.0),
                    lower_left: PagePoint::new(50.0, 80.0),
                    lower_right: PagePoint::new(70.0, 80.0),
                },
            ],
        };
        let bounds = crate::domain::document::PageRect {
            x0: 0.0,
            y0: 0.0,
            x1: 100.0,
            y1: 100.0,
        };

        let anchor = search_match_anchor(2, &search_match, bounds).unwrap();

        assert_eq!(anchor.page_index, 2);
        assert!((anchor.page_x_fraction - 0.4).abs() < f32::EPSILON);
        assert!((anchor.page_y_fraction - 0.5).abs() < f32::EPSILON);
    }

    #[test]
    fn stale_search_result_is_rejected_by_generation_and_revision() {
        assert!(search_result_is_current(4, 4, 2, Some(2)));
        assert!(!search_result_is_current(3, 4, 2, Some(2)));
        assert!(!search_result_is_current(4, 4, 1, Some(2)));
    }
}
