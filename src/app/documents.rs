use super::*;
use crate::domain::annotation::HighlightIndexBatch;
use crate::domain::highlight_index::{apply_highlight_index_batch, next_highlight_index_request};
use crate::domain::lifecycle::stable_external_version;
use crate::domain::selection::PagePoint;
use crate::domain::tabs::OpenTabResult;
use std::path::Path;

// N-05 はプロセスの安定目標を 512 MiB と定める。サスペンドはこの上限を超えた後だけ
// 許可し、通常のタブ切り替えでは文書を保持する。
const RESIDENT_MEMORY_SUSPEND_THRESHOLD_BYTES: usize = 512 * 1_024 * 1_024;
pub(super) const RESIDENT_MEMORY_SAMPLE_INTERVAL: Duration = Duration::from_secs(1);

impl DocumentTab {
    // =================================================================
    // 文書タブの初期化
    // =================================================================
    #[cfg(test)]
    pub(super) fn new(
        document_id: u64,
        path: PathBuf,
        last_selected_sequence: u64,
        restored_view: Option<SessionView>,
    ) -> Self {
        Self::new_with_defaults(
            document_id,
            path,
            last_selected_sequence,
            restored_view,
            DisplayMode::Continuous,
            ZoomMode::FitWidth,
        )
    }

    fn new_with_defaults(
        document_id: u64,
        path: PathBuf,
        last_selected_sequence: u64,
        restored_view: Option<SessionView>,
        default_display_mode: DisplayMode,
        default_zoom_mode: ZoomMode,
    ) -> Self {
        let restoring_from_session = restored_view.is_some();
        Self {
            document_id,
            service: Some(DocumentService::spawn(path)),
            state: DocumentState::Opening,
            last_selected_sequence,
            info: None,
            continuous_layout: ContinuousLayoutCache::default(),
            error: None,
            outline: None,
            outline_requested: false,
            outline_in_flight: false,
            tile_state: DocumentTileState::new(),
            text_snapshots: HashMap::new(),
            pending_text_snapshots: HashSet::new(),
            failed_text_snapshots: HashSet::new(),
            wanted_text_snapshots: HashSet::new(),
            annotation_pages: HashMap::new(),
            pending_annotation_pages: HashSet::new(),
            failed_annotation_pages: HashSet::new(),
            wanted_annotation_pages: HashSet::new(),
            highlight_index: HighlightIndexState::default(),
            pending_highlight_refresh_page: None,
            selection: None,
            selection_generation: 0,
            selection_requests_in_flight: VecDeque::new(),
            invalidated_selection_requests: VecDeque::new(),
            pending_edits: 0,
            edit_history: Vec::new(),
            undo_in_flight: false,
            save_in_flight: false,
            print_in_flight: false,
            thumbnails: HashMap::new(),
            pending_thumbnails: HashSet::new(),
            failed_thumbnails: HashSet::new(),
            thumbnail_generation: 1,
            search: SearchState::default(),
            search_ime_composing: false,
            page_input: "1".to_owned(),
            page_input_error: None,
            view: restored_view.map_or_else(
                || ViewState::with_defaults(default_display_mode, default_zoom_mode),
                ViewState::from_session,
            ),
            #[cfg(debug_assertions)]
            render_performance: RenderPerformance::default(),
            #[cfg(debug_assertions)]
            initial_display_render: diagnostics::DisplayRenderState::Pending,
            restoring_from_session,
            external_candidate: None,
            external_conflict: None,
            reload_in_flight: false,
            discard_reload_in_flight: false,
            save_as: SaveAsState::Idle,
            failed_external_version: None,
            resume_expected_version: None,
            external_resume_in_flight: false,
            pending_rebind_path: None,
            rename_scan_in_flight: false,
        }
    }

    // =================================================================
    // ワーカーとの通信と文書のサスペンド
    // =================================================================
    pub(super) fn send(&self, command: DocumentCommand) -> bool {
        self.service
            .as_ref()
            .is_some_and(|service| service.send(command))
    }

