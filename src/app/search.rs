use std::sync::Arc;

use super::*;
use crate::domain::document::SearchPageResult;
use crate::domain::search::{
    SearchCursor, next_search_match, search_match_anchor, search_page_order,
};

impl PrototypeApp {
    pub(super) fn begin_search(&mut self, index: usize) {
        let query = self.documents[index].search.query.trim().to_owned();
        if query.is_empty() {
            self.cancel_search(index);
            return;
        }
        let Some(page_count) = self.documents[index]
            .info
            .as_ref()
            .map(|info| info.page_bounds.len())
        else {
            return;
        };
        let current_page = self.documents[index].view.current_page;
        let query: Arc<str> = Arc::from(query);
        let tab = &mut self.documents[index];
        let generation = tab.search.reset(true);
        if !tab.send(DocumentCommand::SetSearchGeneration(generation)) {
            tab.search.in_progress = false;
            tab.error = Some(
                "検索を開始できません。文書処理が停止しているため、タブを開き直してください。"
                    .to_owned(),
            );
            return;
        }
        for page_index in search_page_order(current_page, page_count) {
            let _queued = tab.send(DocumentCommand::SearchPage {
                page_index,
                query: Arc::clone(&query),
                generation,
            });
        }
        self.status = format!("Searching {page_count} pages…");
    }

    pub(super) fn cancel_search(&mut self, index: usize) {
        let tab = &mut self.documents[index];
        let generation = tab.search.reset(false);
        let _queued = tab.send(DocumentCommand::SetSearchGeneration(generation));
        tab.search_ime_composing = false;
    }

    pub(super) fn navigate_search(&mut self, index: usize, forward: bool) {
        let current_page = self.documents[index].view.current_page;
        let cursor = next_search_match(
            self.documents[index].search.pages(),
            self.documents[index].search.selected,
            current_page,
            forward,
        );
        if let Some(cursor) = cursor {
            let anchor = search_match_anchor_for_cursor(&self.documents[index], cursor);
            let ordinal = self.documents[index].search.ordinal(cursor);
            let tab = &mut self.documents[index];
            tab.search.selected = Some(cursor);
            if let Some(anchor) = anchor {
                tab.jump_to_search_match(anchor);
            } else {
                tab.jump_to_page(cursor.page_index);
            }
            self.status = ordinal.map_or_else(
                || format!("Search result on page {}", cursor.page_index + 1),
                |ordinal| format!("Search result {ordinal} on page {}", cursor.page_index + 1),
            );
        }
    }

    pub(super) fn receive_search_page(&mut self, index: usize, result: SearchPageResult) {
        let tab = &mut self.documents[index];
        let current_revision = tab.info.as_ref().map(|info| info.revision);
        let page_count = tab.info.as_ref().map_or(0, |info| info.page_bounds.len());
        tab.search
            .receive_page(result, current_revision, page_count);
    }
}

fn search_match_anchor_for_cursor(
    document: &DocumentTab,
    cursor: SearchCursor,
) -> Option<PageAnchor> {
    let page_bounds = document
        .info
        .as_ref()?
        .page_bounds
        .get(cursor.page_index)
        .copied()?;
    let search_match = document
        .search
        .pages()
        .get(&cursor.page_index)?
        .get(cursor.match_index)?;
    search_match_anchor(cursor.page_index, search_match, page_bounds)
}

pub(super) fn search_query_id(document_id: u64) -> Id {
    Id::new(("pdf-search-query", document_id))
}
