mod annotations;
mod chrome;
mod close;
#[cfg(debug_assertions)]
mod diagnostics;
mod document_view;
mod documents;
mod events;
mod external_changes;
mod navigation;
mod rendering;
mod search;
mod session;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender};
use eframe::egui::{
    self, Color32, Event, Id, Key, Modifiers, PointerButton, Pos2, Rect, Sense, Stroke,
    TextureHandle, TextureOptions, UiBuilder, Vec2, ViewportCommand,
};

use crate::domain::annotation::{AnnotationPageRequest, AnnotationPageSnapshot};
use crate::domain::document::{
    DocumentInfo, DocumentVersion, EditAction, OutlineItem, PageAnchor, RenderPriority,
    RenderedThumbnail, RenderedTile, ThumbnailRequest, TileRequest, TileSpec,
};
use crate::domain::highlight_index::HighlightIndexState;
use crate::domain::lifecycle::DocumentState;
use crate::domain::search::SearchState;
use crate::domain::selection::{SelectionSnapshot, TextPageSnapshot, TextSnapshotRequest};
use crate::domain::session::SessionView;
use crate::domain::settings::{AppSettings, DefaultDisplayMode, DefaultZoomMode};
use crate::domain::tabs::{SplitDirection, SplitSide, TabId, TabState};
use crate::pdf::{DocumentCommand, DocumentService};
use crate::persistence::session_store::SessionStore;
use crate::persistence::settings_store::SettingsStore;
use crate::platform::canonical_document_path;
#[cfg(windows)]
use crate::platform::windows::default_apps::DefaultAppState;
use crate::render::cache::WeightedLruCache;
use crate::render::layout::{ContinuousLayoutCache, PAGE_GAP};
use crate::ui::annotation_editor::{AnnotationEditorState, AnnotationMenuCandidate};
use crate::ui::fonts::install_ui_font;
use crate::ui::sidebar::SidebarTab;
use crate::ui::tabs::{TabBarOutput, TabDragSource};
use crate::ui::viewport::PageViewport;
use crate::ui::workspace::foreground_layer_blocks_pane_input;

use navigation::{ArrowNavigationState, DisplayMode, ViewState, ZoomMode};
#[cfg(test)]
use navigation::{AutoscrollState, SinglePageWheelState};
use search::search_query_id;

// 設計上の予算は全タブで共有し、タブごとに固定量を分割せず、アクティブ文書が
// 利用可能な GPU メモリを使えるようにする。
const GPU_TILE_BUDGET_BYTES: usize = 192 * 1_024 * 1_024;

// サムネイルには専用予算を設け、長いサイドバーが 192 MiB のレンダーキャッシュ
// からアクティブページの表示タイルを追い出さないようにする。
const THUMBNAIL_BUDGET_BYTES: usize = 32 * 1_024 * 1_024;

const ACTIVE_REPAINT_DELAY: Duration = Duration::from_millis(33);
const EXTERNAL_WAIT_REPAINT_DELAY: Duration = Duration::from_millis(300);
const IDLE_REPAINT_DELAY: Duration = Duration::from_secs(1);

#[cfg(test)]
type TestUrlOpener = Box<dyn FnMut(&str) -> std::io::Result<()>>;