    pub(super) fn has_active_work(&self) -> bool {
        if matches!(self.state, DocumentState::Opening | DocumentState::Saving) {
            return true;
        }
        let page_display_work = [
            !self.tile_state.pending.is_empty(),
            !self.pending_text_snapshots.is_empty(),
            !self.pending_annotation_pages.is_empty(),
            !self.pending_thumbnails.is_empty(),
            self.view
                .autoscroll
                .is_some_and(|state| state.requested_offset.is_some()),
        ]
        .into_iter()
        .any(|pending| pending);
        let highlight_refresh_ready =
            self.highlight_index.refresh_page.is_some() && self.highlight_index.error.is_none();
        let pending_highlight_work = self.highlight_index.in_flight.is_some()
            || highlight_refresh_ready
            || self.pending_highlight_refresh_page.is_some();
        [
            page_display_work,
            pending_highlight_work,
            self.has_active_selection_request(),
            self.outline_in_flight,
            self.search.in_progress,
            self.pending_edits > 0,
            self.undo_in_flight,
            self.is_saving(),
            self.is_printing(),
            self.reload_in_flight,
        ]
        .into_iter()
        .any(|active| active)
    }

    pub(super) fn mark_worker_disconnected(&mut self) {
        // チャネル切断後に完了イベントは届かない。応答待ちのフラグをすべて解除し、
        // クローズと復旧操作を利用可能にする。
        self.cancel_highlight_index_work();
        self.pending_highlight_refresh_page = None;
        self.tile_state.clear_requests();
        self.pending_text_snapshots.clear();
        self.wanted_text_snapshots.clear();
        self.pending_edits = 0;
        self.pending_annotation_pages.clear();
        self.pending_thumbnails.clear();
        self.search.in_progress = false;
        self.outline_request_failed();
        self.clear_selection_tracking();
        self.undo_in_flight = false;
        self.save_in_flight = false;
        self.print_in_flight = false;
        self.reload_in_flight = false;
        self.discard_reload_in_flight = false;
        self.save_as = SaveAsState::Idle;
        self.external_resume_in_flight = false;
        self.pending_rebind_path = None;
        self.rename_scan_in_flight = false;
        if self.state != DocumentState::Error {
            self.error = Some(
                "文書処理が予期せず終了しました。タブを閉じ、PDFを開き直してください。".to_owned(),
            );
            self.state = DocumentState::Error;
        }
        self.service = None;
    }

    fn is_suspendable(&self) -> bool {
        // 印刷中のタブを破棄すると完了受信器も失われ、UI が印刷処理中だと永久に
        // 誤認するためである。
        self.state == DocumentState::ReadyClean
            && !self.has_unsaved_changes()
            && !self.is_printing()
            && self.pending_rebind_path.is_none()
    }

    pub(super) fn suspend(&mut self) {
        self.cancel_highlight_index_work();
        self.pending_highlight_refresh_page = None;
        self.cancel_outline_request();
        self.clear_selection_tracking();
        self.invalidate_rendering();
        self.invalidate_text_snapshots();
        self.invalidate_annotation_pages();
        self.tile_state.cache.clear();
        self.tile_state.last_complete_tile_identities.clear();
        self.continuous_layout = ContinuousLayoutCache::default();
        self.thumbnail_generation = self.thumbnail_generation.wrapping_add(1);
        self.pending_thumbnails.clear();
        self.failed_thumbnails.clear();
        self.thumbnails.clear();
        let generation = self.search.interrupt();
        let _queued = self.send(DocumentCommand::SetSearchGeneration(generation));
        self.service = None;
        self.state = DocumentState::Suspended;
    }

    pub(super) fn resume_version_for_activation(&self) -> Option<DocumentVersion> {
        if self.external_candidate.is_some() {
            return stable_external_version(self.external_candidate);
        }
        self.resume_expected_version
            .or_else(|| self.info.as_ref().map(|info| info.version))
    }

    pub(super) fn resume(&mut self, path: PathBuf, expected_version: DocumentVersion) {
        self.resume_expected_version = Some(expected_version);
        self.service = Some(DocumentService::resume(path, expected_version));
        self.state = DocumentState::Opening;
        self.invalidate_rendering();
        // 再開したワーカーは generation 0 で開始する。キャッシュ済みインデックスの継続が
        // キューに届く前に、保持していたタブのトークンを設定する。
        self.reconnect_highlight_index();
    }

    // =================================================================
    // 保存・印刷・未保存の編集状態
    // =================================================================
    pub(super) fn is_saving(&self) -> bool {
        document_save_blocks_close(self.save_in_flight)
            || !matches!(self.save_as, SaveAsState::Idle)
            || self.pending_rebind_path.is_some()
    }

    pub(super) fn is_printing(&self) -> bool {
        self.print_in_flight
    }

    pub(super) fn blocks_close(&self) -> bool {
        self.is_saving() || self.is_printing()
    }

    pub(super) fn has_unsaved_changes(&self) -> bool {
        self.state == DocumentState::ReadyDirty
            || self.state == DocumentState::Saving
            || self.pending_edits > 0
            || !self.edit_history.is_empty()
            || self.info.as_ref().is_some_and(|info| info.dirty)
    }

