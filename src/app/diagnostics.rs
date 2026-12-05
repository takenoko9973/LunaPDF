use std::fs::{File, OpenOptions};
use std::io::Write;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::domain::lifecycle::DocumentState;
use crate::pdf::{DocumentService, WorkerQueueSnapshot};
use crate::persistence::session_store::SessionStore;

use super::{PageTransitionPerformance, PrototypeApp, RenderPerformance, ZoomPerformance};

pub(super) const SAMPLE_INTERVAL: Duration = Duration::from_secs(60);
pub(super) const WARMUP_DURATION: Duration = Duration::from_secs(180);
pub(super) const RSS_DETAIL_THRESHOLD_BYTES: usize = 100 * 1_024 * 1_024;

const DIAGNOSTICS_DIRECTORY_NAME: &str = "diagnostics";

const HEADER_COLUMNS: &[&str] = &[
    "row_kind",
    "phase",
    "event",
    "elapsed_s",
    "physical_mem_bytes",
    "gpu_tile_lru_count",
    "gpu_tile_lru_current_weight_bytes",
    "gpu_tile_lru_budget_bytes",
    "thumbnail_lru_count",
    "thumbnail_lru_current_weight_bytes",
    "thumbnail_lru_budget_bytes",
    "tab_count",
    "visible_tab_count",
    "active_document_id",
    "tiles",
    "pending_tiles",
    "wanted_tiles",
    "visible_tiles",
    "thumbnails",
    "pending_thumbnails",
    "text_snapshots",
    "pending_text_snapshots",
    "annotation_pages",
    "pending_annotation_pages",
    "highlight_index_pages",
    "highlight_index_items",
    "search_pages",
    "search_matches",
    "foreground_queue",
    "current_viewport_queue",
    "next_viewport_queue",
    "previous_viewport_queue",
    "background_queue",
    "event_queue",
    "scheduled_tiles",
    "scheduled_text_snapshots",
    "document_id",
    "document_state",
    "document_active",
    "document_visible",
    "document_tiles",
    "document_pending_tiles",
    "document_wanted_tiles",
    "document_visible_tiles",
    "document_thumbnails",
    "document_pending_thumbnails",
    "document_text_snapshots",
    "document_pending_text_snapshots",
    "document_annotation_pages",
    "document_pending_annotation_pages",
    "document_highlight_index_pages",
    "document_highlight_index_items",
    "document_search_pages",
    "document_search_matches",
    "document_foreground_queue",
    "document_current_viewport_queue",
    "document_next_viewport_queue",
    "document_previous_viewport_queue",
    "document_background_queue",
    "document_event_queue",
    "document_scheduled_tiles",
    "document_scheduled_text_snapshots",
];

const PHYSICAL_MEM_COLUMN: usize = 4;
const GPU_LRU_COUNT_COLUMN: usize = 5;
const GPU_LRU_WEIGHT_COLUMN: usize = 6;
const GPU_LRU_BUDGET_COLUMN: usize = 7;
const THUMBNAIL_LRU_COUNT_COLUMN: usize = 8;
const THUMBNAIL_LRU_WEIGHT_COLUMN: usize = 9;
const THUMBNAIL_LRU_BUDGET_COLUMN: usize = 10;
const TAB_COUNT_COLUMN: usize = 11;
const VISIBLE_TAB_COUNT_COLUMN: usize = 12;
const ACTIVE_DOCUMENT_ID_COLUMN: usize = 13;
const TILES_COLUMN: usize = 14;
const FOREGROUND_QUEUE_COLUMN: usize = 28;
const DOCUMENT_ID_COLUMN: usize = 36;
const DOCUMENT_STATE_COLUMN: usize = 37;
const DOCUMENT_ACTIVE_COLUMN: usize = 38;
const DOCUMENT_VISIBLE_COLUMN: usize = 39;
const DOCUMENT_TILES_COLUMN: usize = 40;
const DOCUMENT_FOREGROUND_QUEUE_COLUMN: usize = 54;