pub(crate) struct PrototypeApp {
    tabs: TabState,
    documents: Vec<DocumentTab>,
    viewports: HashMap<SplitSide, PageViewport>,
    status: String,
    error: Option<String>,
    #[cfg(test)]
    external_url_opener: TestUrlOpener,
    #[cfg(windows)]
    default_apps_state: DefaultAppState,
    #[cfg(windows)]
    default_apps_menu_open: bool,
    #[cfg(windows)]
    auto_rotate_print: bool,
    close_confirmation: Option<CloseConfirmation>,
    discard_reload_confirmation: Option<u64>,
    closed_tabs: Vec<ClosedTab>,
    approved_window_documents: HashSet<PathBuf>,
    allow_window_close: bool,
    window_close_pending: bool,
    close_all_pending: bool,
    session_close_failure: Option<String>,
    saved_tab_to_close: Option<PathBuf>,
    settings: AppSettings,
    settings_store: SettingsStore,
    session_store: SessionStore,
    #[cfg(debug_assertions)]
    diagnostics: diagnostics::Diagnostics,
    // egui の離散 Line zoom は複数フレームに平滑化されるため、入力イベント後の残りも
    // native 基準へ戻し終えるまで Ctrl+Line 補正を有効にする。
    ctrl_line_zoom_correction_active: bool,
    restore_enabled: bool,
    session_restore_progress: Option<SessionRestoreProgress>,
    external_open_events: Receiver<std::result::Result<Vec<PathBuf>, String>>,
    rename_scan_results: Receiver<RenameScanResult>,
    rename_scan_result_sender: Sender<RenameScanResult>,
    next_document_id: u64,
    activity_sequence: u64,
    // 表示要求は次のタブバーのフレームで消費する。一度だけにすることで、その後に
    // ユーザーがスクロールして非アクティブなタブを確認できる。
    tab_to_reveal: Option<usize>,
    tab_drag: Option<TabDragState>,
    sidebar_open: bool,
    sidebar_tab: SidebarTab,
    about_open: bool,
    gpu_lru: WeightedLruCache<TileCacheKey, ()>,
    thumbnail_lru: WeightedLruCache<ThumbnailCacheKey, ()>,
    annotation_editor: Option<AnnotationEditorState>,
    annotation_picker: Option<AnnotationPickerState>,
    recent_annotation_colors: Vec<[u8; 3]>,
    // egui-winit は対応する押下状態の Key イベントなしに Event::Copy を送る。
    // 解放イベントでラッチを解除し、OS のキーリピートで PDF を再コピーしない。
    copy_shortcut_active: bool,
    arrow_navigation: ArrowNavigationState,
    last_external_check: Instant,
    resident_memory_sample: Option<(Instant, Option<usize>)>,
}