    // =================================================================
    // 文書ワーカーへの操作の受付条件
    // =================================================================
    fn can_send_undo_or_print(&self) -> bool {
        if self.is_reloading_or_saving_as() || self.is_printing() || self.save_in_flight {
            return false;
        }
        self.service.is_some()
    }

    pub(super) fn can_undo(&self) -> bool {
        !self.edit_history.is_empty() && !self.undo_in_flight && self.can_send_undo_or_print()
    }

    pub(super) fn can_print(&self) -> bool {
        // Saving の表示状態が残っていても、保存が進行中かどうかは別に判定する。
        let opened = matches!(
            self.state,
            DocumentState::ReadyClean | DocumentState::ReadyDirty | DocumentState::Saving
        );
        opened && self.info.is_some() && self.can_send_undo_or_print()
    }

    pub(super) fn can_create_highlight(&self) -> bool {
        if self.is_reloading_or_saving_as() || self.is_printing() {
            return false;
        }
        self.info
            .as_ref()
            .is_some_and(|info| info.highlight_capability.is_allowed())
            && self
                .selection
                .as_ref()
                .is_some_and(|selection| !selection.quads.is_empty())
    }

    pub(super) fn blocks_annotation_update(&self) -> bool {
        // 別名保存がエディターの確定を待っている間は、注釈の更新を受け付ける。
        self.reload_in_flight || matches!(self.save_as, SaveAsState::Saving(_))
    }

    // =================================================================
    // ページタイルの要求・取り消し・表示結果の保持
    // =================================================================
    pub(super) fn prepare_tiles(&mut self, requests: Vec<TileRequest>) {
        let tile_state = &mut self.tile_state;
        let service = self.service.as_ref();
        tile_state.update_requests(self.document_id, &requests, service);

        #[cfg(debug_assertions)]
        {
            let cache_hit = tile_state
                .visible
                .iter()
                .any(|key| tile_state.cache.contains_key(key));
            let prefetch_used = tile_state.visible.iter().any(|key| {
                tile_state
                    .cache
                    .get(key)
                    .is_some_and(|cached| cached.was_prefetched)
            });
            self.render_performance.note_page_cache_state(
                self.view.current_page,
                cache_hit,
                prefetch_used,
            );
            if tile_state.has_complete_visible_tiles()
                && self.initial_display_render == diagnostics::DisplayRenderState::Pending
            {
                self.initial_display_render = diagnostics::DisplayRenderState::Succeeded;
            }
        }

        tile_state.queue_requests(self.document_id, requests, service);
    }

    pub(super) fn invalidate_rendering(&mut self) -> usize {
        #[cfg(debug_assertions)]
        {
            self.initial_display_render = diagnostics::DisplayRenderState::Pending;
        }
        self.tile_state.invalidate(self.service.as_ref())
    }

    // =================================================================
    // サムネイルの要求と無効化
    // =================================================================
    pub(super) fn request_thumbnail(&mut self, page_index: usize, key: ThumbnailCacheKey) {
        if self.thumbnails.contains_key(&key)
            || self.pending_thumbnails.contains(&key)
            || self.failed_thumbnails.contains(&key)
        {
            return;
        }
        let request = ThumbnailRequest {
            page_index,
            max_pixel_width: key.max_pixel_width,
            max_pixel_height: key.max_pixel_height,
            generation: self.thumbnail_generation,
            expected_revision: key.revision,
        };
        if self.send(DocumentCommand::LoadThumbnail(request)) {
            self.pending_thumbnails.insert(key);
        }
    }

    pub(super) fn invalidate_thumbnails(&mut self) -> Vec<ThumbnailCacheKey> {
        self.thumbnail_generation = self.thumbnail_generation.wrapping_add(1);
        self.pending_thumbnails.clear();
        self.failed_thumbnails.clear();
        let keys = self.thumbnails.keys().copied().collect();
        self.thumbnails.clear();
        keys
    }