// =================================================================
// メモリとキャッシュの計測値
// =================================================================
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct LruSnapshot {
    pub(super) count: usize,
    pub(super) current_weight_bytes: usize,
    pub(super) budget_bytes: usize,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct ContainerCounts {
    pub(super) tiles: usize,
    pub(super) pending_tiles: usize,
    pub(super) wanted_tiles: usize,
    pub(super) visible_tiles: usize,
    pub(super) thumbnails: usize,
    pub(super) pending_thumbnails: usize,
    pub(super) text_snapshots: usize,
    pub(super) pending_text_snapshots: usize,
    pub(super) annotation_pages: usize,
    pub(super) pending_annotation_pages: usize,
    pub(super) highlight_index_pages: usize,
    pub(super) highlight_index_items: usize,
    pub(super) search_pages: usize,
    pub(super) search_matches: usize,
}

impl ContainerCounts {
    fn add_assign(&mut self, other: Self) {
        self.tiles = self.tiles.saturating_add(other.tiles);
        self.pending_tiles = self.pending_tiles.saturating_add(other.pending_tiles);
        self.wanted_tiles = self.wanted_tiles.saturating_add(other.wanted_tiles);
        self.visible_tiles = self.visible_tiles.saturating_add(other.visible_tiles);
        self.thumbnails = self.thumbnails.saturating_add(other.thumbnails);
        self.pending_thumbnails = self
            .pending_thumbnails
            .saturating_add(other.pending_thumbnails);
        self.text_snapshots = self.text_snapshots.saturating_add(other.text_snapshots);
        self.pending_text_snapshots = self
            .pending_text_snapshots
            .saturating_add(other.pending_text_snapshots);
        self.annotation_pages = self.annotation_pages.saturating_add(other.annotation_pages);
        self.pending_annotation_pages = self
            .pending_annotation_pages
            .saturating_add(other.pending_annotation_pages);
        self.highlight_index_pages = self
            .highlight_index_pages
            .saturating_add(other.highlight_index_pages);
        self.highlight_index_items = self
            .highlight_index_items
            .saturating_add(other.highlight_index_items);
        self.search_pages = self.search_pages.saturating_add(other.search_pages);
        self.search_matches = self.search_matches.saturating_add(other.search_matches);
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct DocumentDiagnosticsSnapshot {
    pub(super) document_id: u64,
    pub(super) state: &'static str,
    pub(super) active: bool,
    pub(super) visible: bool,
    pub(super) containers: ContainerCounts,
    pub(super) worker: WorkerQueueSnapshot,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct DiagnosticsSnapshot {
    pub(super) physical_mem_bytes: Option<usize>,
    pub(super) gpu_tile_lru: LruSnapshot,
    pub(super) thumbnail_lru: LruSnapshot,
    pub(super) tab_count: usize,
    pub(super) visible_tab_count: usize,
    pub(super) active_document_id: Option<u64>,
    pub(super) containers: ContainerCounts,
    pub(super) worker: WorkerQueueSnapshot,
    pub(super) documents: Vec<DocumentDiagnosticsSnapshot>,
}

impl DiagnosticsSnapshot {
    pub(super) fn from_documents(
        physical_mem_bytes: Option<usize>,
        gpu_tile_lru: LruSnapshot,
        thumbnail_lru: LruSnapshot,
        visible_tab_count: usize,
        active_document_id: Option<u64>,
        documents: Vec<DocumentDiagnosticsSnapshot>,
    ) -> Self {
        let mut containers = ContainerCounts::default();
        let mut worker = WorkerQueueSnapshot::default();
        for document in &documents {
            containers.add_assign(document.containers);
            worker.add_assign(document.worker);
        }
        Self {
            physical_mem_bytes,
            gpu_tile_lru,
            thumbnail_lru,
            tab_count: documents.len(),
            visible_tab_count,
            active_document_id,
            containers,
            worker,
            documents,
        }
    }
}

// =================================================================
// 診断フェーズと計測開始の条件
// =================================================================
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DiagnosticsPhase {
    Startup,
    Restore,
    DisplayPending,
    Warmup,
    Sampling,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum DisplayRenderState {
    #[default]
    Pending,
    Succeeded,
    Failed,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct DisplayReadiness {
    pub(super) unavailable: bool,
    pub(super) render: DisplayRenderState,
    pub(super) has_visible_request: bool,
    pub(super) has_pending_visible_request: bool,
    pub(super) has_visible_result: bool,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum DisplayOutcome {
    Pending,
    Stable,
    Unavailable,
}

impl DisplayReadiness {
    fn outcome(&self) -> DisplayOutcome {
        match (self.unavailable, self.render) {
            (true, _) | (_, DisplayRenderState::Failed) => DisplayOutcome::Unavailable,
            (false, DisplayRenderState::Succeeded)
                if self.has_visible_request
                    && !self.has_pending_visible_request
                    && self.has_visible_result =>
            {
                DisplayOutcome::Stable
            }
            _ => DisplayOutcome::Pending,
        }
    }
}

/// 初期表示の要求と結果が揃ったかを、既存のDocumentTab状態から判定する。
///
/// 復元なしの空起動や表示不能文書を、表示安定として扱わない。
pub(super) fn display_is_stable(documents: &[DisplayReadiness]) -> bool {
    !documents.is_empty()
        && documents
            .iter()
            .all(|document| document.outcome() == DisplayOutcome::Stable)
}

/// 初期表示が正常に完了しないことを、表示可能な文書について確認する。
///
/// 描画失敗、空ページ、休止・エラー状態は表示安定とは別の終端である。正常な文書が
/// 同時に表示される場合は、その可視要求が完了してから一つのイベントへまとめる。
pub(super) fn display_is_unavailable(documents: &[DisplayReadiness], allow_empty: bool) -> bool {
    if documents.is_empty() {
        return allow_empty;
    }
    let mut has_unavailable = false;
    for document in documents {
        match document.outcome() {
            DisplayOutcome::Unavailable => has_unavailable = true,
            DisplayOutcome::Stable => {}
            DisplayOutcome::Pending => return false,
        }
    }
    has_unavailable
}

// =================================================================
// 計測間隔と詳細記録の状態
// =================================================================
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct SamplingTick {
    pub(super) phase: DiagnosticsPhase,
    pub(super) sampling_started: bool,
    pub(super) detail_due: bool,
}

pub(super) struct SamplingState {
    started_at: Instant,
    phase: DiagnosticsPhase,
    warmup_until: Option<Instant>,
    next_sample_at: Option<Instant>,
    rss_high_water: Option<usize>,
}

impl SamplingState {
    // =================================================================
    // 測定状態の初期化と表示フェーズの遷移
    // =================================================================
    pub(super) fn new(started_at: Instant) -> Self {
        Self {
            started_at,
            phase: DiagnosticsPhase::Startup,
            warmup_until: None,
            next_sample_at: None,
            rss_high_water: None,
        }
    }

    pub(super) fn phase(&self) -> DiagnosticsPhase {
        self.phase
    }

    pub(super) fn begin_restore(&mut self, _now: Instant) -> bool {
        if self.phase != DiagnosticsPhase::Startup {
            return false;
        }
        self.phase = DiagnosticsPhase::Restore;
        true
    }

    pub(super) fn restore_complete(&mut self, _now: Instant) -> bool {
        if self.phase != DiagnosticsPhase::Restore {
            return false;
        }
        self.phase = DiagnosticsPhase::DisplayPending;
        true
    }

    pub(super) fn display_stable(&mut self, now: Instant) -> bool {
        if !matches!(
            self.phase,
            DiagnosticsPhase::Startup | DiagnosticsPhase::DisplayPending
        ) {
            return false;
        }
        self.begin_warmup(now);
        true
    }

    pub(super) fn display_unavailable(&mut self, now: Instant) -> bool {
        if !matches!(
            self.phase,
            DiagnosticsPhase::Startup | DiagnosticsPhase::DisplayPending
        ) {
            return false;
        }
        self.begin_warmup(now);
        true
    }

    fn begin_warmup(&mut self, now: Instant) {
        self.phase = DiagnosticsPhase::Warmup;
        self.warmup_until = Some(now + WARMUP_DURATION);
        self.next_sample_at = Some(now);
    }

    // =================================================================
    // サンプルの間隔と詳細記録の判定
    // =================================================================
    pub(super) fn sample_due(&self, now: Instant) -> bool {
        self.next_sample_at.is_some_and(|next| now >= next)
    }

    pub(super) fn tick(&mut self, now: Instant, rss: Option<usize>) -> Option<SamplingTick> {
        if !self.sample_due(now) {
            return None;
        }

        let sampling_started = self.phase == DiagnosticsPhase::Warmup
            && self.warmup_until.is_some_and(|until| now >= until);
        if sampling_started {
            self.phase = DiagnosticsPhase::Sampling;
        }
        let detail_due = self.rss_crossed_detail_threshold(rss);
        self.next_sample_at = Some(now + SAMPLE_INTERVAL);
        Some(SamplingTick {
            phase: self.phase,
            sampling_started,
            detail_due,
        })
    }

    fn rss_crossed_detail_threshold(&mut self, rss: Option<usize>) -> bool {
        let Some(rss) = rss else {
            return false;
        };
        let Some(high_water) = self.rss_high_water else {
            self.rss_high_water = Some(rss);
            return false;
        };
        if rss < high_water.saturating_add(RSS_DETAIL_THRESHOLD_BYTES) {
            return false;
        }
        self.rss_high_water = Some(rss);
        true
    }

    fn elapsed_s(&self, now: Instant) -> f64 {
        now.saturating_duration_since(self.started_at).as_secs_f64()
    }
}

// =================================================================
// 診断セッションとログ出力
// =================================================================
pub(super) struct Diagnostics {
    file: Option<File>,
    state: SamplingState,
    pending_error: Option<String>,
}

impl Diagnostics {
    // =================================================================
    // 診断ログの開始
    // =================================================================
    pub(super) fn start(session_store: &SessionStore) -> Self {
        let started_at = Instant::now();
        let state = SamplingState::new(started_at);
        let file_result = open_diagnostics_file(session_store).and_then(|mut file| {
            file.write_all(header_line().as_bytes())?;
            file.write_all(b"\n")?;
            file.write_all(render_event_line("startup", "process_start", 0.0).as_bytes())?;
            file.write_all(b"\n")?;
            Ok(file)
        });
        match file_result {
            Ok(file) => Self {
                file: Some(file),
                state,
                pending_error: None,
            },
            Err(error) => Self {
                file: None,
                state,
                pending_error: Some(format!(
                    "デバッグ診断ログを開始できませんでした。詳細: {error}"
                )),
            },
        }
    }

    // =================================================================
    // 復元・表示フェーズの記録
    // =================================================================
    pub(super) fn begin_restore(&mut self, now: Instant) {
        if self.state.begin_restore(now) {
            self.write_event(now, "restore", "restore_start");
        }
    }

    pub(super) fn restore_complete(&mut self, now: Instant) {
        if !self.state.restore_complete(now) {
            return;
        }
        self.write_event(now, "restore", "restore_complete");
    }

    pub(super) fn display_stable(&mut self, now: Instant) {
        if !self.state.display_stable(now) {
            return;
        }
        self.write_event(now, "display", "display_stable");
        self.write_event(now, "warmup", "warmup_start");
    }

    pub(super) fn display_unavailable(&mut self, now: Instant) {
        if !self.state.display_unavailable(now) {
            return;
        }
        self.write_event(now, "display", "display_unavailable");
        self.write_event(now, "warmup", "warmup_start");
    }

    pub(super) fn phase(&self) -> DiagnosticsPhase {
        self.state.phase()
    }

    // =================================================================
    // 計測値のサンプリング
    // =================================================================
    pub(super) fn sample_due(&self, now: Instant) -> bool {
        self.state.sample_due(now)
    }

    pub(super) fn sample(&mut self, now: Instant, snapshot: &DiagnosticsSnapshot) {
        let Some(tick) = self.state.tick(now, snapshot.physical_mem_bytes) else {
            return;
        };
        let phase = phase_name(tick.phase);
        if tick.sampling_started {
            self.write_event(now, phase, "sampling_start");
        }
        self.write_line(render_sample_line(
            phase,
            "",
            self.state.elapsed_s(now),
            snapshot,
        ));
        if tick.detail_due {
            if snapshot.documents.is_empty() {
                self.write_line(render_global_detail_line(
                    phase,
                    "rss_threshold",
                    self.state.elapsed_s(now),
                    snapshot,
                ));
            } else {
                for document in &snapshot.documents {
                    self.write_line(render_detail_line(
                        phase,
                        "rss_threshold",
                        self.state.elapsed_s(now),
                        snapshot,
                        document,
                    ));
                }
            }
        }
    }

    // =================================================================
    // ログの書き込みとエラー通知
    // =================================================================
    fn write_event(&mut self, now: Instant, phase: &str, event: &str) {
        self.write_line(render_event_line(phase, event, self.state.elapsed_s(now)));
    }

    fn write_line(&mut self, line: String) {
        let result = self.file.as_mut().map(|file| {
            file.write_all(line.as_bytes())
                .and_then(|()| file.write_all(b"\n"))
        });
        if let Some(Err(error)) = result {
            self.file = None;
            self.pending_error = Some(format!(
                "デバッグ診断ログを書き込めませんでした。詳細: {error}"
            ));
        }
    }

    pub(super) fn take_error(&mut self) -> Option<String> {
        self.pending_error.take()
    }
}

// =================================================================
// 診断ログの出力先
// =================================================================
fn open_diagnostics_file(session_store: &SessionStore) -> std::io::Result<File> {
    let directory = session_store.sibling_path(DIAGNOSTICS_DIRECTORY_NAME);
    std::fs::create_dir_all(&directory)?;
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(std::io::Error::other)?;
    let path = directory.join(format!(
        "memory-diagnostics-{}-{:09}-{}.tsv",
        timestamp.as_secs(),
        timestamp.subsec_nanos(),
        std::process::id()
    ));
    OpenOptions::new().create_new(true).write(true).open(path)
}

// =================================================================
// TSV のヘッダーとイベント・計測値の行
// =================================================================
pub(super) fn header_line() -> String {
    HEADER_COLUMNS.join("\t")
}

pub(super) fn render_event_line(phase: &str, event: &str, elapsed_s: f64) -> String {
    render_line("event", phase, event, elapsed_s, None, None)
}

pub(super) fn render_sample_line(
    phase: &str,
    event: &str,
    elapsed_s: f64,
    snapshot: &DiagnosticsSnapshot,
) -> String {
    render_line("sample", phase, event, elapsed_s, Some(snapshot), None)
}

pub(super) fn render_detail_line(
    phase: &str,
    event: &str,
    elapsed_s: f64,
    snapshot: &DiagnosticsSnapshot,
    document: &DocumentDiagnosticsSnapshot,
) -> String {
    render_line(
        "detail",
        phase,
        event,
        elapsed_s,
        Some(snapshot),
        Some(document),
    )
}

fn render_global_detail_line(
    phase: &str,
    event: &str,
    elapsed_s: f64,
    snapshot: &DiagnosticsSnapshot,
) -> String {
    render_line("detail", phase, event, elapsed_s, Some(snapshot), None)
}

fn render_line(
    row_kind: &str,
    phase: &str,
    event: &str,
    elapsed_s: f64,
    snapshot: Option<&DiagnosticsSnapshot>,
    document: Option<&DocumentDiagnosticsSnapshot>,
) -> String {
    let mut fields = vec![String::new(); HEADER_COLUMNS.len()];
    fields[0] = row_kind.to_owned();
    fields[1] = phase.to_owned();
    fields[2] = event.to_owned();
    fields[3] = format!("{elapsed_s:.3}");

    if let Some(snapshot) = snapshot {
        set_display(
            &mut fields,
            PHYSICAL_MEM_COLUMN,
            snapshot.physical_mem_bytes,
        );
        set_display(
            &mut fields,
            GPU_LRU_COUNT_COLUMN,
            Some(snapshot.gpu_tile_lru.count),
        );
        set_display(
            &mut fields,
            GPU_LRU_WEIGHT_COLUMN,
            Some(snapshot.gpu_tile_lru.current_weight_bytes),
        );
        set_display(
            &mut fields,
            GPU_LRU_BUDGET_COLUMN,
            Some(snapshot.gpu_tile_lru.budget_bytes),
        );
        set_display(
            &mut fields,
            THUMBNAIL_LRU_COUNT_COLUMN,
            Some(snapshot.thumbnail_lru.count),
        );
        set_display(
            &mut fields,
            THUMBNAIL_LRU_WEIGHT_COLUMN,
            Some(snapshot.thumbnail_lru.current_weight_bytes),
        );
        set_display(
            &mut fields,
            THUMBNAIL_LRU_BUDGET_COLUMN,
            Some(snapshot.thumbnail_lru.budget_bytes),
        );
        set_display(&mut fields, TAB_COUNT_COLUMN, Some(snapshot.tab_count));
        set_display(
            &mut fields,
            VISIBLE_TAB_COUNT_COLUMN,
            Some(snapshot.visible_tab_count),
        );
        set_display(
            &mut fields,
            ACTIVE_DOCUMENT_ID_COLUMN,
            snapshot.active_document_id,
        );
        set_container_fields(&mut fields, &snapshot.containers, false);
        set_worker_fields(&mut fields, snapshot.worker, false);
    }

    if let Some(document) = document {
        set_display(&mut fields, DOCUMENT_ID_COLUMN, Some(document.document_id));
        fields[DOCUMENT_STATE_COLUMN] = document.state.to_owned();
        fields[DOCUMENT_ACTIVE_COLUMN] = document.active.to_string();
        fields[DOCUMENT_VISIBLE_COLUMN] = document.visible.to_string();
        set_container_fields(&mut fields, &document.containers, true);
        set_worker_fields(&mut fields, document.worker, true);
    }

    debug_assert_eq!(fields.len(), HEADER_COLUMNS.len());
    fields.join("\t")
}

fn phase_name(phase: DiagnosticsPhase) -> &'static str {
    match phase {
        DiagnosticsPhase::Startup => "startup",
        DiagnosticsPhase::Restore => "restore",
        DiagnosticsPhase::DisplayPending => "display_pending",
        DiagnosticsPhase::Warmup => "warmup",
        DiagnosticsPhase::Sampling => "sampling",
    }
}

// =================================================================
// コンテナとワーカーの計測フィールド
// =================================================================
fn set_container_fields(fields: &mut [String], counts: &ContainerCounts, document: bool) {
    let offset = if document {
        DOCUMENT_TILES_COLUMN
    } else {
        TILES_COLUMN
    };
    set_display(fields, offset, Some(counts.tiles));
    set_display(fields, offset + 1, Some(counts.pending_tiles));
    set_display(fields, offset + 2, Some(counts.wanted_tiles));
    set_display(fields, offset + 3, Some(counts.visible_tiles));
    set_display(fields, offset + 4, Some(counts.thumbnails));
    set_display(fields, offset + 5, Some(counts.pending_thumbnails));
    set_display(fields, offset + 6, Some(counts.text_snapshots));
    set_display(fields, offset + 7, Some(counts.pending_text_snapshots));
    set_display(fields, offset + 8, Some(counts.annotation_pages));
    set_display(fields, offset + 9, Some(counts.pending_annotation_pages));
    set_display(fields, offset + 10, Some(counts.highlight_index_pages));
    set_display(fields, offset + 11, Some(counts.highlight_index_items));
    set_display(fields, offset + 12, Some(counts.search_pages));
    set_display(fields, offset + 13, Some(counts.search_matches));
}

fn set_worker_fields(fields: &mut [String], worker: WorkerQueueSnapshot, document: bool) {
    let offset = if document {
        DOCUMENT_FOREGROUND_QUEUE_COLUMN
    } else {
        FOREGROUND_QUEUE_COLUMN
    };
    set_display(fields, offset, Some(worker.foreground));
    set_display(fields, offset + 1, Some(worker.current_viewport));
    set_display(fields, offset + 2, Some(worker.next_viewport));
    set_display(fields, offset + 3, Some(worker.previous_viewport));
    set_display(fields, offset + 4, Some(worker.background));
    set_display(fields, offset + 5, Some(worker.event));
    set_display(fields, offset + 6, Some(worker.scheduled_tiles));
    set_display(fields, offset + 7, Some(worker.scheduled_text_snapshots));
}

fn set_display<T: std::fmt::Display>(fields: &mut [String], index: usize, value: Option<T>) {
    if let Some(value) = value {
        fields[index] = value.to_string();
    }
}

// 250 ms 以内の入力をデバッグ計測上は 1 つの連続ズーム操作とみなす。最新倍率の
// 描画を遅らせない十分短い間隔である。
#[cfg(debug_assertions)]
const ZOOM_INPUT_GROUP_IDLE_SECONDS: f64 = 0.250;

impl PrototypeApp {
    // =================================================================
    // 文書状態の集計と診断ログの更新
    // =================================================================
    fn collect_diagnostics_snapshot(
        &self,
        resident_memory_bytes: Option<usize>,
    ) -> DiagnosticsSnapshot {
        let visible_indices = self.visible_indices();
        let active_index = self.active_index();
        let documents = self
            .documents
            .iter()
            .enumerate()
            .map(|(index, document)| {
                let containers = ContainerCounts {
                    tiles: document.tiles.len(),
                    pending_tiles: document.pending_tiles.len(),
                    wanted_tiles: document.wanted_tiles.len(),
                    visible_tiles: document.visible_tiles.len(),
                    thumbnails: document.thumbnails.len(),
                    pending_thumbnails: document.pending_thumbnails.len(),
                    text_snapshots: document.text_snapshots.len(),
                    pending_text_snapshots: document.pending_text_snapshots.len(),
                    annotation_pages: document.annotation_pages.len(),
                    pending_annotation_pages: document.pending_annotation_pages.len(),
                    highlight_index_pages: document.highlight_index.pages.len(),
                    highlight_index_items: document
                        .highlight_index
                        .pages
                        .values()
                        .map(Vec::len)
                        .sum(),
                    search_pages: document.search.pages().len(),
                    search_matches: document.search.match_count(),
                };
                let worker = document
                    .service
                    .as_ref()
                    .map(DocumentService::diagnostics_snapshot)
                    .unwrap_or_default();
                DocumentDiagnosticsSnapshot {
                    document_id: document.document_id,
                    state: match document.state {
                        DocumentState::Opening => "opening",
                        DocumentState::ReadyClean => "ready_clean",
                        DocumentState::ReadyDirty => "ready_dirty",
                        DocumentState::Saving => "saving",
                        DocumentState::Suspended => "suspended",
                        DocumentState::Error => "error",
                    },
                    active: active_index == Some(index),
                    visible: visible_indices.contains(&index),
                    containers,
                    worker,
                }
            })
            .collect();
        DiagnosticsSnapshot::from_documents(
            // memory-stats の physical_mem は Linux/macOS では RSS、Windows では Working Set
            // に対応するため、値の意味を変換せずそのまま記録する。
            resident_memory_bytes,
            LruSnapshot {
                count: self.gpu_lru.len(),
                current_weight_bytes: self.gpu_lru.current_bytes(),
                budget_bytes: self.gpu_lru.budget(),
            },
            LruSnapshot {
                count: self.thumbnail_lru.len(),
                current_weight_bytes: self.thumbnail_lru.current_bytes(),
                budget_bytes: self.thumbnail_lru.budget(),
            },
            visible_indices.len(),
            active_index.and_then(|index| {
                self.documents
                    .get(index)
                    .map(|document| document.document_id)
            }),
            documents,
        )
    }

    pub(super) fn sample_diagnostics(&mut self) {
        let now = Instant::now();
        let phase = self.diagnostics.phase();
        if matches!(
            phase,
            DiagnosticsPhase::Startup | DiagnosticsPhase::DisplayPending
        ) {
            let visible_indices = self.visible_indices();
            let readiness = visible_indices
                .into_iter()
                .filter_map(|index| self.documents.get(index))
                .map(|document| {
                    let unavailable = matches!(
                        document.state,
                        DocumentState::Error | DocumentState::Suspended
                    ) || document
                        .info
                        .as_ref()
                        .is_some_and(|info| info.page_bounds.is_empty());
                    let has_visible_request = !document.visible_tiles.is_empty();
                    let has_pending_visible_request = document
                        .visible_tiles
                        .iter()
                        .any(|key| document.pending_tiles.contains_key(key));
                    let has_visible_result = !document.visible_tiles.is_empty()
                        && document
                            .visible_tiles
                            .iter()
                            .all(|key| document.tiles.contains_key(key));
                    DisplayReadiness {
                        unavailable,
                        render: document.initial_display_render,
                        has_visible_request,
                        has_pending_visible_request,
                        has_visible_result,
                    }
                })
                .collect::<Vec<_>>();
            let allow_empty =
                phase == DiagnosticsPhase::DisplayPending && self.documents.is_empty();
            if display_is_stable(&readiness) {
                // UI 側の既存 visible tile 要求と結果を境界に使い、イベント処理中へ同期書き込みを
                // 挟まず、restore完了と表示到達点を別イベントとして記録する。
                self.diagnostics.display_stable(now);
            } else if display_is_unavailable(&readiness, allow_empty) {
                // 描画失敗や表示不能文書は表示安定とは区別するが、診断の観測自体は継続する。
                self.diagnostics.display_unavailable(now);
            }
        }
        if self.diagnostics.sample_due(now) {
            let resident_memory_bytes =
                memory_stats::memory_stats().map(|memory| memory.physical_mem);
            let snapshot = self.collect_diagnostics_snapshot(resident_memory_bytes);
            self.diagnostics.sample(now, &snapshot);
        }
        if let Some(error) = self.diagnostics.take_error() {
            self.report_diagnostics_error(error);
        }
    }

    pub(super) fn report_diagnostics_error(&mut self, error: String) {
        self.error = Some(match self.error.take() {
            Some(existing) => format!("{existing}\n{error}"),
            None => error,
        });
    }
}

impl RenderPerformance {
    // =================================================================
    // ページ遷移とズームの計測開始
    // =================================================================
    pub(super) fn begin_page_transition(&mut self, target_page: usize, now: Instant) {
        self.page_transition = Some(PageTransitionPerformance {
            target_page,
            input_at: now,
            first_exact_tile: None,
            full_exact_viewport: None,
            cache_hit: None,
            prefetch_used: None,
        });
    }

    pub(super) fn note_page_cache_state(
        &mut self,
        page_index: usize,
        cache_hit: bool,
        prefetch_used: bool,
    ) {
        let Some(measurement) = self
            .page_transition
            .as_mut()
            .filter(|measurement| measurement.target_page == page_index)
        else {
            return;
        };
        if measurement.cache_hit.is_none() {
            measurement.cache_hit = Some(cache_hit);
            measurement.prefetch_used = Some(prefetch_used);
        }
    }

    pub(super) fn begin_zoom(&mut self, target_zoom: f32, canceled_requests: usize, now: Instant) {
        let continuing_gesture = self.zoom.as_ref().is_some_and(|measurement| {
            now.saturating_duration_since(measurement.last_input_at)
                .as_secs_f64()
                <= ZOOM_INPUT_GROUP_IDLE_SECONDS
        });
        let discarded_intermediate_requests = if continuing_gesture {
            self.zoom
                .as_ref()
                .map_or(0, |measurement| measurement.discarded_intermediate_requests)
                .saturating_add(canceled_requests)
        } else {
            // 安定した古いズームへの要求は「中間」処理ではない。同じジェスチャーの後続入力が
            // あった場合だけ、以前の対象が古くなる。
            0
        };
        self.zoom = Some(ZoomPerformance {
            target_zoom,
            last_input_at: now,
            provisional_display: None,
            first_exact_tile: None,
            full_exact_viewport: None,
            discarded_intermediate_requests,
        });
    }

    // =================================================================
    // 描画結果が画面に反映された時刻の記録
    // =================================================================
    pub(super) fn note_paint(
        &mut self,
        page_index: usize,
        zoom: f32,
        provisional_painted: bool,
        exact_visible_painted: bool,
        exact_visible_complete: bool,
        now: Instant,
    ) {
        if let Some(measurement) = self
            .page_transition
            .as_mut()
            .filter(|measurement| measurement.target_page == page_index)
        {
            let elapsed = now.saturating_duration_since(measurement.input_at);
            if exact_visible_painted {
                measurement.first_exact_tile.get_or_insert(elapsed);
            }
            if exact_visible_complete {
                measurement.full_exact_viewport.get_or_insert(elapsed);
            }
        }

        if let Some(measurement) = self
            .zoom
            .as_mut()
            .filter(|measurement| measurement.target_zoom.to_bits() == zoom.to_bits())
        {
            let elapsed = now.saturating_duration_since(measurement.last_input_at);
            if provisional_painted {
                measurement.provisional_display.get_or_insert(elapsed);
            }
            if exact_visible_painted {
                measurement.first_exact_tile.get_or_insert(elapsed);
            }
            if exact_visible_complete {
                measurement.full_exact_viewport.get_or_insert(elapsed);
            }
        }
    }
}

// =================================================================
// 描画時間とメモリの診断表示
// =================================================================
pub(super) fn milliseconds(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1_000.0
}

pub(super) fn debug_duration(duration: Option<Duration>) -> String {
    duration.map_or_else(
        || "pending".to_owned(),
        |duration| format!("{:.1} ms", milliseconds(duration)),
    )
}

pub(super) fn debug_yes_no(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "yes",
        Some(false) => "no",
        None => "pending",
    }
}

pub(super) fn format_memory(bytes: usize) -> String {
    format!("resident memory: {:.1} MiB", bytes as f64 / 1_048_576.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_and_rendered_rows_have_the_same_number_of_columns() {
        let snapshot = DiagnosticsSnapshot::default();
        let document = DocumentDiagnosticsSnapshot::default();

        let expected = HEADER_COLUMNS.len();
        assert_eq!(header_line().split('\t').count(), expected);
        assert_eq!(
            render_event_line("startup", "process_start", 0.0)
                .split('\t')
                .count(),
            expected
        );
        assert_eq!(
            render_sample_line("warmup", "", 1.0, &snapshot)
                .split('\t')
                .count(),
            expected
        );
        assert_eq!(
            render_detail_line("warmup", "rss_threshold", 1.0, &snapshot, &document)
                .split('\t')
                .count(),
            expected
        );
    }

    #[test]
    fn diagnostics_rows_map_every_metric_to_its_header() {
        let document = DocumentDiagnosticsSnapshot {
            document_id: 2001,
            state: "sentinel_state",
            active: true,
            visible: false,
            containers: ContainerCounts {
                tiles: 2011,
                pending_tiles: 2012,
                wanted_tiles: 2013,
                visible_tiles: 2014,
                thumbnails: 2015,
                pending_thumbnails: 2016,
                text_snapshots: 2017,
                pending_text_snapshots: 2018,
                annotation_pages: 2019,
                pending_annotation_pages: 2020,
                highlight_index_pages: 2021,
                highlight_index_items: 2022,
                search_pages: 2023,
                search_matches: 2024,
            },
            worker: WorkerQueueSnapshot {
                foreground: 2025,
                current_viewport: 2026,
                next_viewport: 2027,
                previous_viewport: 2028,
                background: 2029,
                event: 2030,
                scheduled_tiles: 2031,
                scheduled_text_snapshots: 2032,
            },
        };
        let snapshot = DiagnosticsSnapshot {
            physical_mem_bytes: Some(1001),
            gpu_tile_lru: LruSnapshot {
                count: 1002,
                current_weight_bytes: 1003,
                budget_bytes: 1004,
            },
            thumbnail_lru: LruSnapshot {
                count: 1005,
                current_weight_bytes: 1006,
                budget_bytes: 1007,
            },
            tab_count: 1008,
            visible_tab_count: 1009,
            active_document_id: Some(1010),
            containers: ContainerCounts {
                tiles: 1011,
                pending_tiles: 1012,
                wanted_tiles: 1013,
                visible_tiles: 1014,
                thumbnails: 1015,
                pending_thumbnails: 1016,
                text_snapshots: 1017,
                pending_text_snapshots: 1018,
                annotation_pages: 1019,
                pending_annotation_pages: 1020,
                highlight_index_pages: 1021,
                highlight_index_items: 1022,
                search_pages: 1023,
                search_matches: 1024,
            },
            worker: WorkerQueueSnapshot {
                foreground: 1025,
                current_viewport: 1026,
                next_viewport: 1027,
                previous_viewport: 1028,
                background: 1029,
                event: 1030,
                scheduled_tiles: 1031,
                scheduled_text_snapshots: 1032,
            },
            documents: vec![document.clone()],
        };

        let header = header_line();
        let headers = header.split('\t').collect::<Vec<_>>();
        let sample = render_sample_line("sample_phase", "sample_event", 12.345, &snapshot);
        let detail =
            render_detail_line("detail_phase", "detail_event", 67.89, &snapshot, &document);
        let assert_values = |line: &str, expected: &[(&str, &str)]| {
            let values = line.split('\t').collect::<Vec<_>>();
            assert_eq!(values.len(), headers.len());
            for (name, expected) in expected {
                let index = headers
                    .iter()
                    .position(|header| header == name)
                    .unwrap_or_else(|| panic!("missing header {name}"));
                assert_eq!(values[index], *expected, "wrong value for {name}");
            }
        };

        assert_values(
            &sample,
            &[
                ("row_kind", "sample"),
                ("phase", "sample_phase"),
                ("event", "sample_event"),
                ("elapsed_s", "12.345"),
                ("physical_mem_bytes", "1001"),
                ("gpu_tile_lru_count", "1002"),
                ("gpu_tile_lru_current_weight_bytes", "1003"),
                ("gpu_tile_lru_budget_bytes", "1004"),
                ("thumbnail_lru_count", "1005"),
                ("thumbnail_lru_current_weight_bytes", "1006"),
                ("thumbnail_lru_budget_bytes", "1007"),
                ("tab_count", "1008"),
                ("visible_tab_count", "1009"),
                ("active_document_id", "1010"),
                ("tiles", "1011"),
                ("pending_tiles", "1012"),
                ("wanted_tiles", "1013"),
                ("visible_tiles", "1014"),
                ("thumbnails", "1015"),
                ("pending_thumbnails", "1016"),
                ("text_snapshots", "1017"),
                ("pending_text_snapshots", "1018"),
                ("annotation_pages", "1019"),
                ("pending_annotation_pages", "1020"),
                ("highlight_index_pages", "1021"),
                ("highlight_index_items", "1022"),
                ("search_pages", "1023"),
                ("search_matches", "1024"),
                ("foreground_queue", "1025"),
                ("current_viewport_queue", "1026"),
                ("next_viewport_queue", "1027"),
                ("previous_viewport_queue", "1028"),
                ("background_queue", "1029"),
                ("event_queue", "1030"),
                ("scheduled_tiles", "1031"),
                ("scheduled_text_snapshots", "1032"),
            ],
        );
        assert_values(
            &detail,
            &[
                ("row_kind", "detail"),
                ("phase", "detail_phase"),
                ("event", "detail_event"),
                ("elapsed_s", "67.890"),
                ("document_id", "2001"),
                ("document_state", "sentinel_state"),
                ("document_active", "true"),
                ("document_visible", "false"),
                ("document_tiles", "2011"),
                ("document_pending_tiles", "2012"),
                ("document_wanted_tiles", "2013"),
                ("document_visible_tiles", "2014"),
                ("document_thumbnails", "2015"),
                ("document_pending_thumbnails", "2016"),
                ("document_text_snapshots", "2017"),
                ("document_pending_text_snapshots", "2018"),
                ("document_annotation_pages", "2019"),
                ("document_pending_annotation_pages", "2020"),
                ("document_highlight_index_pages", "2021"),
                ("document_highlight_index_items", "2022"),
                ("document_search_pages", "2023"),
                ("document_search_matches", "2024"),
                ("document_foreground_queue", "2025"),
                ("document_current_viewport_queue", "2026"),
                ("document_next_viewport_queue", "2027"),
                ("document_previous_viewport_queue", "2028"),
                ("document_background_queue", "2029"),
                ("document_event_queue", "2030"),
                ("document_scheduled_tiles", "2031"),
                ("document_scheduled_text_snapshots", "2032"),
            ],
        );
    }

    #[test]
    fn diagnostics_phase_transition_and_cadence_are_deterministic() {
        let started = Instant::now();
        let mut state = SamplingState::new(started);
        assert_eq!(state.phase(), DiagnosticsPhase::Startup);
        assert!(state.begin_restore(started));
        assert_eq!(state.phase(), DiagnosticsPhase::Restore);
        assert!(state.restore_complete(started));
        assert_eq!(state.phase(), DiagnosticsPhase::DisplayPending);
        assert!(state.tick(started, None).is_none());
        assert!(state.display_stable(started));
        assert_eq!(state.phase(), DiagnosticsPhase::Warmup);

        let snapshot = DiagnosticsSnapshot::default();
        let first = state.tick(started, snapshot.physical_mem_bytes).unwrap();
        assert_eq!(first.phase, DiagnosticsPhase::Warmup);
        assert!(
            state
                .tick(started + SAMPLE_INTERVAL - Duration::from_millis(1), None)
                .is_none()
        );
        let second = state.tick(started + SAMPLE_INTERVAL, None).unwrap();
        assert_eq!(second.phase, DiagnosticsPhase::Warmup);
        assert!(!second.sampling_started);
        assert!(
            state
                .tick(
                    started + SAMPLE_INTERVAL * 2 - Duration::from_millis(1),
                    None
                )
                .is_none()
        );

        let normal = state.tick(started + WARMUP_DURATION, None).unwrap();
        assert_eq!(normal.phase, DiagnosticsPhase::Sampling);
        assert!(normal.sampling_started);
    }

    #[test]
    fn diagnostics_display_stability_requires_a_visible_tile_signal() {
        let requested = DisplayReadiness {
            has_visible_request: true,
            ..DisplayReadiness::default()
        };
        assert!(!display_is_stable(&[requested]));

        let pending = DisplayReadiness {
            has_visible_request: true,
            has_pending_visible_request: true,
            ..DisplayReadiness::default()
        };
        assert!(!display_is_stable(&[pending]));

        let rendered = DisplayReadiness {
            render: DisplayRenderState::Succeeded,
            has_visible_request: true,
            has_visible_result: true,
            ..DisplayReadiness::default()
        };
        assert!(display_is_stable(&[rendered]));

        let failed = DisplayReadiness {
            unavailable: true,
            ..DisplayReadiness::default()
        };
        assert!(!display_is_stable(&[failed]));
        assert!(display_is_unavailable(&[failed], false));
        assert!(!display_is_stable(&[]));
        assert!(display_is_unavailable(&[], true));
        assert!(!display_is_unavailable(&[], false));
    }

    #[test]
    fn diagnostics_rss_high_water_detail_is_single_shot_until_next_threshold() {
        let started = Instant::now();
        let mut state = SamplingState::new(started);
        state.display_stable(started);
        assert!(!state.tick(started, Some(0)).unwrap().detail_due);

        let threshold = RSS_DETAIL_THRESHOLD_BYTES;
        let first_threshold = started + SAMPLE_INTERVAL;
        assert!(
            state
                .tick(first_threshold, Some(threshold))
                .unwrap()
                .detail_due
        );
        assert!(
            !state
                .tick(first_threshold + SAMPLE_INTERVAL, Some(threshold - 1))
                .unwrap()
                .detail_due
        );
        assert!(
            state
                .tick(
                    first_threshold + SAMPLE_INTERVAL * 2,
                    Some(threshold + RSS_DETAIL_THRESHOLD_BYTES),
                )
                .unwrap()
                .detail_due
        );
    }
}