struct DocumentTab {
    document_id: u64,
    service: Option<DocumentService>,
    state: DocumentState,
    last_selected_sequence: u64,
    info: Option<DocumentInfo>,
    continuous_layout: ContinuousLayoutCache,
    error: Option<String>,
    outline: Option<Vec<OutlineItem>>,
    outline_requested: bool,
    outline_in_flight: bool,
    tiles: rendering::TileCache,
    pending_tiles: HashMap<TileCacheKey, TileRequest>,
    wanted_tiles: HashSet<TileCacheKey>,
    visible_tiles: HashSet<TileCacheKey>,
    last_complete_tile_identities: HashMap<usize, TileRenderIdentity>,
    fit_render_deadline: Option<Instant>,
    text_snapshots: HashMap<TextSnapshotKey, TextPageSnapshot>,
    pending_text_snapshots: HashSet<TextSnapshotKey>,
    failed_text_snapshots: HashSet<TextSnapshotKey>,
    wanted_text_snapshots: HashSet<TextSnapshotKey>,
    annotation_pages: HashMap<AnnotationPageRequest, AnnotationPageSnapshot>,
    pending_annotation_pages: HashSet<AnnotationPageRequest>,
    failed_annotation_pages: HashSet<AnnotationPageRequest>,
    wanted_annotation_pages: HashSet<AnnotationPageRequest>,
    highlight_index: HighlightIndexState,
    pending_highlight_refresh_page: Option<usize>,
    selection: Option<SelectionSnapshot>,
    selection_generation: u64,
    selection_requests_in_flight: VecDeque<u64>,
    invalidated_selection_requests: VecDeque<u64>,
    pending_edits: usize,
    edit_history: Vec<EditAction>,
    undo_in_flight: bool,
    save_in_flight: bool,
    print_in_flight: bool,
    thumbnails: HashMap<ThumbnailCacheKey, CachedThumbnail>,
    pending_thumbnails: HashSet<ThumbnailCacheKey>,
    failed_thumbnails: HashSet<ThumbnailCacheKey>,
    thumbnail_generation: u64,
    search: SearchState,
    search_ime_composing: bool,
    page_input: String,
    page_input_error: Option<String>,
    view: ViewState,
    #[cfg(debug_assertions)]
    render_performance: RenderPerformance,
    #[cfg(debug_assertions)]
    initial_display_render: diagnostics::DisplayRenderState,
    restoring_from_session: bool,
    external_candidate: Option<(DocumentVersion, u8)>,
    external_conflict: Option<ExternalConflict>,
    reload_in_flight: bool,
    discard_reload_in_flight: bool,
    save_as: SaveAsState,
    failed_external_version: Option<DocumentVersion>,
    resume_expected_version: Option<DocumentVersion>,
    external_resume_in_flight: bool,
    pending_rebind_path: Option<PathBuf>,
    rename_scan_in_flight: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ExternalConflict {
    version: DocumentVersion,
}

struct RenameScanResult {
    document_id: u64,
    path: PathBuf,
    expected: DocumentVersion,
    observed_current: Option<DocumentVersion>,
    candidate: Option<(PathBuf, DocumentVersion)>,
}

#[derive(Default)]
enum SaveAsState {
    #[default]
    Idle,
    WaitingEditorCommit(SaveAsRequest),
    Saving(SaveAsRequest),
}

#[derive(Clone, Debug)]
struct SaveAsRequest {
    path: PathBuf,
    expected_destination: Option<DocumentVersion>,
}

struct CachedTile {
    tile: RenderedTile,
    texture: TextureHandle,
    #[cfg(debug_assertions)]
    was_prefetched: bool,
}

struct CachedThumbnail {
    thumbnail: RenderedThumbnail,
    texture: TextureHandle,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct ThumbnailCacheKey {
    document_id: u64,
    page_index: usize,
    max_pixel_width: u32,
    max_pixel_height: u32,
    revision: u64,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct TextSnapshotKey {
    page_index: usize,
    revision: u64,
}

struct AnnotationPickerState {
    document_id: u64,
    revision: u64,
    candidates: Vec<AnnotationMenuCandidate>,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct TileCacheKey {
    document_id: u64,
    page_index: usize,
    zoom_bits: u32,
    pixels_per_point_bits: u32,
    rotation_quarter_turns: u8,
    spec: TileSpec,
    revision: u64,
}

/// タイル座標を除いた、同じラスターとして暫定表示できる恒久的な同一性。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct TileRenderIdentity {
    document_id: u64,
    page_index: usize,
    zoom_bits: u32,
    pixels_per_point_bits: u32,
    rotation_quarter_turns: u8,
    revision: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CloseScope {
    Tab,
    AllTabs,
    Window,
}

struct CloseConfirmation {
    scope: CloseScope,
    path: PathBuf,
    save_in_flight: bool,
}

#[derive(Clone, Copy)]
enum CloseDecision {
    Save,
    Discard,
    Cancel,
}

#[derive(Clone, Copy)]
enum SessionCloseDecision {
    Retry,
    ExitWithoutSession,
    Cancel,
}

enum OpenIntent {
    User,
    Restored { view: SessionView },
    Reopened { view: SessionView },
}

struct ClosedTab {
    path: PathBuf,
    view: SessionView,
}

#[derive(Clone, Copy)]
enum OpenDocumentResult {
    Pending(usize),
    Existing(usize),
}

struct SessionRestoreProgress {
    requested: usize,
    pending: usize,
    restored: usize,
    skipped: usize,
}

#[cfg(debug_assertions)]
#[derive(Default)]
struct RenderPerformance {
    page_transition: Option<PageTransitionPerformance>,
    zoom: Option<ZoomPerformance>,
}

#[cfg(debug_assertions)]
struct PageTransitionPerformance {
    target_page: usize,
    input_at: Instant,
    first_exact_tile: Option<Duration>,
    full_exact_viewport: Option<Duration>,
    cache_hit: Option<bool>,
    prefetch_used: Option<bool>,
}

#[cfg(debug_assertions)]
struct ZoomPerformance {
    target_zoom: f32,
    last_input_at: Instant,
    provisional_display: Option<Duration>,
    first_exact_tile: Option<Duration>,
    full_exact_viewport: Option<Duration>,
    discarded_intermediate_requests: usize,
}

#[derive(Clone, Copy, Debug)]
struct TabDragState {
    source: TabDragSource,
}

#[derive(Debug)]
struct PaneUiOutput {
    side: SplitSide,
    tab_id: TabId,
    pdf_rect: Rect,
}

impl PrototypeApp {
    /// アプリケーションを生成し、コマンドラインで指定された各 PDF を開く。
    pub(crate) fn new(
        creation_context: &eframe::CreationContext<'_>,
        paths: Vec<PathBuf>,
        session_store: SessionStore,
        external_open_events: Receiver<std::result::Result<Vec<PathBuf>, String>>,
    ) -> Self {
        install_ui_font(&creation_context.egui_ctx);
        egui_extras::install_image_loaders(&creation_context.egui_ctx);
        let mut app = Self::from_startup(paths, session_store);
        app.external_open_events = external_open_events;
        app.apply_wheel_scroll_speed(&creation_context.egui_ctx);
        app
    }

    fn from_startup(paths: Vec<PathBuf>, session_store: SessionStore) -> Self {
        let settings_store = SettingsStore::from_session_store(&session_store);
        let (saved_session, session_load_error) = match session_store.load() {
            Ok(session) => (session, None),
            Err(error) => (
                None,
                Some(format!(
                    "前回のセッションを復元できませんでした。今回は復元を省略します。詳細: {error}"
                )),
            ),
        };
        let (settings, settings_load_error) = match settings_store.load() {
            Ok(settings) => (settings, None),
            Err(error) => (
                AppSettings::default(),
                Some(format!(
                    "アプリ設定を読み込めませんでした。既定値を使用します。詳細: {error}"
                )),
            ),
        };
        let startup_error = match (session_load_error, settings_load_error) {
            (Some(session), Some(settings)) => Some(format!("{session}\n{settings}")),
            (Some(error), None) | (None, Some(error)) => Some(error),
            (None, None) => None,
        };
        let restore_enabled = saved_session
            .as_ref()
            .is_none_or(|session| session.restore_enabled);
        #[cfg(debug_assertions)]
        let restoring_session = restore_enabled && saved_session.is_some();
        #[cfg(debug_assertions)]
        let diagnostics = diagnostics::Diagnostics::start(&session_store);
        // 色設定はタブとは独立して復元し、コマンドライン指定の PDF を開いても
        // ユーザーの編集履歴を破棄しない。
        let recent_annotation_colors = saved_session
            .as_ref()
            .map(|session| session.recent_annotation_colors.clone())
            .unwrap_or_default();
        let tabs = TabState::new();
        let mut viewports = HashMap::new();
        viewports.insert(SplitSide::First, PageViewport::default());
        let (rename_scan_result_sender, rename_scan_results) = crossbeam_channel::unbounded();
        let mut app = Self {
            tabs,
            documents: Vec::new(),
            viewports,
            status: "Drop a PDF into the window to open it".to_owned(),
            error: startup_error,
            #[cfg(test)]
            external_url_opener: Box::new(|_| panic!("tests must supply an external URL opener")),
            #[cfg(windows)]
            default_apps_state: DefaultAppState::Unavailable("まだ照会していません".to_owned()),
            #[cfg(windows)]
            default_apps_menu_open: false,
            #[cfg(windows)]
            auto_rotate_print: true,
            close_confirmation: None,
            discard_reload_confirmation: None,
            closed_tabs: Vec::new(),
            approved_window_documents: HashSet::new(),
            allow_window_close: false,
            window_close_pending: false,
            close_all_pending: false,
            session_close_failure: None,
            saved_tab_to_close: None,
            settings,
            settings_store,
            session_store,
            #[cfg(debug_assertions)]
            diagnostics,
            ctrl_line_zoom_correction_active: false,
            restore_enabled,
            session_restore_progress: None,
            external_open_events: crossbeam_channel::never(),
            rename_scan_results,
            rename_scan_result_sender,
            next_document_id: 1,
            activity_sequence: 0,
            tab_to_reveal: None,
            tab_drag: None,
            sidebar_open: false,
            sidebar_tab: SidebarTab::Outline,
            about_open: false,
            gpu_lru: WeightedLruCache::new(GPU_TILE_BUDGET_BYTES),
            thumbnail_lru: WeightedLruCache::new(THUMBNAIL_BUDGET_BYTES),
            annotation_editor: None,
            annotation_picker: None,
            recent_annotation_colors,
            copy_shortcut_active: false,
            arrow_navigation: ArrowNavigationState::default(),
            last_external_check: Instant::now(),
            resident_memory_sample: None,
        };
        #[cfg(debug_assertions)]
        if restoring_session {
            app.diagnostics.begin_restore(Instant::now());
        }
        if restore_enabled && let Some(session) = saved_session {
            app.restore_session(session);
        }
        // 起動引数の PDF は、セッション復元後に通常のユーザーオープン経路へ渡す。
        for path in paths {
            app.open_document(path);
        }
        #[cfg(debug_assertions)]
        if let Some(error) = app.diagnostics.take_error() {
            app.report_diagnostics_error(error);
        }
        app
    }

    // =================================================================
    // 再描画の間隔と処理待ちの判定
    // =================================================================
    fn request_repaint_after(&self, context: &egui::Context) {
        let mut delay = repaint_delay(self.has_active_work(), self.has_external_wait());
        let now = Instant::now();
        let visible_indices = self.visible_indices();
        if let Some(deadline) =
            earliest_visible_fit_render_deadline(&self.documents, &visible_indices)
        {
            delay = delay.min(deadline.saturating_duration_since(now));
        }
        context.request_repaint_after(delay);
    }

    fn has_active_work(&self) -> bool {
        if [
            self.ctrl_line_zoom_correction_active,
            self.session_restore_progress.is_some(),
            self.tab_drag.is_some(),
            self.annotation_editor
                .as_ref()
                .is_some_and(|editor| editor.mutation_in_flight),
        ]
        .into_iter()
        .any(|active| active)
        {
            return true;
        }
        let viewport_interaction_active = self.viewports.values().any(|viewport| {
            viewport.primary_interaction_in_progress() || viewport.blank_pan_in_progress()
        });
        viewport_interaction_active || self.documents.iter().any(DocumentTab::has_active_work)
    }

    fn has_external_wait(&self) -> bool {
        self.documents
            .iter()
            .any(|document| document.external_candidate.is_some() || document.rename_scan_in_flight)
    }
}

impl eframe::App for PrototypeApp {
    fn logic(&mut self, context: &egui::Context, _frame: &mut eframe::Frame) {
        if !context.input(|input| input.focused) {
            // ネイティブのフォーカス喪失では対応するボタン解放イベントが省略されることがある。
            self.stop_visible_autoscroll();
            self.cancel_all_viewport_interactions();
            self.copy_shortcut_active = false;
        }
        if self.has_document_modal() {
            // モーダルが閉じるまでポインターの意図を所有する。背景の autoscroll アンカーを
            // 保持するとダイアログの下で文書が動いてしまう。
            self.stop_visible_autoscroll();
            self.cancel_all_viewport_interactions();
        }
        self.receive_document_events(context);
        self.check_external_changes();
        self.maybe_suspend_inactive_document();
        let external_request_received = self.receive_external_open_events(context);
        self.handle_dropped_files(context);
        self.handle_shortcuts(context);
        self.handle_window_close(context, external_request_received);
        #[cfg(debug_assertions)]
        self.sample_diagnostics();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.menu_bar(ui);
        let tab_bar = self.tab_bar(ui);
        self.toolbar(ui);
        self.error_banner(ui);
        self.status_panel(ui);
        self.sidebar_panel(ui);
        let central_rect = self.central_panel(ui, tab_bar.as_ref());
        self.annotation_candidate_picker(ui.ctx());
        self.annotation_editor_overlay(ui.ctx(), central_rect);
        self.close_confirmation_dialog(ui.ctx());
        self.discard_reload_confirmation_dialog(ui.ctx());
        self.session_close_failure_dialog(ui.ctx());
        self.request_repaint_after(ui.ctx());
    }
}

fn repaint_delay(active_work: bool, external_wait: bool) -> Duration {
    if active_work {
        ACTIVE_REPAINT_DELAY
    } else if external_wait {
        EXTERNAL_WAIT_REPAINT_DELAY
    } else {
        IDLE_REPAINT_DELAY
    }
}

fn earliest_visible_fit_render_deadline(
    documents: &[DocumentTab],
    visible_indices: &[usize],
) -> Option<Instant> {
    visible_indices
        .iter()
        .filter_map(|index| documents.get(*index))
        .filter_map(DocumentTab::fit_render_deadline)
        .min()
}