    // =================================================================
    // テキストスナップショットの要求と無効化
    // =================================================================
    pub(super) fn prepare_text_snapshots(
        &mut self,
        page_indices: impl Iterator<Item = usize>,
        revision: u64,
    ) {
        let wanted = page_indices
            .map(|page_index| TextSnapshotKey {
                page_index,
                revision,
            })
            .collect::<HashSet<_>>();
        let canceled = self
            .pending_text_snapshots
            .iter()
            .filter(|key| !wanted.contains(key))
            .copied()
            .collect::<Vec<_>>();
        for key in canceled {
            self.pending_text_snapshots.remove(&key);
            self.cancel_text_snapshot(key);
        }
        self.text_snapshots.retain(|key, _| wanted.contains(key));
        retain_visible_text_failures(&mut self.failed_text_snapshots, &mut self.error, &wanted);
        self.wanted_text_snapshots = wanted;

        let requests = self
            .wanted_text_snapshots
            .iter()
            .filter(|key| {
                !self.text_snapshots.contains_key(key)
                    && !self.pending_text_snapshots.contains(key)
                    && !self.failed_text_snapshots.contains(key)
            })
            .copied()
            .collect::<Vec<_>>();
        for key in requests {
            let request = TextSnapshotRequest {
                page_index: key.page_index,
                expected_revision: key.revision,
            };
            if self.send(DocumentCommand::LoadTextSnapshot(request)) {
                self.pending_text_snapshots.insert(key);
            }
        }
    }

    pub(super) fn invalidate_text_snapshots(&mut self) {
        self.text_snapshots.clear();
        let pending = self.pending_text_snapshots.drain().collect::<Vec<_>>();
        for key in pending {
            self.cancel_text_snapshot(key);
        }
        self.failed_text_snapshots.clear();
        self.wanted_text_snapshots.clear();
    }

    fn cancel_text_snapshot(&self, key: TextSnapshotKey) {
        if let Some(service) = &self.service {
            service.cancel_text_snapshot(&TextSnapshotRequest {
                page_index: key.page_index,
                expected_revision: key.revision,
            });
        }
    }

    // =================================================================
    // テキスト選択の要求と追跡
    // =================================================================
    pub(super) fn request_selection(
        &mut self,
        page_index: usize,
        start: PagePoint,
        end: PagePoint,
    ) {
        self.selection_generation = self.selection_generation.wrapping_add(1);
        let generation = self.selection_generation;
        let queued = self.send(DocumentCommand::Select {
            page_index,
            generation,
            start,
            end,
        });
        if queued {
            self.selection_requests_in_flight.push_back(generation);
        }
    }

    pub(super) fn has_active_selection_request(&self) -> bool {
        !self.selection_requests_in_flight.is_empty()
    }

    pub(super) fn selection_request_completed(&mut self, generation: u64) {
        if let Some(position) = self
            .selection_requests_in_flight
            .iter()
            .position(|request| *request == generation)
        {
            self.selection_requests_in_flight.remove(position);
        } else if let Some(position) = self
            .invalidated_selection_requests
            .iter()
            .position(|request| *request == generation)
        {
            self.invalidated_selection_requests.remove(position);
        }
    }

    pub(super) fn selection_request_failed(&mut self) {
        // Failed("selection") は generation を持たないため、先に無効化済み要求を消費する。
        // 現行要求は FIFO で保ち、複数要求の古い失敗が新しい要求を解除しないようにする。
        if self.invalidated_selection_requests.pop_front().is_none() {
            self.selection_requests_in_flight.pop_front();
        }
    }

    fn invalidate_selection_requests(&mut self) {
        self.invalidated_selection_requests
            .append(&mut self.selection_requests_in_flight);
    }

    pub(super) fn clear_selection(&mut self) {
        // generation を進め、以前のドラッグに対するワーカー結果が明示的なクリック消去後に
        // 選択を復元するのを防ぐ。選択要求をキャンセルする worker API はないため、古い
        // 応答の FIFO accounting だけを残し、無効化済み要求は active work に数えない。
        self.selection_generation = self.selection_generation.wrapping_add(1);
        self.invalidate_selection_requests();
        self.selection = None;
    }

    fn clear_selection_tracking(&mut self) {
        self.selection_requests_in_flight.clear();
        self.invalidated_selection_requests.clear();
    }

    // =================================================================
    // アウトラインの要求と追跡
    // =================================================================
    pub(super) fn request_outline(&mut self) -> bool {
        if self.outline_requested {
            return false;
        }
        if self.send(DocumentCommand::LoadOutline) {
            self.outline_requested = true;
            self.outline_in_flight = true;
            true
        } else {
            false
        }
    }

    pub(super) fn outline_request_completed(&mut self) {
        self.outline_in_flight = false;
    }

    pub(super) fn outline_request_failed(&mut self) {
        self.outline_in_flight = false;
    }

    pub(super) fn cancel_outline_request(&mut self) {
        if self.outline_in_flight {
            self.outline_requested = false;
        }
        self.outline_in_flight = false;
    }

    pub(super) fn invalidate_outline_request(&mut self) {
        self.outline = None;
        self.outline_requested = false;
        self.outline_in_flight = false;
    }

    // =================================================================
    // ページ注釈の要求と無効化
    // =================================================================
    pub(super) fn prepare_annotation_pages(
        &mut self,
        page_indices: impl Iterator<Item = usize>,
        revision: u64,
    ) {
        let wanted = page_indices
            .map(|page_index| AnnotationPageRequest {
                page_index,
                expected_revision: revision,
            })
            .collect::<HashSet<_>>();
        self.annotation_pages
            .retain(|request, _| wanted.contains(request));
        self.failed_annotation_pages
            .retain(|request| wanted.contains(request));
        self.wanted_annotation_pages = wanted;

        // 表示中に失敗したページは要求対象集合から離れて再び入るまでブロックする。
        // 保留中の古いページは revision 確認でワーカー応答を拒否するため無害である。
        let requests = self
            .wanted_annotation_pages
            .iter()
            .filter(|request| {
                !self.annotation_pages.contains_key(request)
                    && !self.pending_annotation_pages.contains(request)
                    && !self.failed_annotation_pages.contains(request)
            })
            .copied()
            .collect::<Vec<_>>();
        for request in requests {
            if self.send(DocumentCommand::LoadAnnotations(request)) {
                self.pending_annotation_pages.insert(request);
            }
        }
    }

    pub(super) fn invalidate_annotation_pages(&mut self) {
        self.annotation_pages.clear();
        self.pending_annotation_pages.clear();
        self.failed_annotation_pages.clear();
        self.wanted_annotation_pages.clear();
    }

    // =================================================================
    // ハイライト一覧の索引作成と更新
    // =================================================================
    /// サイドバーが初めて表示された後に、そのタブの Highlight スキャンを開始する。
    pub(super) fn start_highlight_index(&mut self) {
        if !self.highlight_index.started {
            let Some(info) = &self.info else {
                return;
            };
            self.highlight_index
                .initialize(info.revision, info.page_bounds.len());
            if !self.send(DocumentCommand::SetHighlightIndexGeneration(
                self.highlight_index.generation,
            )) {
                self.highlight_index.error =
                    Some("ハイライト一覧の読み込みを開始できませんでした。".to_owned());
                return;
            }
        }
        self.queue_next_highlight_index_batch();
    }

    /// xref が変化した可能性があるとき、古いバッチをすべて取り消してインデックスを再構築する。
    pub(super) fn reset_highlight_index(&mut self, revision: u64, total_pages: usize) {
        let Some(generation) = self.highlight_index.reset(revision, total_pages) else {
            return;
        };
        let _queued = self.send(DocumentCommand::SetHighlightIndexGeneration(generation));
        self.queue_next_highlight_index_batch();
    }

    /// 同じ文書の完了済みページを保持しつつ、編集された 1 ページを更新する。
    pub(super) fn refresh_highlight_index_page(
        &mut self,
        page_index: usize,
        revision: u64,
        total_pages: usize,
    ) {
        let Some(generation) = self
            .highlight_index
            .refresh(page_index, revision, total_pages)
        else {
            return;
        };
        let _queued = self.send(DocumentCommand::SetHighlightIndexGeneration(generation));
        self.queue_next_highlight_index_batch();
    }

    fn cancel_highlight_index_work(&mut self) {
        let Some(generation) = self.highlight_index.cancel() else {
            return;
        };
        let _queued = self.send(DocumentCommand::SetHighlightIndexGeneration(generation));
    }

    pub(super) fn reconnect_highlight_index(&mut self) {
        if !self.highlight_index.started {
            return;
        }
        if !self.send(DocumentCommand::SetHighlightIndexGeneration(
            self.highlight_index.generation,
        )) {
            self.highlight_index.error =
                Some("ハイライト一覧の読み込みを再開できませんでした。".to_owned());
            return;
        }
        self.highlight_index.error = None;
        self.queue_next_highlight_index_batch();
    }

    fn queue_next_highlight_index_batch(&mut self) {
        let Some(request) = next_highlight_index_request(&self.highlight_index) else {
            return;
        };

        if self.send(DocumentCommand::LoadHighlightIndexBatch(request)) {
            self.highlight_index.in_flight = Some(request);
        } else {
            self.highlight_index.refresh_page = None;
            self.highlight_index.error = Some("ハイライト一覧を読み込めませんでした。".to_owned());
        }
    }

    pub(super) fn receive_highlight_index_batch(&mut self, batch: HighlightIndexBatch) {
        if !apply_highlight_index_batch(&mut self.highlight_index, batch) {
            return;
        }
        self.queue_next_highlight_index_batch();
    }
}

impl DocumentTileState {
    fn new() -> Self {
        Self {
            cache: rendering::TileCache::default(),
            pending: HashMap::new(),
            wanted: HashSet::new(),
            visible: HashSet::new(),
            last_complete_tile_identities: HashMap::new(),
            generation: 1,
            fit_render_deadline: None,
        }
    }

    // =================================================================
    // 可視範囲に合わせたタイル要求
    // =================================================================
    fn update_requests(
        &mut self,
        document_id: u64,
        requests: &[TileRequest],
        service: Option<&DocumentService>,
    ) {
        let wanted_tiles = requests
            .iter()
            .map(|request| TileCacheKey::from_request(document_id, request))
            .collect::<HashSet<_>>();
        let visible_tiles = requests
            .iter()
            .filter(|request| request.priority == RenderPriority::Visible)
            .map(|request| TileCacheKey::from_request(document_id, request))
            .collect::<HashSet<_>>();
        self.pending.retain(|key, request| {
            if wanted_tiles.contains(key) {
                return true;
            }
            if let Some(service) = service {
                service.cancel_render(request);
            }
            false
        });
        self.wanted = wanted_tiles;
        self.visible = visible_tiles;
        self.remember_complete_visible_tiles();
    }

    fn queue_requests(
        &mut self,
        document_id: u64,
        requests: Vec<TileRequest>,
        service: Option<&DocumentService>,
    ) {
        let Some(service) = service else {
            return;
        };
        for request in requests {
            let key = TileCacheKey::from_request(document_id, &request);
            if self.cache.contains_key(&key) {
                continue;
            }
            // enum の小さい順位ほど優先度が高い。同じタイルがより緊急なビューポート
            // クラスへ移った場合だけ再キューする。
            if let Some(pending) = self.pending.get(&key)
                && request.priority >= pending.priority
            {
                continue;
            }
            let queued = service.send(DocumentCommand::RenderTile(request));
            if queued {
                self.pending.insert(key, request);
            }
        }
    }

    // =================================================================
    // タイル要求の無効化と取消
    // =================================================================
    fn invalidate(&mut self, service: Option<&DocumentService>) -> usize {
        self.generation = self.generation.wrapping_add(1);
        self.cancel_requests(service)
    }

    pub(super) fn cancel_requests(&mut self, service: Option<&DocumentService>) -> usize {
        let canceled_count = self.pending.len();
        if let Some(service) = service {
            for request in self.pending.values() {
                service.cancel_render(request);
            }
        }
        self.clear_requests();
        canceled_count
    }

    fn clear_requests(&mut self) {
        self.pending.clear();
        self.wanted.clear();
        self.visible.clear();
        self.fit_render_deadline = None;
    }

    // =================================================================
    // 表示できる描画結果の判定と保持
    // =================================================================
    pub(super) fn has_complete_visible_tiles(&self) -> bool {
        !self.visible.is_empty() && self.visible.iter().all(|key| self.cache.contains_key(key))
    }

    pub(super) fn remember_complete_visible_tiles(&mut self) {
        if self.has_complete_visible_tiles() {
            for key in &self.visible {
                self.last_complete_tile_identities
                    .insert(key.page_index, TileRenderIdentity::from_key(*key));
            }
        }
    }
}

impl PrototypeApp {
    // =================================================================
    // 文書を開く操作と外部からの要求
    // =================================================================
    pub(super) fn open_document(&mut self, path: PathBuf) {
        let _opened_index = self.open_document_with_intent(path, OpenIntent::User);
    }

    pub(super) fn open_document_with_intent(
        &mut self,
        path: PathBuf,
        intent: OpenIntent,
    ) -> Option<OpenDocumentResult> {
        let report_to_user = !matches!(&intent, OpenIntent::Restored { .. });
        let restoring_from_session = matches!(&intent, OpenIntent::Restored { .. });
        let restored_view = match intent {
            OpenIntent::User => None,
            OpenIntent::Restored { view } | OpenIntent::Reopened { view } => Some(view),
        };
        if !is_pdf_path(&path) {
            if report_to_user {
                self.error = Some(format!(
                    "PDFファイルではないため開けません。拡張子が.pdfのファイルを選択してください。対象: {}",
                    path.display()
                ));
            }
            return None;
        }

        let previously_active = self.active_index();
        let previously_visible = self.visible_indices();
        match canonical_document_path(&path).map(|path| self.tabs.open(path)) {
            Ok(OpenTabResult::Opened(index)) => {
                let canonical_path = self.tabs.tabs()[index].path().to_path_buf();
                let document_id = self.next_document_id;
                self.next_document_id = self
                    .next_document_id
                    .checked_add(1)
                    .expect("document IDs cannot exhaust u64");
                let activity_sequence = self.next_activity_sequence();
                let mut document = DocumentTab::new_with_defaults(
                    document_id,
                    canonical_path,
                    activity_sequence,
                    restored_view,
                    self.settings.default_display_mode.into(),
                    self.settings.default_zoom_mode.into(),
                );
                document.restoring_from_session = restoring_from_session;
                self.documents.push(document);
                self.activate_document(index, previously_active, &previously_visible);
                if report_to_user {
                    self.status = format!("Opening {}…", path.display());
                    self.error = None;
                }
                Some(OpenDocumentResult::Pending(index))
            }
            Ok(OpenTabResult::SelectedExisting(index)) => {
                self.activate_document(index, previously_active, &previously_visible);
                if report_to_user {
                    self.status = format!("Selected existing tab: {}", path.display());
                    self.error = None;
                }
                Some(OpenDocumentResult::Existing(index))
            }
            Err(error) => {
                if report_to_user {
                    self.error = Some(format!(
                        "PDFを開けませんでした。ファイルの場所とアクセス権限を確認してください。対象: {}。詳細: {error}",
                        path.display()
                    ));
                }
                None
            }
        }
    }

    /// ネイティブピッカーを開き、明示的に選択された PDF だけを渡す。
    pub(super) fn pick_pdf_and_open(&mut self) {
        // ネイティブピッカーの間は PDF の操作面が一時的に置き換わるため、
        // ダイアログから戻ったときにアンカーを再開してはならない。
        self.stop_visible_autoscroll();
        self.cancel_all_viewport_interactions();
        let selected = rfd::FileDialog::new()
            .add_filter("PDF", &["pdf"])
            .pick_file();
        if let Some(path) = selected {
            self.open_document(path);
        }
    }

    pub(super) fn handle_dropped_files(&mut self, context: &egui::Context) {
        let dropped_files = context.input(|input| input.raw.dropped_files.clone());
        for file in dropped_files {
            if let Some(path) = file.path {
                self.open_document(path);
            }
        }
    }

    /// 既存プロセスから届いたPDFパスを、通常のユーザー操作と同じタブ追加経路へ渡す。
    ///
    /// 戻り値は、同じフレームに残っているOSの終了要求を抑止すべきかを表す。
    pub(super) fn receive_external_open_events(&mut self, context: &egui::Context) -> bool {
        let mut external_request_received = false;
        let events = self.external_open_events.try_iter().collect::<Vec<_>>();
        for event in events {
            match event {
                Ok(paths) => {
                    external_request_received = true;
                    self.close_flow.cancel_bulk_for_external_open();
                    for path in paths {
                        self.open_document(path);
                    }
                    // Windows側の前面化制限には従いつつ、最小化解除とフォーカス要求を
                    // eguiのウィンドウ経路へまとめて送る。
                    context.send_viewport_cmd(ViewportCommand::Minimized(false));
                    context.send_viewport_cmd(ViewportCommand::Focus);
                }
                Err(error) => {
                    self.error = Some(error);
                }
            }
        }
        external_request_received
    }

    // =================================================================
    // 保存と印刷
    // =================================================================
    pub(super) fn save(&mut self) {
        if self.close_flow.is_active() {
            return;
        }
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        if tab.is_reloading_or_saving_as() {
            self.status = "外部PDFの再読み込みが完了するまで保存できません".to_owned();
            return;
        }
        if tab.is_saving() {
            self.status = "A save is already in progress".to_owned();
            return;
        }
        if tab.is_printing() {
            self.status = "印刷処理の完了後に保存してください".to_owned();
            return;
        }
        let Some(info) = &tab.info else {
            return;
        };
        if !info.dirty && tab.pending_edits == 0 {
            self.status = "保存されていないPDF編集はありません".to_owned();
            return;
        }

        if tab.send(DocumentCommand::Save) {
            tab.save_in_flight = true;
            tab.state = DocumentState::Saving;
            self.status = "Saving PDF and reopening for verification…".to_owned();
        } else {
            self.error = Some(
                "PDFを保存できませんでした。文書処理が停止しているため、タブを開き直してください。"
                    .to_owned(),
            );
        }
    }

    pub(super) fn can_print(&self) -> bool {
        // ネイティブダイアログは文書ワーカー上で動くため、オープン、保存、印刷、終了確認、
        // ワーカー不在は排他的に扱う。
        !self.close_flow.is_active()
            && self
                .active_index()
                .is_some_and(|index| self.documents[index].can_print())
    }

    pub(super) fn print(&mut self) {
        #[cfg(windows)]
        {
            if !self.can_print() {
                return;
            }
            let auto_rotate = self.auto_rotate_print;
            let tab = self
                .active_tab_mut()
                .expect("can_print requires an active tab");
            if tab.send(DocumentCommand::Print { auto_rotate }) {
                tab.print_in_flight = true;
                self.status = "印刷ダイアログを準備しています…".to_owned();
            } else {
                self.error = Some("印刷: 文書ワーカーを利用できません".to_owned());
            }
        }
        #[cfg(not(windows))]
        {
            self.error = Some("このOSでは印刷に対応していません".to_owned());
        }
    }

    // =================================================================
    // 非アクティブ文書のサスペンド
    // =================================================================
    pub(super) fn next_activity_sequence(&mut self) -> u64 {
        self.activity_sequence = self.activity_sequence.wrapping_add(1);
        self.activity_sequence
    }

    pub(super) fn refresh_resident_memory(
        &mut self,
        now: Instant,
        measure: impl FnOnce() -> Option<usize>,
    ) -> bool {
        if self.resident_memory_sample.is_some_and(|(sampled_at, _)| {
            now.saturating_duration_since(sampled_at) < RESIDENT_MEMORY_SAMPLE_INTERVAL
        }) {
            return false;
        }
        self.resident_memory_sample = Some((now, measure()));
        true
    }

    pub(super) fn maybe_suspend_inactive_document(&mut self) {
        if !self.refresh_resident_memory(Instant::now(), || {
            memory_stats::memory_stats().map(|memory| memory.physical_mem)
        }) {
            return;
        }
        let Some((_, Some(bytes))) = self.resident_memory_sample else {
            return;
        };
        if bytes <= RESIDENT_MEMORY_SUSPEND_THRESHOLD_BYTES {
            return;
        }

        let candidates = self
            .documents
            .iter()
            .map(|document| {
                let owns_editor = self
                    .annotation_editor
                    .as_ref()
                    .is_some_and(|editor| editor.document_id == document.document_id);
                (
                    document.is_suspendable() && !owns_editor,
                    document.last_selected_sequence,
                )
            })
            .collect::<Vec<_>>();
        let visible_indices = self.visible_indices();
        let Some(index) = oldest_suspendable_index(&visible_indices, &candidates) else {
            return;
        };

        for key in self.documents[index].tile_state.cache.keys() {
            self.gpu_lru.remove(&key);
        }
        let thumbnail_keys = self.documents[index]
            .thumbnails
            .keys()
            .copied()
            .collect::<Vec<_>>();
        for key in thumbnail_keys {
            self.thumbnail_lru.remove(&key);
        }
        self.documents[index].suspend();
        self.status = format!(
            "Suspended inactive tab to reduce resident memory ({:.1} MiB)",
            bytes as f64 / 1_048_576.0
        );
    }
}

fn is_pdf_path(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("pdf"))
}

pub(super) fn document_save_blocks_close(save_in_flight: bool) -> bool {
    save_in_flight
}

// =================================================================
// サスペンド候補の選定
// =================================================================
/// 最も長く未使用で完全にサスペンド可能な文書を選び、表示中タブはすべて除外する。
pub(super) fn oldest_suspendable_index(
    visible_indices: &[usize],
    candidates: &[(bool, u64)],
) -> Option<usize> {
    candidates
        .iter()
        .enumerate()
        .filter(|(index, (is_suspendable, _))| !visible_indices.contains(index) && *is_suspendable)
        .min_by_key(|(_, (_, last_selected))| *last_selected)
        .map(|(index, _)| index)
}

// =================================================================
// 表示中のページに対応するテキスト抽出エラー
// =================================================================
pub(super) fn retain_visible_text_failures(
    failed: &mut HashSet<TextSnapshotKey>,
    error: &mut Option<String>,
    wanted: &HashSet<TextSnapshotKey>,
) {
    failed.retain(|key| wanted.contains(key));
    if failed.is_empty()
        && error
            .as_ref()
            .is_some_and(|message| message.starts_with("text snapshot:"))
    {
        // ページが表示選択範囲を離れた後まで、ページ固有の抽出エラーをタブに残してはならない。
        *error = None;
    }
}
