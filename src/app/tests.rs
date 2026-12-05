use super::*;

use super::rendering::{logical_tile_rect, tile_specs_intersecting_viewport};
use crate::domain::annotation::{AnnotationId, AnnotationKind, AnnotationSummary};
use crate::domain::document::SearchMatch;
use crate::domain::lifecycle::external_reload_is_ready;
use crate::domain::search::SearchCursor;
use crate::domain::selection::{PageLink, PageQuad};
use eframe::egui::LayerId;
use mupdf::Size;
use mupdf::pdf::PdfDocument;

#[test]
fn repaint_delay_policy_returns_to_idle_after_work_completes() {
    let mut has_active_work = false;
    let mut has_external_wait = false;
    let idle_before_work = repaint_delay(has_active_work, has_external_wait);

    has_external_wait = true;
    let external_wait_delay = repaint_delay(has_active_work, has_external_wait);
    has_active_work = true;
    let active_work_delay = repaint_delay(has_active_work, has_external_wait);

    has_active_work = false;
    has_external_wait = false;
    let idle_after_work = repaint_delay(has_active_work, has_external_wait);

    assert!(active_work_delay > Duration::ZERO);
    assert!(active_work_delay < external_wait_delay);
    assert!(external_wait_delay < idle_before_work);
    assert_eq!(idle_after_work, idle_before_work);
}

#[test]
fn stopped_autoscroll_uses_the_idle_repaint_interval() {
    let mut tab = DocumentTab::new(1, PathBuf::from("test.pdf"), 0, None);
    tab.state = DocumentState::ReadyClean;
    let mut autoscroll = AutoscrollState {
        anchor: Pos2::new(5.0, 5.0),
        requested_offset: None,
    };

    tab.view.autoscroll = Some(autoscroll);
    assert_eq!(
        repaint_delay(tab.has_active_work(), false),
        IDLE_REPAINT_DELAY
    );
    autoscroll.requested_offset = Some(Vec2::new(0.0, 20.0));
    tab.view.autoscroll = Some(autoscroll);
    assert_eq!(
        repaint_delay(tab.has_active_work(), false),
        ACTIVE_REPAINT_DELAY
    );
}

#[test]
fn hidden_fit_render_deadline_does_not_schedule_repaints() {
    let now = Instant::now();
    let mut documents = vec![
        DocumentTab::new(1, PathBuf::from("hidden.pdf"), 0, None),
        DocumentTab::new(2, PathBuf::from("visible.pdf"), 0, None),
    ];
    documents[0].fit_render_deadline = Some(now);

    assert_eq!(earliest_visible_fit_render_deadline(&documents, &[1]), None);

    documents[1].fit_render_deadline = Some(now + Duration::from_millis(125));
    assert_eq!(
        earliest_visible_fit_render_deadline(&documents, &[1]),
        Some(now + Duration::from_millis(125))
    );
}

#[test]
fn selection_tracking_requires_a_queued_request_and_preserves_newer_work() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("selection-tracking.pdf");
    write_blank_pdf(&path);
    let mut tab = DocumentTab::new(1, path.clone(), 0, None);

    tab.service = None;
    tab.request_selection(0, PagePoint::new(0.0, 0.0), PagePoint::new(1.0, 1.0));
    assert!(!tab.has_active_selection_request());

    tab.service = Some(DocumentService::spawn(path));
    tab.request_selection(0, PagePoint::new(0.0, 0.0), PagePoint::new(1.0, 1.0));
    tab.request_selection(0, PagePoint::new(0.1, 0.1), PagePoint::new(0.9, 0.9));
    assert!(tab.has_active_selection_request());

    tab.selection_request_completed(2);
    assert!(tab.has_active_selection_request());
    tab.selection_request_failed();
    assert!(!tab.has_active_selection_request());
}

#[test]
fn selection_tracking_keeps_new_work_after_invalidation_and_clears_on_disconnect() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("selection-invalidation.pdf");
    write_blank_pdf(&path);
    let mut tab = DocumentTab::new(2, path, 0, None);

    tab.request_selection(0, PagePoint::new(0.0, 0.0), PagePoint::new(1.0, 1.0));
    tab.clear_selection();
    assert!(!tab.has_active_selection_request());
    tab.request_selection(0, PagePoint::new(0.2, 0.2), PagePoint::new(0.8, 0.8));
    assert!(tab.has_active_selection_request());

    tab.selection_request_failed();
    assert!(tab.has_active_selection_request());
    tab.selection_request_completed(3);
    assert!(!tab.has_active_selection_request());

    tab.request_selection(0, PagePoint::new(0.3, 0.3), PagePoint::new(0.7, 0.7));
    tab.mark_worker_disconnected();
    assert!(!tab.has_active_selection_request());
}

#[test]
fn outline_tracking_counts_only_successful_queue_until_terminal_event() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("outline-tracking.pdf");
    write_blank_pdf(&path);

    let mut unavailable = DocumentTab::new(3, path.clone(), 0, None);
    unavailable.service = None;
    assert!(!unavailable.request_outline());
    assert!(!unavailable.outline_in_flight);

    let mut completed = DocumentTab::new(4, path.clone(), 0, None);
    assert!(completed.request_outline());
    assert!(completed.outline_in_flight);
    completed.outline_request_completed();
    assert!(!completed.outline_in_flight);

    let mut failed = DocumentTab::new(5, path.clone(), 0, None);
    assert!(failed.request_outline());
    failed.outline_request_failed();
    assert!(!failed.outline_in_flight);
    assert!(failed.outline_requested);
    assert!(!failed.request_outline());

    let mut invalidated = DocumentTab::new(6, path, 0, None);
    assert!(invalidated.request_outline());
    invalidated.invalidate_outline_request();
    assert!(!invalidated.outline_in_flight);
    assert!(!invalidated.outline_requested);

    let mut canceled = DocumentTab::new(7, directory.path().join("outline-cancel.pdf"), 0, None);
    assert!(canceled.request_outline());
    canceled.cancel_outline_request();
    assert!(!canceled.outline_in_flight);
    assert!(!canceled.outline_requested);
}

#[test]
fn render_failure_clears_only_matching_pending_tile_in_all_builds() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("render-failure-tracking.pdf");
    write_blank_pdf(&path);
    let mut app = PrototypeApp::from_startup(
        vec![path],
        SessionStore::new(directory.path().join("session.json")),
    );
    finish_async_document_open(&mut app);

    let tab = &mut app.documents[0];
    tab.service = None;
    tab.state = DocumentState::ReadyClean;
    tab.outline_in_flight = false;
    let revision = tab.info.as_ref().unwrap().revision;
    let spec = TileSpec {
        pixel_x: 0,
        pixel_y: 0,
        pixel_width: 32,
        pixel_height: 32,
    };
    let failed_request = TileRequest {
        page_index: 0,
        zoom: 1.0,
        pixels_per_point: 1.0,
        scale: 1.0,
        generation: tab.view.generation,
        expected_revision: revision,
        spec,
        priority: RenderPriority::Visible,
    };
    let other_request = TileRequest {
        page_index: 0,
        zoom: 1.1,
        ..failed_request
    };
    let failed_key = TileCacheKey::from_request(tab.document_id, &failed_request);
    let other_key = TileCacheKey::from_request(tab.document_id, &other_request);
    tab.pending_tiles.insert(failed_key, failed_request);
    tab.pending_tiles.insert(other_key, other_request);
    assert!(tab.has_active_work());

    app.receive_render_failure(0, failed_request);
    assert!(!app.documents[0].pending_tiles.contains_key(&failed_key));
    assert!(app.documents[0].pending_tiles.contains_key(&other_key));
    assert!(app.documents[0].has_active_work());

    app.receive_render_failure(0, other_request);
    assert!(app.documents[0].pending_tiles.is_empty());
    assert!(!app.documents[0].has_active_work());
}

#[test]
fn hidden_suspended_resume_candidate_is_not_active_until_reopened() {
    let directory = tempfile::tempdir().unwrap();
    let first_path = directory.path().join("hidden-resume.pdf");
    let second_path = directory.path().join("visible-resume.pdf");
    write_blank_pdf(&first_path);
    write_blank_pdf(&second_path);
    let mut app = PrototypeApp::from_startup(
        vec![first_path.clone(), second_path],
        SessionStore::new(directory.path().join("session.json")),
    );
    finish_async_document_opens(&mut app);
    for tab in &mut app.documents {
        tab.outline_in_flight = false;
    }

    let expected = app.documents[0].info.as_ref().unwrap().version;
    let candidate = DocumentVersion {
        length: expected.length + 1,
        ..expected
    };
    app.documents[0].suspend();
    app.select_tab(1);
    assert!(!app.is_visible_index(0));

    app.apply_external_poll_action(0, first_path, ExternalPollAction::Resume((candidate, 2)));
    assert_eq!(app.documents[0].state, DocumentState::Suspended);
    assert!(app.documents[0].external_resume_in_flight);
    assert!(!app.documents[0].has_active_work());
    assert!(!app.has_active_work());
    let external_wait_delay = repaint_delay(app.has_active_work(), app.has_external_wait());
    let idle_delay = repaint_delay(false, false);
    assert!(external_wait_delay > Duration::ZERO);
    assert!(external_wait_delay < idle_delay);

    app.select_tab(0);
    assert_eq!(app.documents[0].state, DocumentState::Opening);
    assert!(app.documents[0].has_active_work());
    let active_work_delay = repaint_delay(app.has_active_work(), app.has_external_wait());
    assert!(active_work_delay > Duration::ZERO);
    assert!(active_work_delay < external_wait_delay);
    finish_async_resume_failure(&mut app);
}

fn write_blank_pdf(path: &Path) {
    let path_text = path.to_str().unwrap();
    let mut document = PdfDocument::new();
    let _page = document.new_page(Size::new(300.0, 400.0)).unwrap();
    document.save(path_text).unwrap();
}

fn replace_with_blank_pdf(path: &Path, replacement: &Path) {
    write_blank_pdf(replacement);
    std::fs::remove_file(path).unwrap();
    std::fs::rename(replacement, path).unwrap();
}

fn overwrite_with_blank_pdf(path: &Path, replacement: &Path, page_count: usize) {
    let mut document = PdfDocument::new();
    for _ in 0..page_count {
        let _page = document.new_page(Size::new(300.0, 400.0)).unwrap();
    }
    document.save(replacement.to_str().unwrap()).unwrap();
    std::fs::write(path, std::fs::read(replacement).unwrap()).unwrap();
}

fn saved_tab(path: PathBuf, page_index: usize) -> SessionTab {
    SessionTab {
        path,
        view: SessionView {
            page_index,
            page_x: 0.5,
            page_y: 0.5,
            display: SessionDisplayMode::Continuous,
            zoom_mode: SessionZoomMode::FitWidth,
            zoom: 1.0,
        },
    }
}

fn single_pane_layout(tab_count: usize, selected_tab: usize) -> SessionLayout {
    SessionLayout {
        entries: (0..tab_count)
            .map(|tab_index| SessionEntry::Single { tab_index })
            .collect(),
        active_tab: Some(selected_tab),
    }
}

fn runtime_tab_ids(count: usize) -> (tempfile::TempDir, Vec<TabId>) {
    let directory = tempfile::tempdir().unwrap();
    let mut tabs = TabState::new();
    for index in 0..count {
        let path = directory.path().join(format!("runtime-{index}.pdf"));
        std::fs::File::create(path.clone()).unwrap();
        tabs.open(canonical_document_path(&path).unwrap());
    }
    let ids = tabs.tabs().iter().map(|tab| tab.id()).collect();
    (directory, ids)
}

#[test]
fn rename_tracking_finds_the_original_identity_when_old_path_is_recreated() {
    let directory = tempfile::tempdir().unwrap();
    let old_path = directory.path().join("source.pdf");
    let renamed_path = directory.path().join("renamed.pdf");
    write_blank_pdf(&old_path);
    let expected = read_document_version(&old_path).unwrap();
    std::fs::rename(&old_path, &renamed_path).unwrap();
    write_blank_pdf(&old_path);

    assert_ne!(read_document_version(&old_path).unwrap(), expected);
    assert_eq!(
        find_same_folder_rename(&old_path, expected),
        Some(renamed_path)
    );
}

#[test]
fn direct_overwrite_keeps_identity_but_requires_two_stable_observations() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("direct-overwrite.pdf");
    write_blank_pdf(&path);
    let expected = read_document_version(&path).unwrap();
    std::fs::write(&path, b"%PDF-1.7\n% overwritten\n").unwrap();
    let current = read_document_version(&path).unwrap();

    assert!(same_file_identity(current, expected));
    assert_ne!(current, expected);
    assert!(!external_reload_is_ready(Some((current, 1)), None, false));
    assert!(external_reload_is_ready(Some((current, 2)), None, false));
}

#[test]
fn atomic_replace_changes_identity_and_is_the_only_case_that_needs_rename_scan() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("atomic-source.pdf");
    let replacement = directory.path().join("atomic-replacement.pdf");
    write_blank_pdf(&path);
    let expected = read_document_version(&path).unwrap();
    write_blank_pdf(&replacement);
    std::fs::rename(&replacement, &path).unwrap();
    let current = read_document_version(&path).unwrap();

    assert!(!same_file_identity(current, expected));
    assert_eq!(find_same_folder_rename(&path, expected), None);
}

fn finish_async_document_open(app: &mut PrototypeApp) {
    let context = egui::Context::default();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while app.documents[0].state == DocumentState::Opening && std::time::Instant::now() < deadline {
        app.receive_document_events(&context);
        if app.documents[0].state == DocumentState::Opening {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    assert_ne!(app.documents[0].state, DocumentState::Opening);
    assert!(app.documents[0].info.is_some());
}

fn finish_async_resume_failure(app: &mut PrototypeApp) {
    let context = egui::Context::default();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while app.documents[0].state == DocumentState::Opening && std::time::Instant::now() < deadline {
        app.receive_document_events(&context);
        if app.documents[0].state == DocumentState::Opening {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    assert_eq!(app.documents[0].state, DocumentState::Suspended);
    assert!(app.documents[0].service.is_none());
}

fn finish_async_document_opens(app: &mut PrototypeApp) {
    let context = egui::Context::default();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while app
        .documents
        .iter()
        .any(|document| document.state == DocumentState::Opening)
        && std::time::Instant::now() < deadline
    {
        app.receive_document_events(&context);
        if app
            .documents
            .iter()
            .any(|document| document.state == DocumentState::Opening)
        {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    assert!(
        app.documents
            .iter()
            .all(|document| document.state != DocumentState::Opening)
    );
    assert!(app.documents.iter().all(|document| document.info.is_some()));
}

#[cfg(debug_assertions)]
fn diagnostics_tile_request(
    app: &PrototypeApp,
    page_index: usize,
    spec: TileSpec,
    priority: RenderPriority,
    generation: u64,
) -> TileRequest {
    let tab = &app.documents[0];
    TileRequest {
        page_index,
        zoom: 1.0,
        pixels_per_point: 1.0,
        scale: 1.0,
        generation,
        expected_revision: tab.info.as_ref().unwrap().revision,
        spec,
        priority,
    }
}

#[cfg(debug_assertions)]
fn install_pending_tile(
    app: &mut PrototypeApp,
    request: TileRequest,
    visible: bool,
) -> TileCacheKey {
    let tab = &mut app.documents[0];
    let key = TileCacheKey::from_request(tab.document_id, &request);
    tab.wanted_tiles.insert(key);
    if visible {
        tab.visible_tiles.insert(key);
    }
    tab.pending_tiles.insert(key, request);
    key
}

#[cfg(debug_assertions)]
fn pending_visible_tile_request(app: &mut PrototypeApp) -> TileRequest {
    let generation = app.documents[0].view.generation;
    let request = diagnostics_tile_request(
        app,
        0,
        TileSpec {
            pixel_x: 0,
            pixel_y: 0,
            pixel_width: 512,
            pixel_height: 512,
        },
        RenderPriority::Visible,
        generation,
    );
    install_pending_tile(app, request, true);
    request
}

#[cfg(debug_assertions)]
fn receive_until_document_error(app: &mut PrototypeApp) {
    let context = egui::Context::default();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while app.documents[0].error.is_none() && std::time::Instant::now() < deadline {
        app.receive_document_events(&context);
        if app.documents[0].error.is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    assert!(app.documents[0].error.is_some());
}

#[cfg(debug_assertions)]
fn wait_for_worker_events(app: &PrototypeApp, baseline: usize, additional: usize) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while app.documents[0]
        .service
        .as_ref()
        .unwrap()
        .diagnostics_snapshot()
        .event
        < baseline.saturating_add(additional)
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        app.documents[0]
            .service
            .as_ref()
            .unwrap()
            .diagnostics_snapshot()
            .event
            >= baseline.saturating_add(additional)
    );
}

#[cfg(debug_assertions)]
fn diagnostics_file_contents(directory: &tempfile::TempDir) -> String {
    let diagnostics_directory = directory.path().join("diagnostics");
    let path = std::fs::read_dir(diagnostics_directory)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    std::fs::read_to_string(path).unwrap()
}

fn create_dirty_external_conflict(app: &mut PrototypeApp, path: &Path) -> DocumentVersion {
    let quad = PageQuad {
        upper_left: PagePoint::new(20.0, 20.0),
        upper_right: PagePoint::new(80.0, 20.0),
        lower_left: PagePoint::new(20.0, 40.0),
        lower_right: PagePoint::new(80.0, 40.0),
    };
    let selection_generation = app.documents[0].selection_generation;
    app.documents[0].selection = Some(SelectionSnapshot {
        page_index: 0,
        text: "selected text".to_owned(),
        display_quads: vec![quad],
        quads: vec![quad],
        generation: selection_generation,
        #[cfg(debug_assertions)]
        extraction_time: Duration::ZERO,
    });
    app.create_highlight();

    let context = egui::Context::default();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while (app.documents[0].pending_edits > 0 || app.documents[0].edit_history.is_empty())
        && std::time::Instant::now() < deadline
    {
        app.receive_document_events(&context);
        if app.documents[0].pending_edits > 0 || app.documents[0].edit_history.is_empty() {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    assert_eq!(app.documents[0].pending_edits, 0);
    assert!(!app.documents[0].edit_history.is_empty());
    assert_eq!(app.documents[0].state, DocumentState::ReadyDirty);

    let expected = app.documents[0].info.as_ref().unwrap().version;
    let replacement = path.with_file_name("external-conflict-replacement.pdf");
    overwrite_with_blank_pdf(path, &replacement, 2);
    let current = read_document_version(path).unwrap();
    assert!(same_file_identity(current, expected));
    assert_ne!(current, expected);

    for _ in 0..2 {
        app.last_external_check = Instant::now() - Duration::from_secs(1);
        app.check_external_changes();
    }
    assert_eq!(
        app.documents[0].external_conflict,
        Some(ExternalConflict { version: current })
    );
    current
}

fn install_annotation_editor_draft(app: &mut PrototypeApp, text: &str) {
    let document_id = app.documents[0].document_id;
    let annotation = AnnotationSummary {
        id: AnnotationId {
            page_index: 0,
            xref: 1,
        },
        kind: AnnotationKind::Highlight,
        contents: "original editor text".to_owned(),
        color: None,
        can_edit_contents: true,
        can_edit_color: true,
        can_delete: true,
    };
    let mut editor = AnnotationEditorState::from_summary(
        document_id,
        app.documents[0].info.as_ref().unwrap().revision,
        &annotation,
    );
    editor.buffer.contents = text.to_owned();
    app.annotation_editor = Some(editor);
}

#[test]
fn conflicted_reload_cancel_preserves_unsaved_edits_and_editor_draft() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("conflicted-reload-cancel.pdf");
    write_blank_pdf(&path);
    let mut app = PrototypeApp::from_startup(
        vec![path.clone()],
        SessionStore::new(directory.path().join("session.json")),
    );
    finish_async_document_open(&mut app);
    let conflict_version = create_dirty_external_conflict(&mut app, &path);
    install_annotation_editor_draft(&mut app, "preserved editor draft");
    let document_id = app.documents[0].document_id;
    let original_version = app.documents[0].info.as_ref().unwrap().version;
    let edit_count = app.documents[0].edit_history.len();

    app.request_conflicted_document_reload_confirmation(document_id);
    assert_eq!(app.discard_reload_confirmation, Some(document_id));
    app.cancel_conflicted_document_reload();

    assert!(app.discard_reload_confirmation.is_none());
    assert!(!app.documents[0].reload_in_flight);
    assert_eq!(app.documents[0].state, DocumentState::ReadyDirty);
    assert_eq!(
        app.documents[0].info.as_ref().unwrap().version,
        original_version
    );
    assert_eq!(app.documents[0].edit_history.len(), edit_count);
    assert_eq!(
        app.documents[0].external_conflict,
        Some(ExternalConflict {
            version: conflict_version
        })
    );
    assert_eq!(
        app.annotation_editor
            .as_ref()
            .map(|editor| editor.buffer.contents.as_str()),
        Some("preserved editor draft")
    );
}

#[test]
fn conflicted_reload_holds_edits_until_latest_external_version_loads() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("conflicted-reload-success.pdf");
    write_blank_pdf(&path);
    let mut app = PrototypeApp::from_startup(
        vec![path.clone()],
        SessionStore::new(directory.path().join("session.json")),
    );
    finish_async_document_open(&mut app);
    let conflict_version = create_dirty_external_conflict(&mut app, &path);
    install_annotation_editor_draft(&mut app, "discard after successful reload");
    let document_id = app.documents[0].document_id;
    let original_version = app.documents[0].info.as_ref().unwrap().version;
    let edit_count = app.documents[0].edit_history.len();
    app.annotation_picker = Some(AnnotationPickerState {
        document_id,
        revision: app.documents[0].info.as_ref().unwrap().revision,
        candidates: Vec::new(),
    });

    app.request_conflicted_document_reload_confirmation(document_id);
    let newest_replacement = path.with_file_name("conflicted-reload-newest.pdf");
    overwrite_with_blank_pdf(&path, &newest_replacement, 3);
    // 更新時刻の分解能に依存せず、外部版を区別できる fixture にする。
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(conflict_version.modified)
        .unwrap();
    let newest_version = read_document_version(&path).unwrap();
    assert_eq!(newest_version.modified, conflict_version.modified);
    assert_ne!(newest_version.length, conflict_version.length);
    assert_ne!(newest_version, conflict_version);
    app.confirm_conflicted_document_reload();

    assert!(app.documents[0].reload_in_flight);
    assert_eq!(app.documents[0].state, DocumentState::ReadyDirty);
    assert_eq!(
        app.documents[0].info.as_ref().unwrap().version,
        original_version
    );
    assert_eq!(app.documents[0].edit_history.len(), edit_count);
    assert_eq!(
        app.documents[0].external_conflict,
        Some(ExternalConflict {
            version: conflict_version
        })
    );
    assert_eq!(
        app.annotation_editor
            .as_ref()
            .map(|editor| editor.buffer.contents.as_str()),
        Some("discard after successful reload")
    );
    assert!(app.annotation_picker.is_some());

    let context = egui::Context::default();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while app.documents[0].reload_in_flight && std::time::Instant::now() < deadline {
        app.receive_document_events(&context);
        if app.documents[0].reload_in_flight {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    assert!(!app.documents[0].reload_in_flight);
    assert_eq!(app.documents[0].state, DocumentState::ReadyClean);
    assert_eq!(
        app.documents[0].info.as_ref().unwrap().version,
        newest_version
    );
    assert_eq!(app.documents[0].info.as_ref().unwrap().page_bounds.len(), 3);
    assert!(app.documents[0].edit_history.is_empty());
    assert!(app.documents[0].external_conflict.is_none());
    assert!(app.annotation_editor.is_none());
    assert!(app.annotation_picker.is_none());
}

#[test]
fn conflicted_reload_failure_keeps_unsaved_edits_and_both_editor_states() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("conflicted-reload-failure.pdf");
    write_blank_pdf(&path);
    let mut app = PrototypeApp::from_startup(
        vec![path.clone()],
        SessionStore::new(directory.path().join("session.json")),
    );
    finish_async_document_open(&mut app);
    let conflict_version = create_dirty_external_conflict(&mut app, &path);
    install_annotation_editor_draft(&mut app, "retain after reload failure");
    let document_id = app.documents[0].document_id;
    let original_version = app.documents[0].info.as_ref().unwrap().version;
    let edit_count = app.documents[0].edit_history.len();
    app.annotation_picker = Some(AnnotationPickerState {
        document_id,
        revision: app.documents[0].info.as_ref().unwrap().revision,
        candidates: Vec::new(),
    });
    std::fs::remove_file(&path).unwrap();

    app.request_conflicted_document_reload_confirmation(document_id);
    app.confirm_conflicted_document_reload();
    assert!(app.documents[0].reload_in_flight);

    let context = egui::Context::default();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while app.documents[0].reload_in_flight && std::time::Instant::now() < deadline {
        app.receive_document_events(&context);
        if app.documents[0].reload_in_flight {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    assert!(!app.documents[0].reload_in_flight);
    assert!(app.documents[0].error.is_some());
    assert_eq!(app.documents[0].state, DocumentState::ReadyDirty);
    assert_eq!(
        app.documents[0].info.as_ref().unwrap().version,
        original_version
    );
    assert_eq!(app.documents[0].edit_history.len(), edit_count);
    assert_eq!(
        app.documents[0].external_conflict,
        Some(ExternalConflict {
            version: conflict_version
        })
    );
    assert_eq!(
        app.annotation_editor
            .as_ref()
            .map(|editor| editor.buffer.contents.as_str()),
        Some("retain after reload failure")
    );
    assert!(app.annotation_picker.is_some());
}

#[test]
fn conflicted_reload_revalidates_the_target_before_sending() {
    let directory = tempfile::tempdir().unwrap();
    let conflicted_path = directory.path().join("conflicted-reload-target.pdf");
    let other_path = directory.path().join("conflicted-reload-other.pdf");
    write_blank_pdf(&conflicted_path);
    write_blank_pdf(&other_path);
    let mut app = PrototypeApp::from_startup(
        vec![conflicted_path.clone(), other_path],
        SessionStore::new(directory.path().join("session.json")),
    );
    finish_async_document_opens(&mut app);
    app.select_tab(0);
    create_dirty_external_conflict(&mut app, &conflicted_path);
    let target_id = app.documents[0].document_id;
    let other_id = app.documents[1].document_id;

    app.request_conflicted_document_reload_confirmation(target_id);
    app.select_tab(1);
    app.confirm_conflicted_document_reload();

    assert_eq!(app.active_index(), Some(1));
    assert!(app.documents[0].reload_in_flight);
    assert_eq!(app.documents[0].document_id, target_id);
    assert_eq!(app.documents[1].document_id, other_id);
    assert!(!app.documents[1].reload_in_flight);
}

#[test]
fn conflicted_reload_does_not_target_another_document_after_close() {
    let directory = tempfile::tempdir().unwrap();
    let conflicted_path = directory.path().join("conflicted-reload-closed.pdf");
    let other_path = directory.path().join("conflicted-reload-survivor.pdf");
    write_blank_pdf(&conflicted_path);
    write_blank_pdf(&other_path);
    let mut app = PrototypeApp::from_startup(
        vec![conflicted_path.clone(), other_path],
        SessionStore::new(directory.path().join("session.json")),
    );
    finish_async_document_opens(&mut app);
    app.select_tab(0);
    create_dirty_external_conflict(&mut app, &conflicted_path);
    let closed_id = app.documents[0].document_id;
    let remaining_id = app.documents[1].document_id;

    app.request_conflicted_document_reload_confirmation(closed_id);
    app.remove_tab_now(0);
    app.confirm_conflicted_document_reload();

    assert!(app.discard_reload_confirmation.is_none());
    assert_eq!(app.documents.len(), 1);
    assert_eq!(app.documents[0].document_id, remaining_id);
    assert!(!app.documents[0].reload_in_flight);
    assert!(app.documents[0].external_conflict.is_none());
}

#[test]
fn conflicted_reload_waits_for_an_in_flight_save() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("conflicted-reload-saving.pdf");
    write_blank_pdf(&path);
    let mut app = PrototypeApp::from_startup(
        vec![path.clone()],
        SessionStore::new(directory.path().join("session.json")),
    );
    finish_async_document_open(&mut app);
    let conflict_version = create_dirty_external_conflict(&mut app, &path);
    install_annotation_editor_draft(&mut app, "preserved during save");
    let document_id = app.documents[0].document_id;

    app.request_conflicted_document_reload_confirmation(document_id);
    app.documents[0].save_in_flight = true;
    app.confirm_conflicted_document_reload();

    assert!(!app.documents[0].reload_in_flight);
    assert_eq!(app.documents[0].state, DocumentState::ReadyDirty);
    assert_eq!(
        app.documents[0].external_conflict,
        Some(ExternalConflict {
            version: conflict_version
        })
    );
    assert_eq!(
        app.annotation_editor
            .as_ref()
            .map(|editor| editor.buffer.contents.as_str()),
        Some("preserved during save")
    );
    assert!(app.documents[0].error.is_some());
}

fn receive_rename_scan_result(
    app: &mut PrototypeApp,
    path: &Path,
    expected: DocumentVersion,
    observed_current: Option<DocumentVersion>,
    candidate: Option<(PathBuf, DocumentVersion)>,
) -> HashSet<u64> {
    let document_id = app.documents[0].document_id;
    app.documents[0].rename_scan_in_flight = true;
    app.rename_scan_result_sender
        .send(RenameScanResult {
            document_id,
            path: path.to_path_buf(),
            expected,
            observed_current,
            candidate,
        })
        .unwrap();
    app.receive_rename_scan_results()
}

#[test]
fn rename_scan_miss_adopts_atomic_replacement_after_two_stable_results() {
    let directory = tempfile::tempdir().unwrap();
    let directory_path = std::fs::canonicalize(directory.path()).unwrap();
    let path = directory_path.join("atomic-source.pdf");
    let replacement = directory_path.join("atomic-replacement.pdf");
    write_blank_pdf(&path);
    let mut app = PrototypeApp::from_startup(
        vec![path.clone()],
        SessionStore::new(directory_path.join("session.json")),
    );
    finish_async_document_open(&mut app);
    let expected = app.documents[0].info.as_ref().unwrap().version;
    replace_with_blank_pdf(&path, &replacement);
    let current = read_document_version(&path).unwrap();

    assert!(
        receive_rename_scan_result(&mut app, &path, expected, Some(current), None)
            .contains(&app.documents[0].document_id)
    );
    assert_eq!(app.documents[0].external_candidate, Some((current, 1)));
    assert!(!app.documents[0].reload_in_flight);

    receive_rename_scan_result(&mut app, &path, expected, Some(current), None);
    assert_eq!(app.documents[0].external_candidate, Some((current, 2)));
    assert!(app.documents[0].reload_in_flight);
}

#[test]
fn rename_scan_waits_through_delete_and_recreate_before_reload() {
    let directory = tempfile::tempdir().unwrap();
    let directory_path = std::fs::canonicalize(directory.path()).unwrap();
    let path = directory_path.join("delete-recreate.pdf");
    write_blank_pdf(&path);
    let mut app = PrototypeApp::from_startup(
        vec![path.clone()],
        SessionStore::new(directory_path.join("session.json")),
    );
    finish_async_document_open(&mut app);
    let expected = app.documents[0].info.as_ref().unwrap().version;
    let _expected_handle = std::fs::File::open(&path).unwrap();

    std::fs::remove_file(&path).unwrap();
    receive_rename_scan_result(&mut app, &path, expected, None, None);
    assert!(app.documents[0].external_candidate.is_none());
    assert!(!app.documents[0].reload_in_flight);

    write_blank_pdf(&path);
    let recreated = read_document_version(&path).unwrap();
    receive_rename_scan_result(&mut app, &path, expected, Some(recreated), None);
    assert_eq!(app.documents[0].external_candidate, Some((recreated, 1)));
    receive_rename_scan_result(&mut app, &path, expected, Some(recreated), None);
    assert!(app.documents[0].reload_in_flight);
}

#[test]
fn stale_rename_scan_result_is_discarded_and_new_version_starts_over() {
    let directory = tempfile::tempdir().unwrap();
    let directory_path = std::fs::canonicalize(directory.path()).unwrap();
    let path = directory_path.join("stale-scan.pdf");
    let first_replacement = directory_path.join("stale-first.pdf");
    let second_replacement = directory_path.join("stale-second.pdf");
    write_blank_pdf(&path);
    let mut app = PrototypeApp::from_startup(
        vec![path.clone()],
        SessionStore::new(directory_path.join("session.json")),
    );
    finish_async_document_open(&mut app);
    let expected = app.documents[0].info.as_ref().unwrap().version;
    let _expected_handle = std::fs::File::open(&path).unwrap();
    replace_with_blank_pdf(&path, &first_replacement);
    let stale = read_document_version(&path).unwrap();
    replace_with_blank_pdf(&path, &second_replacement);
    let current = read_document_version(&path).unwrap();
    assert_ne!(stale, current);
    assert!(!same_file_identity(current, expected));

    let accepted = receive_rename_scan_result(&mut app, &path, expected, Some(stale), None);
    assert!(accepted.is_empty());
    assert!(app.documents[0].external_candidate.is_none());

    let accepted = receive_rename_scan_result(&mut app, &path, expected, Some(current), None);
    assert!(accepted.contains(&app.documents[0].document_id));
    assert_eq!(app.documents[0].external_candidate, Some((current, 1)));
}

#[test]
fn rename_candidate_wins_over_replacement_version_in_scan_result() {
    let directory = tempfile::tempdir().unwrap();
    let directory_path = std::fs::canonicalize(directory.path()).unwrap();
    let path = directory_path.join("rename-source.pdf");
    let renamed = directory_path.join("rename-target.pdf");
    write_blank_pdf(&path);
    let mut app = PrototypeApp::from_startup(
        vec![path.clone()],
        SessionStore::new(directory_path.join("session.json")),
    );
    finish_async_document_open(&mut app);
    let expected = app.documents[0].info.as_ref().unwrap().version;
    std::fs::rename(&path, &renamed).unwrap();
    write_blank_pdf(&path);
    let replacement = read_document_version(&path).unwrap();

    receive_rename_scan_result(
        &mut app,
        &path,
        expected,
        Some(replacement),
        Some((renamed.clone(), expected)),
    );
    assert_eq!(app.tabs.tabs()[0].path(), renamed.as_path());
    assert!(app.documents[0].external_candidate.is_none());
}

#[test]
fn rename_scan_result_routes_dirty_conflict_and_recovers_failed_visible_suspended_tab() {
    let directory = tempfile::tempdir().unwrap();
    let directory_path = std::fs::canonicalize(directory.path()).unwrap();
    let path = directory_path.join("conflict-resume.pdf");
    let first_replacement = directory_path.join("conflict-replacement.pdf");
    let second_replacement = directory_path.join("resume-replacement.pdf");
    write_blank_pdf(&path);
    let mut app = PrototypeApp::from_startup(
        vec![path.clone()],
        SessionStore::new(directory_path.join("session.json")),
    );
    finish_async_document_open(&mut app);
    let expected = app.documents[0].info.as_ref().unwrap().version;
    let _expected_handle = std::fs::File::open(&path).unwrap();
    replace_with_blank_pdf(&path, &first_replacement);
    let current = read_document_version(&path).unwrap();

    app.documents[0].state = DocumentState::ReadyDirty;
    receive_rename_scan_result(&mut app, &path, expected, Some(current), None);
    receive_rename_scan_result(&mut app, &path, expected, Some(current), None);
    assert_eq!(
        app.documents[0].external_conflict,
        Some(ExternalConflict { version: current })
    );

    app.documents[0].state = DocumentState::Suspended;
    app.documents[0].service = None;
    app.documents[0].external_candidate = None;
    app.documents[0].external_conflict = None;
    app.documents[0].resume_expected_version = Some(expected);
    app.documents[0].resume(path.clone(), expected);
    finish_async_resume_failure(&mut app);
    assert_eq!(app.documents[0].failed_external_version, Some(expected));

    replace_with_blank_pdf(&path, &second_replacement);
    let current = read_document_version(&path).unwrap();
    receive_rename_scan_result(&mut app, &path, expected, Some(current), None);
    receive_rename_scan_result(&mut app, &path, expected, Some(current), None);
    assert_eq!(app.documents[0].state, DocumentState::Opening);
    assert_eq!(app.documents[0].resume_expected_version, Some(current));
    assert!(app.documents[0].service.is_some());
}

#[test]
fn external_resume_opened_event_rebuilds_suspended_document_state() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("external-resume-state.pdf");
    let replacement = directory.path().join("external-resume-replacement.pdf");
    write_blank_pdf(&path);
    let mut app = PrototypeApp::from_startup(
        vec![path.clone()],
        SessionStore::new(directory.path().join("session.json")),
    );
    finish_async_document_open(&mut app);
    let (expected, expected_revision, expected_page_count) = {
        let info = app.documents[0].info.as_ref().unwrap();
        (info.version, info.revision, info.page_bounds.len())
    };
    let _expected_handle = std::fs::File::open(&path).unwrap();
    replace_with_blank_pdf(&path, &replacement);
    let current = read_document_version(&path).unwrap();
    assert!(!same_file_identity(current, expected));

    let tab = &mut app.documents[0];
    tab.outline = Some(vec![OutlineItem {
        title: "old outline sentinel".to_owned(),
        page_index: Some(0),
        children: Vec::new(),
    }]);
    tab.outline_requested = true;
    tab.selection = Some(SelectionSnapshot {
        page_index: 0,
        text: "old selection".to_owned(),
        display_quads: Vec::new(),
        quads: Vec::new(),
        generation: tab.selection_generation,
        #[cfg(debug_assertions)]
        extraction_time: Duration::ZERO,
    });
    tab.annotation_pages.insert(
        AnnotationPageRequest {
            page_index: 0,
            expected_revision,
        },
        AnnotationPageSnapshot {
            page_index: 0,
            revision: expected_revision,
            annotations: Vec::new(),
        },
    );
    tab.search.query = "old query".to_owned();
    tab.search.record_matches(
        0,
        vec![crate::domain::document::SearchMatch { quads: Vec::new() }],
        expected_page_count,
    );
    tab.view.current_page = 4;
    tab.view.scroll_to_page = Some(4);
    tab.highlight_index.started = true;
    tab.highlight_index.revision = Some(expected_revision);
    tab.highlight_index.total_pages = expected_page_count;
    tab.highlight_index.pages.insert(
        0,
        vec![AnnotationSummary {
            id: AnnotationId {
                page_index: 0,
                xref: 99,
            },
            kind: AnnotationKind::Highlight,
            contents: "old highlight".to_owned(),
            color: None,
            can_edit_contents: true,
            can_edit_color: true,
            can_delete: true,
        }],
    );
    let old_search_generation = tab.search.generation;
    let old_view_generation = tab.view.generation;
    let old_thumbnail_generation = tab.thumbnail_generation;
    let old_highlight_generation = tab.highlight_index.generation;
    tab.suspend();
    tab.external_candidate = Some((current, 2));
    tab.resume_expected_version = Some(current);

    app.apply_external_poll_action(0, path.clone(), ExternalPollAction::Resume((current, 2)));
    assert_eq!(app.documents[0].state, DocumentState::Opening);
    finish_async_document_open(&mut app);

    let tab = &app.documents[0];
    assert_eq!(tab.state, DocumentState::ReadyClean);
    assert_eq!(tab.info.as_ref().unwrap().version, current);
    assert_eq!(tab.view.current_page, 0);
    assert_eq!(tab.view.scroll_to_page, Some(0));
    assert!(tab.outline.as_ref().is_none_or(|outline| {
        outline
            .iter()
            .all(|item| item.title != "old outline sentinel")
    }));
    assert!(tab.selection.is_none());
    assert!(tab.annotation_pages.is_empty());
    assert!(tab.search.pages().is_empty());
    assert_ne!(tab.search.generation, old_search_generation);
    assert_ne!(tab.view.generation, old_view_generation);
    assert_ne!(tab.thumbnail_generation, old_thumbnail_generation);
    assert_ne!(tab.highlight_index.generation, old_highlight_generation);
    assert!(
        tab.highlight_index
            .pages
            .values()
            .flatten()
            .all(|annotation| annotation.contents != "old highlight")
    );
    assert!(!tab.external_resume_in_flight);
    assert!(tab.external_candidate.is_none());
}

#[test]
fn saved_as_completion_keeps_edit_copy_and_external_source_reachable() {
    let directory = tempfile::tempdir().unwrap();
    let directory_path = std::fs::canonicalize(directory.path()).unwrap();
    let source = directory_path.join("saved-as-source.pdf");
    let copy = directory_path.join("saved-as-copy.pdf");
    write_blank_pdf(&source);
    let mut app = PrototypeApp::from_startup(
        vec![source.clone()],
        SessionStore::new(directory_path.join("session.json")),
    );
    finish_async_document_open(&mut app);
    let external_version = create_dirty_external_conflict(&mut app, &source);
    app.begin_conflicted_document_save_as(0, Some(copy.clone()));
    assert!(matches!(
        app.documents[0].save_as,
        SaveAsState::Saving(SaveAsRequest { .. })
    ));

    let context = egui::Context::default();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while (app.documents.len() < 2
        || app.documents[0].reload_in_flight
        || app
            .documents
            .iter()
            .any(|document| document.state == DocumentState::Opening))
        && std::time::Instant::now() < deadline
    {
        app.receive_document_events(&context);
        if app.documents.len() < 2
            || app.documents[0].reload_in_flight
            || app
                .documents
                .iter()
                .any(|document| document.state == DocumentState::Opening)
        {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    assert_eq!(app.documents.len(), 2);
    assert_eq!(app.tabs.tabs()[0].path(), source.as_path());
    assert_eq!(app.tabs.tabs()[1].path(), copy.as_path());
    assert_eq!(app.documents[0].state, DocumentState::ReadyClean);
    assert_eq!(
        app.documents[0].info.as_ref().unwrap().version,
        external_version
    );
    assert_eq!(app.documents[0].info.as_ref().unwrap().highlight_count, 0);
    assert_eq!(app.documents[1].state, DocumentState::ReadyClean);
    assert_eq!(app.documents[1].info.as_ref().unwrap().highlight_count, 1);
    assert!(app.documents[0].external_conflict.is_none());
    assert!(matches!(app.documents[0].save_as, SaveAsState::Idle));
}

#[test]
fn cancelled_conflicted_save_as_leaves_state_untouched_without_a_command() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("cancel-save-as.pdf");
    write_blank_pdf(&source);
    let mut app = PrototypeApp::from_startup(
        vec![source.clone()],
        SessionStore::new(directory.path().join("session.json")),
    );
    finish_async_document_open(&mut app);
    let external_version = create_dirty_external_conflict(&mut app, &source);
    let document_id = app.documents[0].document_id;
    let annotation = AnnotationSummary {
        id: AnnotationId {
            page_index: 0,
            xref: 1,
        },
        kind: AnnotationKind::Highlight,
        contents: "original editor text".to_owned(),
        color: None,
        can_edit_contents: true,
        can_edit_color: true,
        can_delete: true,
    };
    let mut editor = AnnotationEditorState::from_summary(
        document_id,
        app.documents[0].info.as_ref().unwrap().revision,
        &annotation,
    );
    editor.buffer.contents = "editor draft".to_owned();
    app.annotation_editor = Some(editor);
    let conflict = app.documents[0].external_conflict;
    let edit_count = app.documents[0].edit_history.len();
    let source_info_version = app.documents[0].info.as_ref().unwrap().version;

    app.begin_conflicted_document_save_as(0, None);

    assert!(matches!(app.documents[0].save_as, SaveAsState::Idle));
    assert!(!app.documents[0].save_in_flight);
    assert_eq!(app.documents.len(), 1);
    assert_eq!(app.documents[0].state, DocumentState::ReadyDirty);
    assert_eq!(app.documents[0].edit_history.len(), edit_count);
    assert_eq!(
        app.documents[0].info.as_ref().unwrap().version,
        source_info_version
    );
    assert_eq!(app.documents[0].external_conflict, conflict);
    assert_eq!(
        conflict,
        Some(ExternalConflict {
            version: external_version
        })
    );
    assert_eq!(
        app.annotation_editor
            .as_ref()
            .map(|editor| editor.buffer.contents.as_str()),
        Some("editor draft")
    );
    assert!(app.documents[0].error.is_none());
}

#[test]
fn reload_in_flight_close_does_not_mix_delayed_event_into_remaining_tab() {
    let directory = tempfile::tempdir().unwrap();
    let directory_path = std::fs::canonicalize(directory.path()).unwrap();
    let first = directory_path.join("reload-close-first.pdf");
    let second = directory_path.join("reload-close-second.pdf");
    write_blank_pdf(&first);
    write_blank_pdf(&second);
    let mut app = PrototypeApp::from_startup(
        vec![first.clone(), second.clone()],
        SessionStore::new(directory_path.join("session.json")),
    );
    finish_async_document_opens(&mut app);
    let remaining_id = app.documents[1].document_id;
    let remaining_version = app.documents[1].info.as_ref().unwrap().version;
    overwrite_with_blank_pdf(
        &first,
        &directory_path.join("reload-close-replacement.pdf"),
        2,
    );

    for _ in 0..2 {
        app.last_external_check = Instant::now() - Duration::from_secs(1);
        app.check_external_changes();
    }
    assert!(app.documents[0].reload_in_flight);
    app.close_tab(0);
    assert_eq!(app.documents.len(), 1);
    assert_eq!(app.documents[0].document_id, remaining_id);
    assert_eq!(app.tabs.tabs()[0].path(), second.as_path());

    let context = egui::Context::default();
    for _ in 0..3 {
        app.receive_document_events(&context);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(app.documents.len(), 1);
    assert_eq!(app.documents[0].document_id, remaining_id);
    assert_eq!(
        app.documents[0].info.as_ref().unwrap().version,
        remaining_version
    );
    assert!(!app.documents[0].reload_in_flight);
}

#[test]
fn reload_send_disables_annotation_editor_in_the_production_overlay_path() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("reload-editor-production.pdf");
    write_blank_pdf(&path);
    let mut app = PrototypeApp::from_startup(
        vec![path.clone()],
        SessionStore::new(directory.path().join("session.json")),
    );
    finish_async_document_open(&mut app);
    let document_id = app.documents[0].document_id;
    let revision = app.documents[0].info.as_ref().unwrap().revision;
    let annotation = AnnotationSummary {
        id: AnnotationId {
            page_index: 0,
            xref: 1,
        },
        kind: AnnotationKind::Highlight,
        contents: "before".to_owned(),
        color: None,
        can_edit_contents: true,
        can_edit_color: true,
        can_delete: true,
    };
    app.annotation_editor = Some(AnnotationEditorState::from_summary(
        document_id,
        revision,
        &annotation,
    ));
    overwrite_with_blank_pdf(
        &path,
        &directory.path().join("reload-editor-replacement.pdf"),
        2,
    );

    for _ in 0..2 {
        app.last_external_check = Instant::now() - Duration::from_secs(1);
        app.check_external_changes();
    }
    assert!(app.documents[0].reload_in_flight);

    let context = egui::Context::default();
    let bounds = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0));
    context.memory_mut(|memory| {
        memory.request_focus(annotation_comment_id(document_id, annotation.id));
    });
    let _ = context.run_ui(
        egui::RawInput {
            events: vec![egui::Event::Text("changed".to_owned())],
            ..Default::default()
        },
        |ui| app.annotation_editor_overlay(ui.ctx(), bounds),
    );

    assert_eq!(
        app.annotation_editor
            .as_ref()
            .map(|editor| editor.buffer.contents.as_str()),
        Some("before")
    );
    assert!(app.documents[0].reload_in_flight);
}

#[test]
fn custom_color_draft_blocks_reload_and_enters_external_conflict() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("custom-color-conflict.pdf");
    write_blank_pdf(&path);
    let mut app = PrototypeApp::from_startup(
        vec![path.clone()],
        SessionStore::new(directory.path().join("session.json")),
    );
    finish_async_document_open(&mut app);
    let expected = app.documents[0].info.as_ref().unwrap().version;
    std::fs::write(&path, b"%PDF-1.7\n% external overwrite\n").unwrap();
    let current = read_document_version(&path).unwrap();
    assert!(same_file_identity(current, expected));
    assert_ne!(current, expected);

    let annotation = AnnotationSummary {
        id: AnnotationId {
            page_index: 0,
            xref: 1,
        },
        kind: AnnotationKind::Highlight,
        contents: String::new(),
        color: None,
        can_edit_contents: true,
        can_edit_color: true,
        can_delete: true,
    };
    let document_id = app.documents[0].document_id;
    let mut editor = AnnotationEditorState::from_summary(document_id, 0, &annotation);
    editor.custom_color_draft = Some([10, 20, 30]);
    assert!(editor.is_dirty());
    app.annotation_editor = Some(editor);

    app.last_external_check = Instant::now() - Duration::from_secs(1);
    app.check_external_changes();
    app.last_external_check = Instant::now() - Duration::from_secs(1);
    app.check_external_changes();

    assert!(!app.documents[0].reload_in_flight);
    assert_eq!(
        app.documents[0].external_conflict,
        Some(ExternalConflict { version: current })
    );
    assert_eq!(app.documents[0].external_candidate, Some((current, 2)));
    assert_eq!(
        app.annotation_editor
            .as_ref()
            .and_then(|editor| editor.custom_color_draft),
        Some([10, 20, 30])
    );
}

#[test]
fn custom_color_draft_save_as_stays_idle_and_cancel_allows_tab_close() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("custom-color-save-as-source.pdf");
    let copy = directory.path().join("custom-color-save-as-copy.pdf");
    write_blank_pdf(&source);
    let mut app = PrototypeApp::from_startup(
        vec![source],
        SessionStore::new(directory.path().join("session.json")),
    );
    finish_async_document_open(&mut app);
    let document_id = app.documents[0].document_id;
    let annotation = AnnotationSummary {
        id: AnnotationId {
            page_index: 0,
            xref: 1,
        },
        kind: AnnotationKind::Highlight,
        contents: String::new(),
        color: None,
        can_edit_contents: true,
        can_edit_color: true,
        can_delete: true,
    };
    let mut editor = AnnotationEditorState::from_summary(
        document_id,
        app.documents[0].info.as_ref().unwrap().revision,
        &annotation,
    );
    editor.custom_color_draft = Some([10, 20, 30]);
    app.annotation_editor = Some(editor);

    app.begin_conflicted_document_save_as(0, Some(copy.clone()));

    assert!(matches!(app.documents[0].save_as, SaveAsState::Idle));
    assert_eq!(app.documents[0].pending_edits, 0);
    assert!(!copy.exists());
    assert_eq!(
        app.annotation_editor
            .as_ref()
            .and_then(|editor| editor.custom_color_draft),
        Some([10, 20, 30])
    );
    assert_eq!(
        app.annotation_editor
            .as_ref()
            .and_then(|editor| editor.notice.as_deref()),
        Some(
            "カスタム色を「適用」または「戻る」で確定してから、もう一度別名保存を選択してください。"
        )
    );

    app.close_tab(0);
    assert_eq!(app.documents.len(), 1);
    app.annotation_editor.as_mut().unwrap().custom_color_draft = None;
    app.close_tab(0);
    assert!(app.documents.is_empty());
}

#[test]
fn buffer_and_custom_color_draft_never_auto_commits_or_continues_save_as() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("buffer-color-save-as-source.pdf");
    let copy = directory.path().join("buffer-color-save-as-copy.pdf");
    write_blank_pdf(&source);
    let mut app = PrototypeApp::from_startup(
        vec![source],
        SessionStore::new(directory.path().join("session.json")),
    );
    finish_async_document_open(&mut app);
    let document_id = app.documents[0].document_id;
    let annotation = AnnotationSummary {
        id: AnnotationId {
            page_index: 0,
            xref: 1,
        },
        kind: AnnotationKind::Highlight,
        contents: "before".to_owned(),
        color: None,
        can_edit_contents: true,
        can_edit_color: true,
        can_delete: true,
    };
    let mut editor = AnnotationEditorState::from_summary(
        document_id,
        app.documents[0].info.as_ref().unwrap().revision,
        &annotation,
    );
    editor.buffer.contents = "buffer draft".to_owned();
    editor.custom_color_draft = Some([10, 20, 30]);
    app.annotation_editor = Some(editor);

    app.request_annotation_update(0);
    assert_eq!(app.documents[0].pending_edits, 0);
    app.begin_conflicted_document_save_as(0, Some(copy.clone()));
    assert!(matches!(app.documents[0].save_as, SaveAsState::Idle));
    assert_eq!(app.documents[0].pending_edits, 0);
    assert!(!copy.exists());
    assert_eq!(
        app.annotation_editor
            .as_ref()
            .map(|editor| editor.buffer.contents.as_str()),
        Some("buffer draft")
    );
    assert_eq!(
        app.annotation_editor
            .as_ref()
            .and_then(|editor| editor.custom_color_draft),
        Some([10, 20, 30])
    );

    app.annotation_editor.as_mut().unwrap().custom_color_draft = None;
    app.begin_conflicted_document_save_as(0, Some(copy));
    assert!(matches!(
        app.documents[0].save_as,
        SaveAsState::WaitingEditorCommit(_)
    ));
    assert_eq!(app.documents[0].pending_edits, 1);
}

fn finish_async_session_restore(app: &mut PrototypeApp) {
    let context = egui::Context::default();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while app.session_restore_progress.is_some() && std::time::Instant::now() < deadline {
        app.receive_document_events(&context);
        if app.session_restore_progress.is_some() {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    assert!(
        app.session_restore_progress.is_none(),
        "document workers did not finish session restoration before the test deadline"
    );
}

#[test]
fn external_open_request_uses_the_existing_tab_path_for_multiple_pdfs() {
    let directory = tempfile::tempdir().unwrap();
    let first = directory.path().join("first paper.pdf");
    let second = directory.path().join("日本語.pdf");
    write_blank_pdf(&first);
    write_blank_pdf(&second);
    let mut app = PrototypeApp::from_startup(
        Vec::new(),
        SessionStore::new(directory.path().join("session.json")),
    );
    let (sender, receiver) = crossbeam_channel::unbounded();
    app.external_open_events = receiver;

    sender
        .send(Ok(vec![first.clone(), second.clone(), first.clone()]))
        .unwrap();
    let request_received = app.receive_external_open_events(&egui::Context::default());

    assert!(request_received);
    assert_eq!(app.documents.len(), 2);
    assert_eq!(
        app.tabs.tabs()[app.tabs.selected_index().unwrap()].path(),
        std::fs::canonicalize(first).unwrap()
    );
}

#[test]
fn external_open_receive_error_is_reported_without_changing_tabs() {
    let directory = tempfile::tempdir().unwrap();
    let mut app = PrototypeApp::from_startup(
        Vec::new(),
        SessionStore::new(directory.path().join("session.json")),
    );
    let (sender, receiver) = crossbeam_channel::unbounded();
    app.external_open_events = receiver;

    sender.send(Err("IPC error".to_owned())).unwrap();
    let request_received = app.receive_external_open_events(&egui::Context::default());

    assert!(!request_received);
    assert!(app.documents.is_empty());
    assert_eq!(app.error.as_deref(), Some("IPC error"));
}

#[test]
fn external_open_request_cancels_window_close_confirmation() {
    let directory = tempfile::tempdir().unwrap();
    let first = directory.path().join("unsaved.pdf");
    let second = directory.path().join("追加.pdf");
    write_blank_pdf(&first);
    write_blank_pdf(&second);
    let mut app = PrototypeApp::from_startup(
        vec![first.clone()],
        SessionStore::new(directory.path().join("session.json")),
    );
    let (sender, receiver) = crossbeam_channel::unbounded();
    app.external_open_events = receiver;
    app.window_close_pending = true;
    app.close_confirmation = Some(CloseConfirmation {
        scope: CloseScope::Window,
        path: first,
        save_in_flight: true,
    });

    sender.send(Ok(vec![second])).unwrap();
    let request_received = app.receive_external_open_events(&egui::Context::default());

    assert!(request_received);
    assert!(!app.window_close_pending);
    assert!(app.close_confirmation.is_none());
    assert_eq!(app.documents.len(), 2);
}

#[test]
fn external_open_request_cancels_a_sent_window_close_in_the_same_frame() {
    let directory = tempfile::tempdir().unwrap();
    let mut app = PrototypeApp::from_startup(
        Vec::new(),
        SessionStore::new(directory.path().join("session.json")),
    );
    let (sender, receiver) = crossbeam_channel::unbounded();
    app.external_open_events = receiver;
    app.allow_window_close = true;
    sender.send(Ok(Vec::new())).unwrap();
    let context = egui::Context::default();
    let mut input = egui::RawInput::default();
    input
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .events
        .push(egui::ViewportEvent::Close);

    let output = context.run_ui(input, |ui| {
        let request_received = app.receive_external_open_events(ui.ctx());
        app.handle_window_close(ui.ctx(), request_received);
    });

    assert!(!app.allow_window_close);
    let commands = &output.viewport_output[&egui::ViewportId::ROOT].commands;
    assert!(
        commands
            .iter()
            .any(|command| matches!(command, ViewportCommand::CancelClose))
    );
}

#[test]
fn external_open_request_preserves_a_single_tab_close_confirmation() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("unsaved.pdf");
    write_blank_pdf(&path);
    let mut app = PrototypeApp::from_startup(
        vec![path.clone()],
        SessionStore::new(directory.path().join("session.json")),
    );
    let (sender, receiver) = crossbeam_channel::unbounded();
    app.external_open_events = receiver;
    app.window_close_pending = true;
    app.close_confirmation = Some(CloseConfirmation {
        scope: CloseScope::Tab,
        path: path.clone(),
        save_in_flight: false,
    });

    sender.send(Ok(Vec::new())).unwrap();
    app.receive_external_open_events(&egui::Context::default());

    assert!(!app.window_close_pending);
    assert!(matches!(
        app.close_confirmation.as_ref(),
        Some(confirmation)
            if confirmation.scope == CloseScope::Tab && confirmation.path == path
    ));
}

#[test]
fn focused_search_editor_keeps_h_for_text_input() {
    let focused_context = egui::Context::default();
    let query_id = search_query_id(7);
    focused_context.memory_mut(|memory| memory.request_focus(query_id));
    let mut consumed_by_shortcut = true;
    let mut remained_for_editor = false;
    let _output = focused_context.run_ui(h_key_input(), |ui| {
        consumed_by_shortcut = consume_highlight_shortcut(ui.ctx(), Some(query_id));
        remained_for_editor = ui.input(|input| input.key_pressed(Key::H));
    });
    assert!(!consumed_by_shortcut);
    assert!(remained_for_editor);

    let unfocused_context = egui::Context::default();
    let mut ordinary_shortcut = false;
    let _output = unfocused_context.run_ui(h_key_input(), |ui| {
        ordinary_shortcut = consume_highlight_shortcut(ui.ctx(), None);
    });
    assert!(ordinary_shortcut);
}

#[test]
fn platform_copy_event_reaches_the_existing_pdf_copy_path_once() {
    let directory = tempfile::tempdir().unwrap();
    let pdf_path = directory.path().join("document.pdf");
    write_blank_pdf(&pdf_path);
    let session_path = directory.path().join("session.json");
    let mut app = PrototypeApp::from_startup(vec![pdf_path], SessionStore::new(session_path));
    app.documents[0].selection = Some(SelectionSnapshot {
        page_index: 0,
        generation: 1,
        text: "日本語\nPDF text".to_owned(),
        display_quads: Vec::new(),
        quads: Vec::new(),
        extraction_time: Duration::ZERO,
    });
    let context = egui::Context::default();

    let copy = |app: &mut PrototypeApp| {
        context.run_ui(copy_event_input(), |ui| {
            app.handle_shortcuts(ui.ctx());
            assert!(ui.input(|input| !input.events.contains(&Event::Copy)));
        })
    };
    let output = copy(&mut app);

    let copied_texts = output
        .platform_output
        .commands
        .iter()
        .filter_map(|command| match command {
            egui::OutputCommand::CopyText(text) => Some(text.as_str()),
            egui::OutputCommand::CopyImage(_) | egui::OutputCommand::OpenUrl(_) => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(copied_texts, vec!["日本語\nPDF text"]);

    let repeated = copy(&mut app);
    assert!(
        repeated
            .platform_output
            .commands
            .iter()
            .all(|command| !matches!(command, egui::OutputCommand::CopyText(_)))
    );
}

#[test]
fn selected_text_inputs_keep_the_copy_event_ahead_of_pdf_selection() {
    let input_ids = [
        search_query_id(7),
        page_number_id(7),
        annotation_comment_id(
            7,
            AnnotationId {
                page_index: 0,
                xref: 11,
            },
        ),
    ];

    for input_id in input_ids {
        let context = egui::Context::default();
        let mut text = "search text".to_owned();
        let _initial = context.run_ui(egui::RawInput::default(), |ui| {
            ui.add(egui::TextEdit::singleline(&mut text).id(input_id));
        });
        let mut state = egui::TextEdit::load_state(&context, input_id).unwrap();
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(0),
                egui::text::CCursor::new(6),
            )));
        egui::TextEdit::store_state(&context, input_id, state);
        context.memory_mut(|memory| memory.request_focus(input_id));

        let mut copied_pdf = true;
        let mut copy_event_remained = false;
        let mut shortcut_active = false;
        let output = context.run_ui(copy_event_input(), |ui| {
            let text_input_owns_copy = text_edit_has_selection(ui.ctx(), input_id);
            copied_pdf =
                consume_pdf_copy_event(ui.ctx(), &mut shortcut_active, text_input_owns_copy, true);
            copy_event_remained = ui.input(|input| {
                input
                    .events
                    .iter()
                    .any(|event| matches!(event, Event::Copy))
            });
            ui.add(egui::TextEdit::singleline(&mut text).id(input_id));
        });

        assert!(!copied_pdf);
        assert!(copy_event_remained);
        assert!(output.platform_output.commands.iter().any(|command| {
            matches!(command, egui::OutputCommand::CopyText(text) if text == "search")
        }));
    }
}

#[test]
fn copy_event_without_any_selection_is_consumed_without_action() {
    let context = egui::Context::default();
    let mut shortcut_active = false;
    let mut copied_pdf = true;
    let mut copy_event_remained = true;

    let _output = context.run_ui(copy_event_input(), |ui| {
        copied_pdf = consume_pdf_copy_event(ui.ctx(), &mut shortcut_active, false, false);
        copy_event_remained = ui.input(|input| {
            input
                .events
                .iter()
                .any(|event| matches!(event, Event::Copy))
        });
    });

    assert!(!copied_pdf);
    assert!(!copy_event_remained);
}

#[test]
fn copy_key_release_rearms_pdf_copy_after_repeat_is_ignored() {
    let context = egui::Context::default();
    let mut shortcut_active = false;
    let mut copied = false;
    let _first = context.run_ui(copy_event_input(), |ui| {
        copied = consume_pdf_copy_event(ui.ctx(), &mut shortcut_active, false, true);
    });
    assert!(copied);

    let _repeat = context.run_ui(copy_event_input(), |ui| {
        copied = consume_pdf_copy_event(ui.ctx(), &mut shortcut_active, false, true);
    });
    assert!(!copied);

    let release_input = egui::RawInput {
        events: vec![copy_key_release_event(Key::C)],
        ..Default::default()
    };
    let _release = context.run_ui(release_input, |ui| {
        copied = consume_pdf_copy_event(ui.ctx(), &mut shortcut_active, false, true);
    });
    assert!(!copied);
    assert!(!shortcut_active);

    let _second_press = context.run_ui(copy_event_input(), |ui| {
        copied = consume_pdf_copy_event(ui.ctx(), &mut shortcut_active, false, true);
    });
    assert!(copied);
}

#[test]
fn copy_release_in_the_same_frame_rearms_the_next_pdf_copy() {
    let context = egui::Context::default();
    let mut shortcut_active = false;
    let mut copied = false;
    let copy_then_release = egui::RawInput {
        events: vec![Event::Copy, copy_key_release_event(Key::C)],
        ..Default::default()
    };

    let _first = context.run_ui(copy_then_release, |ui| {
        copied = consume_pdf_copy_event(ui.ctx(), &mut shortcut_active, false, true);
    });
    assert!(copied);
    assert!(!shortcut_active);

    let _second = context.run_ui(copy_event_input(), |ui| {
        copied = consume_pdf_copy_event(ui.ctx(), &mut shortcut_active, false, true);
    });
    assert!(copied);
}

#[test]
fn alternative_copy_key_releases_rearm_the_pdf_copy_latch() {
    for release_key in [Key::Insert, Key::Copy] {
        let context = egui::Context::default();
        let mut shortcut_active = false;
        let mut copied = false;
        let _first = context.run_ui(copy_event_input(), |ui| {
            copied = consume_pdf_copy_event(ui.ctx(), &mut shortcut_active, false, true);
        });
        assert!(copied);

        let release_input = egui::RawInput {
            events: vec![copy_key_release_event(release_key)],
            ..Default::default()
        };
        let _release = context.run_ui(release_input, |ui| {
            copied = consume_pdf_copy_event(ui.ctx(), &mut shortcut_active, false, true);
        });
        assert!(!copied);
        assert!(!shortcut_active);

        let _second = context.run_ui(copy_event_input(), |ui| {
            copied = consume_pdf_copy_event(ui.ctx(), &mut shortcut_active, false, true);
        });
        assert!(copied);
    }
}

#[test]
fn consumed_escape_still_stops_active_autoscroll() {
    let directory = tempfile::tempdir().unwrap();
    let pdf_path = directory.path().join("document.pdf");
    write_blank_pdf(&pdf_path);
    let session_path = directory.path().join("session.json");
    let mut app = PrototypeApp::from_startup(vec![pdf_path], SessionStore::new(session_path));
    app.documents[0].view.autoscroll = Some(AutoscrollState {
        anchor: Pos2::ZERO,
        requested_offset: Some(Vec2::ZERO),
    });
    let context = egui::Context::default();
    let input = egui::RawInput {
        events: vec![egui::Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }],
        ..Default::default()
    };

    let _output = context.run_ui(input, |ui| app.handle_shortcuts(ui.ctx()));

    assert!(app.documents[0].view.autoscroll.is_none());
}

#[test]
fn tab_activation_cancels_navigation_owned_by_previous_document() {
    let directory = tempfile::tempdir().unwrap();
    let first_pdf = directory.path().join("first.pdf");
    let second_pdf = directory.path().join("second.pdf");
    write_blank_pdf(&first_pdf);
    write_blank_pdf(&second_pdf);
    let session_path = directory.path().join("session.json");
    let mut app =
        PrototypeApp::from_startup(vec![first_pdf, second_pdf], SessionStore::new(session_path));
    app.select_tab(0);
    let side = SplitSide::First;
    app.documents[0].view.autoscroll = Some(AutoscrollState {
        anchor: Pos2::ZERO,
        requested_offset: Some(Vec2::ZERO),
    });
    let context = egui::Context::default();
    for events in [
        vec![
            egui::Event::PointerMoved(Pos2::new(50.0, 50.0)),
            egui::Event::PointerButton {
                pos: Pos2::new(50.0, 50.0),
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ],
        vec![egui::Event::PointerMoved(Pos2::new(70.0, 70.0))],
    ] {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::splat(200.0))),
            events,
            ..Default::default()
        };
        let _output = context.run_ui(input, |ui| {
            app.viewports.get_mut(&side).unwrap().interact_background(
                ui,
                ui.max_rect(),
                &[],
                &[],
                false,
            );
        });
    }
    assert!(app.viewports[&side].blank_pan_in_progress());

    app.select_tab(1);

    assert!(app.documents[0].view.autoscroll.is_none());
    assert!(!app.viewports[&side].primary_interaction_in_progress());
    assert!(!app.viewports[&side].blank_pan_in_progress());
}

#[test]
fn split_keeps_both_selected_documents_visible_while_focus_changes() {
    let directory = tempfile::tempdir().unwrap();
    let paths = (0..3)
        .map(|index| {
            let path = directory.path().join(format!("{index}.pdf"));
            write_blank_pdf(&path);
            path
        })
        .collect::<Vec<_>>();
    let session_path = directory.path().join("session.json");
    let mut app = PrototypeApp::from_startup(paths, SessionStore::new(session_path));
    let first_id = app.tabs.tabs()[0].id();
    let third_id = app.tabs.tabs()[2].id();

    assert!(app.tabs.create_split(
        first_id,
        third_id,
        crate::domain::tabs::SplitPlacement::Right
    ));
    app.sync_pane_viewports();

    assert_eq!(app.visible_indices(), vec![2, 0]);
    assert!(app.is_visible_index(0));
    assert!(!app.is_visible_index(1));
    assert!(app.is_visible_index(2));
    assert_eq!(app.active_index(), Some(0));
    assert_eq!(app.viewports.len(), 2);

    app.focus_side(SplitSide::First);

    assert_eq!(app.active_index(), Some(2));
    assert_eq!(app.visible_indices(), vec![2, 0]);
    assert_eq!(app.focused_side(), SplitSide::First);
}

#[test]
fn ctrl_tab_treats_a_split_set_as_one_display_entry() {
    let directory = tempfile::tempdir().unwrap();
    let paths = (0..3)
        .map(|index| {
            let path = directory.path().join(format!("ctrl-tab-{index}.pdf"));
            write_blank_pdf(&path);
            path
        })
        .collect::<Vec<_>>();
    let mut app = PrototypeApp::from_startup(
        paths,
        SessionStore::new(directory.path().join("session.json")),
    );
    let ids = app
        .tabs
        .tabs()
        .iter()
        .map(|tab| tab.id())
        .collect::<Vec<_>>();
    assert!(app.tabs.reorder_single(ids[2], 0));
    assert_eq!(app.active_index(), Some(2));

    app.select_next_tab();

    assert_eq!(app.active_index(), Some(0));
}

fn primary_pointer_events(position: Pos2, pressed: bool) -> Vec<Event> {
    vec![
        Event::PointerMoved(position),
        Event::PointerButton {
            pos: position,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        },
    ]
}

#[test]
fn split_tabs_share_one_top_row_above_both_pdf_panes() {
    let directory = tempfile::tempdir().unwrap();
    let paths = (0..3)
        .map(|index| {
            let path = directory.path().join(format!("top-tabs-{index}.pdf"));
            write_blank_pdf(&path);
            path
        })
        .collect::<Vec<_>>();
    let mut app = PrototypeApp::from_startup(
        paths,
        SessionStore::new(directory.path().join("session.json")),
    );
    let first_id = app.tabs.tabs()[0].id();
    let second_id = app.tabs.tabs()[1].id();
    let single_id = app.tabs.tabs()[2].id();
    assert!(app.tabs.create_split(
        first_id,
        second_id,
        crate::domain::tabs::SplitPlacement::Right
    ));
    let group = app.tabs.active_split().unwrap().clone();
    let [left, right] = group.tabs();

    let context = egui::Context::default();
    let frame = |app: &mut PrototypeApp, events| {
        let mut layout = None;
        let _ = context.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0))),
                events,
                ..Default::default()
            },
            |ui| {
                let tabs = app.tab_bar(ui).unwrap();
                app.toolbar(ui);
                let pane = app.central_panel(ui, Some(&tabs));
                layout = Some((tabs, pane));
            },
        );
        layout.unwrap()
    };
    let (tab_bar, _) = frame(&mut app, Vec::new());

    assert_eq!(tab_bar.entry_rects.len(), 2);
    let [(group_id, group_rect)] = tab_bar.group_rects.as_slice() else {
        panic!("the shared tab bar should have one split entry");
    };
    assert_eq!(*group_id, group.id());
    assert!(tab_bar.entry_rects.contains(group_rect));
    assert_eq!(tab_bar.tab_ids, [left, right, single_id]);

    for (side, other_side, tab_id) in [
        (SplitSide::First, SplitSide::Second, left),
        (SplitSide::Second, SplitSide::First, right),
    ] {
        let index = tab_bar.tab_ids.iter().position(|id| *id == tab_id).unwrap();
        let tab_rect = tab_bar.tab_rects[index];
        assert!(group_rect.contains_rect(tab_rect));

        app.focus_side(other_side);
        let _ = frame(&mut app, primary_pointer_events(tab_rect.center(), true));
        let (_, pane) = frame(&mut app, primary_pointer_events(tab_rect.center(), false));

        assert_eq!(app.tabs.active_tab_id(), Some(tab_id));
        assert_eq!(app.tabs.active_split().unwrap().focused(), side);
        assert!(pane.is_positive());
        assert!(pane.top() >= tab_bar.bar_rect.bottom());

        app.focus_side(other_side);
        let _ = frame(&mut app, primary_pointer_events(pane.center(), true));
        let _ = frame(&mut app, primary_pointer_events(pane.center(), false));

        assert_eq!(app.tabs.active_tab_id(), Some(tab_id));
        assert_eq!(app.tabs.visible_tab_ids(), [left, right]);
    }
}

#[test]
fn pointer_zoom_focuses_and_updates_the_pane_under_the_pointer() {
    let directory = tempfile::tempdir().unwrap();
    let paths = (0..2)
        .map(|index| {
            let path = directory.path().join(format!("pointer-zoom-{index}.pdf"));
            write_blank_pdf(&path);
            path
        })
        .collect::<Vec<_>>();
    let mut app = PrototypeApp::from_startup(
        paths,
        SessionStore::new(directory.path().join("session.json")),
    );
    let first_id = app.tabs.tabs()[0].id();
    let second_id = app.tabs.tabs()[1].id();
    assert!(app.tabs.create_split(
        first_id,
        second_id,
        crate::domain::tabs::SplitPlacement::Right
    ));
    app.focus_side(SplitSide::First);
    assert_eq!(app.active_index(), Some(1));

    let context = egui::Context::default();
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0))),
        events: vec![
            Event::PointerMoved(Pos2::new(650.0, 300.0)),
            Event::Zoom(1.2),
        ],
        ..Default::default()
    };
    let _output = context.run_ui(input, |ui| {
        let tab_bar = app.tab_bar(ui);
        app.central_panel(ui, tab_bar.as_ref());
    });

    assert_eq!(app.focused_side(), SplitSide::Second);
    assert_eq!(app.active_index(), Some(0));
    assert_eq!(app.documents[0].view.zoom, 1.2);
    assert_eq!(app.documents[1].view.zoom, 1.0);

    app.focus_side(SplitSide::First);
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0))),
        events: vec![
            Event::PointerMoved(Pos2::new(650.0, 300.0)),
            wheel_event(
                MouseWheelUnit::Line,
                Vec2::new(0.0, -1.0),
                TouchPhase::Move,
                false,
            ),
        ],
        ..Default::default()
    };
    let _output = context.run_ui(input, |ui| {
        let tab_bar = app.tab_bar(ui);
        app.central_panel(ui, tab_bar.as_ref());
    });
    assert_eq!(app.focused_side(), SplitSide::Second);
}

fn h_key_input() -> egui::RawInput {
    egui::RawInput {
        events: vec![egui::Event::Key {
            key: Key::H,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }],
        ..Default::default()
    }
}

fn reopen_tab_shortcut_input() -> egui::RawInput {
    tab_t_shortcut_input(Modifiers::CTRL | Modifiers::SHIFT)
}

fn ctrl_t_shortcut_input() -> egui::RawInput {
    tab_t_shortcut_input(Modifiers::CTRL)
}

fn tab_t_shortcut_input(modifiers: Modifiers) -> egui::RawInput {
    egui::RawInput {
        events: vec![egui::Event::Key {
            key: Key::T,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }],
        ..Default::default()
    }
}

fn copy_event_input() -> egui::RawInput {
    egui::RawInput {
        events: vec![egui::Event::Copy],
        ..Default::default()
    }
}

fn copy_key_release_event(key: Key) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: None,
        pressed: false,
        repeat: false,
        modifiers: Modifiers::COMMAND,
    }
}

#[cfg(debug_assertions)]
#[test]
fn performance_metrics_group_only_consecutive_zoom_inputs() {
    let started_at = Instant::now();
    let mut performance = RenderPerformance::default();
    performance.begin_zoom(1.1, 7, started_at);
    performance.begin_zoom(1.2, 3, started_at + Duration::from_millis(100));
    performance.note_paint(
        0,
        1.2,
        true,
        true,
        true,
        started_at + Duration::from_millis(125),
    );

    let measurement = performance.zoom.as_ref().unwrap();
    assert_eq!(measurement.discarded_intermediate_requests, 3);
    assert_eq!(
        measurement.provisional_display,
        Some(Duration::from_millis(25))
    );
    assert_eq!(
        measurement.first_exact_tile,
        Some(Duration::from_millis(25))
    );
    assert_eq!(
        measurement.full_exact_viewport,
        Some(Duration::from_millis(25))
    );

    performance.begin_zoom(1.3, 4, started_at + Duration::from_millis(500));
    assert_eq!(
        performance
            .zoom
            .as_ref()
            .unwrap()
            .discarded_intermediate_requests,
        0
    );
}

#[cfg(debug_assertions)]
#[test]
fn page_metrics_record_cache_prefetch_and_visible_completion() {
    let started_at = Instant::now();
    let mut performance = RenderPerformance::default();
    performance.begin_page_transition(3, started_at);
    performance.note_page_cache_state(3, true, true);
    performance.note_paint(
        3,
        1.0,
        false,
        true,
        true,
        started_at + Duration::from_millis(12),
    );

    let measurement = performance.page_transition.as_ref().unwrap();
    assert_eq!(measurement.cache_hit, Some(true));
    assert_eq!(measurement.prefetch_used, Some(true));
    assert_eq!(
        measurement.first_exact_tile,
        Some(Duration::from_millis(12))
    );
    assert_eq!(
        measurement.full_exact_viewport,
        Some(Duration::from_millis(12))
    );
}

#[derive(Clone, Copy, Debug)]
struct FitPageScrollMetrics {
    available_size: Vec2,
    visible_viewport: Rect,
    content_size: Vec2,
    page_content_rect: Rect,
    page_screen_rect: Rect,
    clip_rect: Rect,
}

fn measure_single_page_scroll_area(
    bounds: crate::domain::document::PageRect,
    screen_size: Vec2,
    pixels_per_point: f32,
) -> FitPageScrollMetrics {
    let context = egui::Context::default();
    let mut latest = None;
    for _ in 0..3 {
        let mut input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, screen_size)),
            ..Default::default()
        };
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .native_pixels_per_point = Some(pixels_per_point);
        let _output = context.run_ui(input, |ui| {
            let available_size = ui.available_size();
            let zoom =
                PrototypeApp::fit_zoom_for_page(bounds, available_size, ZoomMode::FitPage).unwrap();
            let geometry = single_page_geometry(bounds, zoom, available_size);
            let output = egui::ScrollArea::both()
                .auto_shrink([false, false])
                .show_viewport(ui, |ui, visible_viewport| {
                    ui.set_min_size(geometry.content_size);
                    let page_screen_rect = Rect::from_min_size(
                        ui.max_rect().min + geometry.page_rect.min.to_vec2(),
                        geometry.page_rect.size(),
                    );
                    latest = Some(FitPageScrollMetrics {
                        available_size,
                        visible_viewport,
                        content_size: geometry.content_size,
                        page_content_rect: geometry.page_rect,
                        page_screen_rect,
                        clip_rect: ui.clip_rect(),
                    });
                });
            assert_eq!(output.content_size, geometry.content_size);
        });
    }
    latest.unwrap()
}

#[test]
fn landscape_fit_page_scroll_area_exposes_the_page_right_edge() {
    let bounds = crate::domain::document::PageRect {
        x0: 0.0,
        y0: 0.0,
        x1: 1_280.0,
        y1: 720.0,
    };

    for pixels_per_point in [1.0, 1.25, 1.5, 2.0] {
        for screen_size in [
            Vec2::new(800.0, 600.0),
            Vec2::new(1_000.0, 600.0),
            Vec2::new(1_200.0, 700.0),
        ] {
            let metrics = measure_single_page_scroll_area(bounds, screen_size, pixels_per_point);
            let grid = TileGrid::new(
                bounds,
                metrics.page_content_rect.width() / bounds.width() * pixels_per_point,
            )
            .unwrap();
            let specs = tile_specs_intersecting_viewport(
                grid,
                metrics.page_content_rect,
                metrics.visible_viewport,
            )
            .unwrap();
            let rightmost = specs.iter().max_by_key(|spec| spec.pixel_x).unwrap();

            assert_eq!(metrics.content_size, metrics.available_size);
            assert!(
                metrics
                    .visible_viewport
                    .contains(metrics.page_content_rect.right_top())
            );
            assert!(metrics.clip_rect.right() >= metrics.page_screen_rect.right());
            assert_eq!(
                rightmost.pixel_x + rightmost.pixel_width,
                grid.pixel_width()
            );
            assert_eq!(
                logical_tile_rect(metrics.page_content_rect, grid, *rightmost).right(),
                metrics.page_content_rect.right()
            );
        }
    }
}

#[test]
fn fit_page_zoom_recalculates_after_window_resize() {
    let bounds = crate::domain::document::PageRect {
        x0: 0.0,
        y0: 0.0,
        x1: 1_280.0,
        y1: 720.0,
    };

    let wide =
        PrototypeApp::fit_zoom_for_page(bounds, Vec2::new(1_000.0, 600.0), ZoomMode::FitPage)
            .unwrap();
    let narrow =
        PrototypeApp::fit_zoom_for_page(bounds, Vec2::new(800.0, 600.0), ZoomMode::FitPage)
            .unwrap();

    assert_eq!(wide, (1_000.0 - PAGE_GAP * 2.0) / bounds.width());
    assert_eq!(narrow, (800.0 - PAGE_GAP * 2.0) / bounds.width());
    assert!(narrow < wide);
}

#[test]
fn fit_resize_coalesces_to_the_latest_zoom_before_advancing_generation() {
    let now = Instant::now();
    let debounce_delay = FIT_RENDER_DEBOUNCE_DELAY;
    let before_deadline = Duration::from_nanos(1);
    let mut tab = DocumentTab::new(1, PathBuf::from("missing.pdf"), 0, None);
    let generation = tab.view.generation;

    tab.defer_fit_render(1.1, ZoomMode::FitWidth, now);
    assert_eq!(tab.view.zoom, 1.1);
    assert_eq!(tab.view.generation, generation);
    assert!(tab.fit_render_is_debounced());
    let first_deadline = now + debounce_delay;
    assert!(!tab.commit_deferred_fit_render(first_deadline - before_deadline));

    let second_resize_at = now + debounce_delay / 2;
    tab.defer_fit_render(1.2, ZoomMode::FitWidth, second_resize_at);
    assert_eq!(tab.view.zoom, 1.2);
    assert_eq!(tab.view.generation, generation);
    assert!(!tab.commit_deferred_fit_render(first_deadline));
    let latest_deadline = second_resize_at + debounce_delay;
    assert!(!tab.commit_deferred_fit_render(latest_deadline - before_deadline));
    assert!(tab.commit_deferred_fit_render(latest_deadline));
    assert_eq!(tab.view.generation, generation.wrapping_add(1));
    assert!(!tab.fit_render_is_debounced());
}

#[test]
fn fit_resize_rejects_the_canceled_intermediate_tile_before_texture_upload() {
    let now = Instant::now();
    let mut tab = DocumentTab::new(1, PathBuf::from("missing.pdf"), 0, None);
    let request = TileRequest {
        page_index: 0,
        zoom: 1.0,
        pixels_per_point: 1.0,
        scale: 1.0,
        generation: tab.view.generation,
        expected_revision: 4,
        spec: TileSpec {
            pixel_x: 0,
            pixel_y: 0,
            pixel_width: 512,
            pixel_height: 512,
        },
        priority: RenderPriority::Visible,
    };
    let key = TileCacheKey::from_request(tab.document_id, &request);
    tab.pending_tiles.insert(key, request);
    tab.wanted_tiles.insert(key);
    tab.visible_tiles.insert(key);

    tab.defer_fit_render(1.1, ZoomMode::FitWidth, now);

    assert!(tab.pending_tiles.is_empty());
    assert!(tab.wanted_tiles.is_empty());
    assert!(tab.visible_tiles.is_empty());
    assert!(!tile_result_is_current(
        true,
        key,
        request.generation,
        tab.view.generation,
        Some(request.expected_revision),
        &tab.wanted_tiles,
    ));
}

#[test]
fn fixed_zoom_resize_does_not_schedule_a_fit_render_invalidation() {
    let tab = DocumentTab::new(1, PathBuf::from("missing.pdf"), 0, None);
    let generation = tab.view.generation;
    let bounds = crate::domain::document::PageRect {
        x0: 0.0,
        y0: 0.0,
        x1: 1_280.0,
        y1: 720.0,
    };

    assert!(
        PrototypeApp::fit_zoom_for_page(bounds, Vec2::new(800.0, 600.0), ZoomMode::Fixed).is_none()
    );
    assert_eq!(tab.view.generation, generation);
    assert!(!tab.fit_render_is_debounced());
}

fn wheel_event(unit: MouseWheelUnit, delta: Vec2, phase: TouchPhase, control_held: bool) -> Event {
    Event::MouseWheel {
        unit,
        delta,
        phase,
        modifiers: Modifiers {
            ctrl: control_held,
            ..Modifiers::default()
        },
    }
}

#[test]
fn fit_width_scroll_area_uses_the_stored_bottom_for_wheel_transition() {
    let bounds = crate::domain::document::PageRect {
        x0: 0.0,
        y0: 0.0,
        x1: 600.0,
        y1: 1_600.0,
    };
    let screen_size = Vec2::new(800.0, 600.0);
    let context = egui::Context::default();
    let mut reconstructed_bottom = false;
    let mut actual_bottom = false;

    for frame in 0..4 {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, screen_size)),
            ..Default::default()
        };
        let _output = context.run_ui(input, |ui| {
            let viewport_size = ui.available_size();
            let zoom =
                PrototypeApp::fit_zoom_for_page(bounds, viewport_size, ZoomMode::FitWidth).unwrap();
            let geometry = single_page_geometry(bounds, zoom, viewport_size);
            let maximum_offset = (geometry.content_size - viewport_size).max(Vec2::ZERO);
            let id = scroll_area_state_id(ui, "fit-width-wheel-edge");
            let stored_offset = egui::scroll_area::State::load(ui.ctx(), id)
                .map(|state| state.offset)
                .unwrap_or(Vec2::ZERO);
            let starting_offset = clamp_scroll_offset(stored_offset, maximum_offset);
            reconstructed_bottom =
                starting_offset.y >= maximum_offset.y - SINGLE_PAGE_EDGE_TOLERANCE_POINTS;

            let mut scroll_area = egui::ScrollArea::both()
                .id_salt("fit-width-wheel-edge")
                .auto_shrink([false, false]);
            if frame == 0 {
                scroll_area = scroll_area.scroll_offset(Vec2::splat(f32::INFINITY));
            }
            let output = scroll_area.show_viewport(ui, |ui, _| {
                ui.set_min_size(geometry.content_size);
            });
            let maximum_output_offset =
                (output.content_size - output.inner_rect.size()).max(Vec2::ZERO);
            actual_bottom = output.state.offset.y
                >= maximum_output_offset.y - SINGLE_PAGE_EDGE_TOLERANCE_POINTS;
        });
    }

    assert!(actual_bottom);
    assert_eq!(reconstructed_bottom, actual_bottom);
    let down = [wheel_event(
        MouseWheelUnit::Line,
        Vec2::new(0.0, -1.0),
        TouchPhase::Move,
        false,
    )];
    let mut wheel_state = SinglePageWheelState::default();
    assert_eq!(
        single_page_wheel_steps(
            &down,
            true,
            false,
            reconstructed_bottom,
            false,
            1.0,
            &mut wheel_state,
        ),
        1
    );
}

#[test]
fn arrow_navigation_horizontal_repeats_owned_presses() {
    let (_directory, mut app) = search_interaction_app(3);
    app.documents[0].state = DocumentState::ReadyClean;
    let context = egui::Context::default();
    arrow_navigation_frame(&context, &mut app, Vec::new());

    arrow_navigation_frame(
        &context,
        &mut app,
        vec![arrow_key(Key::ArrowRight, true, false, Modifiers::NONE)],
    );
    assert_eq!(app.documents[0].view.current_page, 1);
    arrow_navigation_frame(
        &context,
        &mut app,
        vec![arrow_key(Key::ArrowRight, true, true, Modifiers::NONE)],
    );
    assert_eq!(app.documents[0].view.current_page, 2);
    arrow_navigation_frame(
        &context,
        &mut app,
        vec![arrow_key(Key::ArrowRight, true, true, Modifiers::NONE)],
    );
    assert_eq!(app.documents[0].view.current_page, 2);
    arrow_navigation_frame(&context, &mut app, arrow_press(Key::ArrowLeft));
    assert_eq!(app.documents[0].view.current_page, 1);
    arrow_navigation_frame(
        &context,
        &mut app,
        vec![arrow_key(Key::ArrowLeft, true, true, Modifiers::NONE)],
    );
    assert_eq!(app.documents[0].view.current_page, 0);
    arrow_navigation_frame(
        &context,
        &mut app,
        vec![arrow_key(Key::ArrowLeft, true, true, Modifiers::NONE)],
    );
    assert_eq!(app.documents[0].view.current_page, 0);
    arrow_navigation_frame(&context, &mut app, arrow_press(Key::ArrowRight));
    assert_eq!(app.documents[0].view.current_page, 1);
}

fn arrow_key(key: Key, pressed: bool, repeat: bool, modifiers: Modifiers) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat,
        modifiers,
    }
}

fn arrow_press(key: Key) -> Vec<Event> {
    vec![
        arrow_key(key, false, false, Modifiers::NONE),
        arrow_key(key, true, false, Modifiers::NONE),
    ]
}

fn arrow_click(context: &egui::Context, app: &mut PrototypeApp, position: Pos2) {
    for pressed in [true, false] {
        arrow_navigation_frame(
            context,
            app,
            vec![
                Event::PointerMoved(position),
                Event::PointerButton {
                    pos: position,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
    }
}

#[test]
fn arrow_navigation_pdf_click_releases_text_focus_for_document_keys() {
    let (_directory, mut app) = search_interaction_app(3);
    prepare_arrow_view(&mut app, DisplayMode::SinglePage, 1.0);
    let context = egui::Context::default();
    arrow_navigation_frame(&context, &mut app, Vec::new());
    context
        .memory_mut(|memory| memory.request_focus(search_query_id(app.documents[0].document_id)));
    arrow_click(&context, &mut app, Pos2::new(600.0, 350.0));
    arrow_navigation_frame(&context, &mut app, arrow_press(Key::ArrowRight));
    assert_eq!(app.documents[0].view.current_page, 1);
}

fn prepare_arrow_view(app: &mut PrototypeApp, mode: DisplayMode, zoom: f32) {
    app.documents[0].state = DocumentState::ReadyClean;
    app.documents[0].view.display_mode = mode;
    app.documents[0].view.zoom_mode = ZoomMode::Fixed;
    app.documents[0].view.zoom = zoom;
}

#[test]
fn arrow_navigation_overflow_hold_stops_and_repress_crosses_once_in_all_directions() {
    for mode in [DisplayMode::Continuous, DisplayMode::SinglePage] {
        for key in [
            Key::ArrowLeft,
            Key::ArrowRight,
            Key::ArrowUp,
            Key::ArrowDown,
        ] {
            let (_directory, mut app) = search_interaction_app(4);
            prepare_arrow_view(&mut app, mode, 4.0);
            for bounds in &mut app.documents[0].info.as_mut().unwrap().page_bounds {
                bounds.x1 = 500.0;
                bounds.y1 = 500.0;
            }
            let axis = if matches!(key, Key::ArrowLeft | Key::ArrowRight) {
                0
            } else {
                1
            };
            let forward = matches!(key, Key::ArrowRight | Key::ArrowDown);
            let target = if forward { 2 } else { 0 };
            app.documents[0].view.current_page = 1;
            app.documents[0].view.scroll_to_page = None;
            app.documents[0].view.restore_anchor = Some(PageAnchor {
                page_index: 1,
                page_x_fraction: 0.5,
                page_y_fraction: 0.5,
            });
            app.documents[0].view.restore_single_anchor = Some(Vec2::splat(0.5));
            let context = egui::Context::default();
            arrow_navigation_frame(&context, &mut app, Vec::new());
            let before = arrow_view_anchor(&app, mode);
            arrow_navigation_frame(&context, &mut app, arrow_press(key));
            let after = arrow_view_anchor(&app, mode);
            let moved_in_requested_direction = if forward {
                after[axis] > before[axis]
            } else {
                after[axis] < before[axis]
            };
            assert!(moved_in_requested_direction, "{mode:?} {key:?}");
            assert!((after[1 - axis] - before[1 - axis]).abs() < 0.001);
            let page_bounds = app.documents[0].info.as_ref().unwrap().page_bounds[1];
            let page_dimension_points = if axis == 0 {
                page_bounds.width() * app.documents[0].view.zoom
            } else {
                page_bounds.height() * app.documents[0].view.zoom
            };
            let scroll_step_points = (after[axis] - before[axis]).abs() * page_dimension_points;
            assert!(scroll_step_points.is_finite() && scroll_step_points > 0.0);
            let frames_to_cover_page =
                ((page_dimension_points + PAGE_GAP * 2.0) / scroll_step_points).ceil() as usize;
            for _ in 0..frames_to_cover_page {
                arrow_navigation_frame(
                    &context,
                    &mut app,
                    vec![arrow_key(key, true, true, Modifiers::NONE)],
                );
                assert_eq!(app.documents[0].view.current_page, 1, "{mode:?} {key:?}");
            }
            let edge = arrow_view_anchor(&app, mode);
            arrow_navigation_frame(&context, &mut app, Vec::new());
            assert_eq!(arrow_view_anchor(&app, mode), edge);
            arrow_navigation_frame(&context, &mut app, arrow_press(key));
            assert_eq!(
                app.documents[0].view.current_page, target,
                "{mode:?} {key:?}"
            );
            arrow_navigation_frame(&context, &mut app, Vec::new());
            let destination = arrow_view_anchor(&app, mode);
            assert!((destination[1 - axis] - edge[1 - axis]).abs() < 0.001);
            if forward {
                assert!(destination[axis] < 0.35);
            } else {
                assert!(destination[axis] > 0.65);
            }
            for _ in 0..frames_to_cover_page {
                arrow_navigation_frame(
                    &context,
                    &mut app,
                    vec![arrow_key(key, true, true, Modifiers::NONE)],
                );
                assert_eq!(
                    app.documents[0].view.current_page, target,
                    "{mode:?} {key:?}"
                );
            }
            let destination_edge = arrow_view_anchor(&app, mode);
            assert!((destination_edge[axis] - edge[axis]).abs() < 0.001);
            arrow_navigation_frame(&context, &mut app, Vec::new());
            assert_eq!(arrow_view_anchor(&app, mode), destination_edge);
        }
    }
}

fn arrow_view_anchor(app: &PrototypeApp, mode: DisplayMode) -> Vec2 {
    let view = &app.documents[0].view;
    match mode {
        DisplayMode::SinglePage => view.single_center_anchor.unwrap(),
        DisplayMode::Continuous => {
            let anchor = view.center_anchor.unwrap();
            assert_eq!(anchor.page_index, view.current_page);
            Vec2::new(anchor.page_x_fraction, anchor.page_y_fraction)
        }
    }
}

#[test]
fn arrow_navigation_fitted_axes_repeat_and_small_continuous_selection_survives_idle() {
    for mode in [DisplayMode::Continuous, DisplayMode::SinglePage] {
        for key in [
            Key::ArrowLeft,
            Key::ArrowRight,
            Key::ArrowUp,
            Key::ArrowDown,
        ] {
            let (_directory, mut app) = search_interaction_app(5);
            prepare_arrow_view(&mut app, mode, 1.0);
            for bounds in &mut app.documents[0].info.as_mut().unwrap().page_bounds {
                bounds.x1 = 100.0;
                bounds.y1 = 100.0;
            }
            let context = egui::Context::default();
            arrow_navigation_frame(&context, &mut app, Vec::new());
            app.documents[0].view.current_page = 2;
            let forward = matches!(key, Key::ArrowRight | Key::ArrowDown);
            arrow_navigation_frame(&context, &mut app, arrow_press(key));
            assert_eq!(
                app.documents[0].view.current_page,
                if forward { 3 } else { 1 },
                "{mode:?} {key:?}"
            );
            arrow_navigation_frame(&context, &mut app, Vec::new());
            let anchor = arrow_view_anchor(&app, mode);
            for _ in 0..3 {
                arrow_navigation_frame(&context, &mut app, Vec::new());
                assert_eq!(arrow_view_anchor(&app, mode), anchor);
            }
            for _ in 0..3 {
                arrow_navigation_frame(
                    &context,
                    &mut app,
                    vec![arrow_key(key, true, true, Modifiers::NONE)],
                );
            }
            assert_eq!(
                app.documents[0].view.current_page,
                if forward { 4 } else { 0 }
            );
            if mode == DisplayMode::Continuous {
                arrow_navigation_frame(&context, &mut app, arrow_press(Key::ArrowRight));
                let mut events = vec![Event::PointerMoved(Pos2::new(600.0, 350.0))];
                events.push(wheel_event(
                    MouseWheelUnit::Line,
                    Vec2::new(0.0, -1.0),
                    TouchPhase::Move,
                    false,
                ));
                arrow_navigation_frame(&context, &mut app, events);
                assert_eq!(app.documents[0].view.current_page, 0);
                arrow_navigation_frame(&context, &mut app, arrow_press(Key::ArrowRight));
                assert_eq!(app.documents[0].view.current_page, 1);
                app.documents[0].view.pan_requested_offset = Some(Vec2::ZERO);
                arrow_navigation_frame(&context, &mut app, Vec::new());
                assert_eq!(app.documents[0].view.current_page, 0);
                app.documents[0].jump_to_page(3);
                arrow_navigation_frame(&context, &mut app, Vec::new());
                assert_eq!(app.documents[0].view.current_page, 0);
            }
        }
    }
}

#[test]
fn arrow_navigation_overflow_hold_does_not_cross_again_when_target_axis_fits() {
    for mode in [DisplayMode::Continuous, DisplayMode::SinglePage] {
        let (_directory, mut app) = search_interaction_app(4);
        prepare_arrow_view(&mut app, mode, 4.0);
        for bounds in &mut app.documents[0].info.as_mut().unwrap().page_bounds {
            bounds.x1 = 500.0;
            bounds.y1 = 500.0;
        }
        app.documents[0].info.as_mut().unwrap().page_bounds[1].x1 = 100.0;
        app.documents[0].view.scroll_to_page = None;
        app.documents[0].view.restore_anchor = Some(PageAnchor {
            page_index: 0,
            page_x_fraction: 1.0,
            page_y_fraction: 0.5,
        });
        app.documents[0].view.restore_single_anchor = Some(Vec2::new(1.0, 0.5));
        let context = egui::Context::default();
        arrow_navigation_frame(&context, &mut app, Vec::new());
        arrow_navigation_frame(&context, &mut app, arrow_press(Key::ArrowRight));
        assert_eq!(app.documents[0].view.current_page, 1);
        for _ in 0..3 {
            arrow_navigation_frame(
                &context,
                &mut app,
                vec![arrow_key(Key::ArrowRight, true, true, Modifiers::NONE)],
            );
            assert_eq!(app.documents[0].view.current_page, 1);
        }
        // 新しいholdはfitページから移動できるが、overflowへ着いた後はページ内だけを動く。
        arrow_navigation_frame(&context, &mut app, arrow_press(Key::ArrowRight));
        assert_eq!(app.documents[0].view.current_page, 2);
        for _ in 0..70 {
            arrow_navigation_frame(
                &context,
                &mut app,
                vec![arrow_key(Key::ArrowRight, true, true, Modifiers::NONE)],
            );
            assert_eq!(app.documents[0].view.current_page, 2);
        }
    }
}

#[test]
fn arrow_navigation_axes_fit_independently_of_zoom() {
    for mode in [DisplayMode::Continuous, DisplayMode::SinglePage] {
        for (width, height, fitted_key, scroll_key) in [
            (100.0, 2000.0, Key::ArrowRight, Key::ArrowDown),
            (2000.0, 100.0, Key::ArrowDown, Key::ArrowRight),
        ] {
            let (_directory, mut app) = search_interaction_app(3);
            prepare_arrow_view(&mut app, mode, 1.0);
            for bounds in &mut app.documents[0].info.as_mut().unwrap().page_bounds {
                bounds.x1 = width;
                bounds.y1 = height;
            }
            let context = egui::Context::default();
            arrow_navigation_frame(&context, &mut app, Vec::new());
            arrow_navigation_frame(&context, &mut app, arrow_press(scroll_key));
            assert_eq!(app.documents[0].view.current_page, 0);
            arrow_navigation_frame(&context, &mut app, arrow_press(fitted_key));
            assert_eq!(
                app.documents[0].view.current_page, 1,
                "{mode:?} {fitted_key:?}"
            );
            arrow_navigation_frame(
                &context,
                &mut app,
                vec![arrow_key(fitted_key, true, true, Modifiers::NONE)],
            );
            assert_eq!(app.documents[0].view.current_page, 2);
        }
    }
}

#[test]
fn arrow_navigation_horizontal_boundaries_modifiers_and_page_keys() {
    for mode in [DisplayMode::Continuous, DisplayMode::SinglePage] {
        let (_directory, mut app) = search_interaction_app(3);
        prepare_arrow_view(&mut app, mode, 4.0);
        let context = egui::Context::default();
        arrow_navigation_frame(&context, &mut app, Vec::new());
        arrow_navigation_frame(&context, &mut app, arrow_press(Key::ArrowLeft));
        assert_eq!(app.documents[0].view.current_page, 0);
        for modifiers in [
            Modifiers::CTRL,
            Modifiers::SHIFT,
            Modifiers::ALT,
            Modifiers::COMMAND,
        ] {
            arrow_navigation_frame(
                &context,
                &mut app,
                vec![arrow_key(Key::ArrowRight, true, false, modifiers)],
            );
            assert_eq!(app.documents[0].view.current_page, 0);
        }
        arrow_navigation_frame(&context, &mut app, arrow_press(Key::ArrowRight));
        assert_eq!(app.documents[0].view.current_page, 1);
        arrow_navigation_frame(
            &context,
            &mut app,
            vec![arrow_key(Key::ArrowRight, true, true, Modifiers::NONE)],
        );
        arrow_navigation_frame(
            &context,
            &mut app,
            vec![arrow_key(Key::ArrowRight, true, true, Modifiers::NONE)],
        );
        assert_eq!(app.documents[0].view.current_page, 2);
        arrow_navigation_frame(&context, &mut app, arrow_press(Key::ArrowLeft));
        assert_eq!(app.documents[0].view.current_page, 1);
        arrow_navigation_frame(
            &context,
            &mut app,
            vec![arrow_key(Key::ArrowLeft, true, true, Modifiers::NONE)],
        );
        assert_eq!(app.documents[0].view.current_page, 0);
        arrow_navigation_frame(
            &context,
            &mut app,
            vec![arrow_key(Key::ArrowLeft, true, true, Modifiers::NONE)],
        );
        assert_eq!(app.documents[0].view.current_page, 0);
        arrow_navigation_frame(&context, &mut app, arrow_press(Key::PageUp));
        assert_eq!(app.documents[0].view.current_page, 0);
        arrow_navigation_frame(&context, &mut app, arrow_press(Key::PageDown));
        assert_eq!(app.documents[0].view.current_page, 1);
        let mut events = arrow_press(Key::PageDown);
        events.extend(arrow_press(Key::ArrowRight));
        arrow_navigation_frame(&context, &mut app, events);
        assert_eq!(app.documents[0].view.current_page, 2);
    }
}

#[test]
fn arrow_navigation_single_fitted_pages_accept_repeats_and_respect_boundaries() {
    let (_directory, mut app) = search_interaction_app(3);
    prepare_arrow_view(&mut app, DisplayMode::SinglePage, 1.0);
    let context = egui::Context::default();
    arrow_navigation_frame(&context, &mut app, Vec::new());
    for (key, expected) in [
        (Key::ArrowUp, 0),
        (Key::ArrowDown, 1),
        (Key::ArrowDown, 2),
        (Key::ArrowDown, 2),
        (Key::ArrowUp, 1),
        (Key::ArrowUp, 0),
        (Key::ArrowUp, 0),
    ] {
        arrow_navigation_frame(&context, &mut app, arrow_press(key));
        assert_eq!(app.documents[0].view.current_page, expected);
    }
    arrow_navigation_frame(&context, &mut app, arrow_press(Key::ArrowDown));
    assert_eq!(app.documents[0].view.current_page, 1);
    arrow_navigation_frame(
        &context,
        &mut app,
        vec![arrow_key(Key::ArrowDown, true, true, Modifiers::NONE)],
    );
    assert_eq!(app.documents[0].view.current_page, 2);
    arrow_navigation_frame(
        &context,
        &mut app,
        vec![arrow_key(Key::ArrowDown, true, true, Modifiers::NONE)],
    );
    assert_eq!(app.documents[0].view.current_page, 2);
    arrow_navigation_frame(&context, &mut app, arrow_press(Key::ArrowUp));
    assert_eq!(app.documents[0].view.current_page, 1);
    arrow_navigation_frame(
        &context,
        &mut app,
        vec![arrow_key(Key::ArrowUp, true, true, Modifiers::NONE)],
    );
    assert_eq!(app.documents[0].view.current_page, 0);
    arrow_navigation_frame(
        &context,
        &mut app,
        vec![arrow_key(Key::ArrowUp, true, true, Modifiers::NONE)],
    );
    assert_eq!(app.documents[0].view.current_page, 0);
}

#[test]
fn arrow_navigation_preserves_focused_inputs_ime_popups_and_modals() {
    for focus in 0..4 {
        let (_directory, mut app) = search_interaction_app(3);
        prepare_arrow_view(&mut app, DisplayMode::SinglePage, 1.0);
        let context = egui::Context::default();
        let document_id = app.documents[0].document_id;
        let input_id = match focus {
            0 => search_query_id(document_id),
            1 => page_number_id(document_id),
            2 => annotation_comment_id(
                document_id,
                AnnotationId {
                    page_index: 0,
                    xref: 1,
                },
            ),
            _ => Id::new("unknown-input"),
        };
        context.memory_mut(|memory| memory.request_focus(input_id));
        let mut text = "text".to_owned();
        let mut event_preserved = false;
        let _ = context.run_ui(
            egui::RawInput {
                events: arrow_press(Key::ArrowRight),
                ..Default::default()
            },
            |ui| {
                app.handle_shortcuts(ui.ctx());
                app.central_panel(ui, None);
                event_preserved = ui.input(|input| input.key_pressed(Key::ArrowRight));
                ui.add(egui::TextEdit::singleline(&mut text).id(input_id));
            },
        );
        assert_eq!(app.documents[0].view.current_page, 0);
        assert!(event_preserved);
    }
    for protection in 0..7 {
        let (_directory, mut app) = search_interaction_app(3);
        prepare_arrow_view(&mut app, DisplayMode::SinglePage, 1.0);
        let context = egui::Context::default();
        arrow_navigation_frame(&context, &mut app, Vec::new());
        let mut events = arrow_press(Key::ArrowDown);
        match protection {
            0 => events.push(Event::Ime(egui::ImeEvent::Preedit {
                text: "変換".to_owned(),
                active_range_chars: None,
            })),
            1 => events.push(Event::Ime(egui::ImeEvent::Commit("確定".to_owned()))),
            2 => egui::Popup::open_id(&context, Id::new("navigation-menu")),
            3 => app.discard_reload_confirmation = Some(app.documents[0].document_id),
            4 => app.session_close_failure = Some("保存失敗".to_owned()),
            5 => install_annotation_editor_draft(&mut app, "draft"),
            6 => app.documents[0].search_ime_composing = true,
            _ => unreachable!(),
        }
        let mut event_preserved = false;
        let _ = context.run_ui(
            egui::RawInput {
                events,
                ..Default::default()
            },
            |ui| {
                app.central_panel(ui, None);
                event_preserved = ui.input(|input| input.key_pressed(Key::ArrowDown));
            },
        );
        assert_eq!(app.documents[0].view.current_page, 0);
        assert!(event_preserved);
    }
}

#[test]
fn arrow_navigation_prioritizes_wheel_pan_and_restores_offsets_once() {
    let (_directory, mut app) = search_interaction_app(4);
    prepare_arrow_view(&mut app, DisplayMode::SinglePage, 1.0);
    let context = egui::Context::default();
    arrow_navigation_frame(&context, &mut app, Vec::new());
    let mut events = arrow_press(Key::ArrowDown);
    events.extend([
        Event::PointerMoved(Pos2::new(600.0, 350.0)),
        wheel_event(
            MouseWheelUnit::Line,
            Vec2::new(0.0, -1.0),
            TouchPhase::Move,
            false,
        ),
    ]);
    arrow_navigation_frame(&context, &mut app, events);
    assert_eq!(app.documents[0].view.current_page, 1);
    let context = egui::Context::default();
    prepare_arrow_view(&mut app, DisplayMode::SinglePage, 4.0);
    app.documents[0].view.restore_single_anchor = Some(Vec2::new(0.5, 0.5));
    arrow_navigation_frame(&context, &mut app, Vec::new());
    app.documents[0].view.pan_requested_offset = Some(Vec2::new(0.0, 50.0));
    arrow_navigation_frame(&context, &mut app, arrow_press(Key::ArrowDown));
    let panned = app.documents[0].view.single_center_anchor.unwrap();
    arrow_navigation_frame(&context, &mut app, Vec::new());
    assert_eq!(app.documents[0].view.single_center_anchor, Some(panned));
    let restored_anchor = Vec2::splat(0.5);
    app.documents[0].view.restore_single_anchor = Some(restored_anchor);
    arrow_navigation_frame(&context, &mut app, arrow_press(Key::ArrowDown));
    let restored_and_scrolled = app.documents[0].view.single_center_anchor.unwrap();
    assert_eq!(restored_and_scrolled.x, restored_anchor.x);
    assert!(restored_and_scrolled.y > restored_anchor.y);
    arrow_navigation_frame(&context, &mut app, Vec::new());
    assert_eq!(
        app.documents[0].view.single_center_anchor,
        Some(restored_and_scrolled)
    );
}

#[test]
fn arrow_navigation_repeats_do_not_follow_mode_or_window_focus_changes() {
    let (_directory, mut app) = search_interaction_app(3);
    prepare_arrow_view(&mut app, DisplayMode::Continuous, 4.0);
    let context = egui::Context::default();
    arrow_navigation_frame(&context, &mut app, Vec::new());
    arrow_navigation_frame(&context, &mut app, arrow_press(Key::ArrowDown));
    prepare_arrow_view(&mut app, DisplayMode::SinglePage, 4.0);
    arrow_navigation_frame(&context, &mut app, Vec::new());
    let start = app.documents[0].view.single_center_anchor;
    arrow_navigation_frame(
        &context,
        &mut app,
        vec![arrow_key(Key::ArrowDown, true, true, Modifiers::NONE)],
    );
    assert_eq!(app.documents[0].view.single_center_anchor, start);
    let _ = context.run_ui(
        egui::RawInput {
            focused: false,
            ..Default::default()
        },
        |ui| {
            // 非表示中の logic と同じく、PDF UI を構築しない経路で解放する。
            app.handle_shortcuts(ui.ctx());
        },
    );
    arrow_navigation_frame(
        &context,
        &mut app,
        vec![arrow_key(Key::ArrowDown, true, true, Modifiers::NONE)],
    );
    assert_eq!(app.documents[0].view.single_center_anchor, start);
    arrow_navigation_frame(&context, &mut app, arrow_press(Key::ArrowDown));
    assert!(app.documents[0].view.single_center_anchor.unwrap().y > start.unwrap().y);
}

#[test]
fn arrow_navigation_single_does_not_jump_when_residual_scroll_reaches_edge() {
    let (_directory, mut app) = search_interaction_app(3);
    prepare_arrow_view(&mut app, DisplayMode::SinglePage, 4.0);
    for bounds in &mut app.documents[0].info.as_mut().unwrap().page_bounds {
        bounds.y1 = 500.0;
    }
    let context = egui::Context::default();
    app.documents[0].view.restore_single_anchor = Some(Vec2::new(0.5, 0.82));
    arrow_navigation_frame(&context, &mut app, Vec::new());
    let mut events = arrow_press(Key::ArrowDown);
    events.push(Event::PointerMoved(Pos2::new(600.0, 350.0)));
    let _ = context.run_ui(
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 700.0))),
            events,
            ..Default::default()
        },
        |ui| {
            app.menu_bar(ui);
            app.toolbar(ui);
            // 生 wheel event が消えた後の ScrollArea の平滑化・慣性分を合成する。
            ui.ctx()
                .input_mut(|input| input.smooth_scroll_delta.y = -100.0);
            app.central_panel(ui, None);
        },
    );
    assert_eq!(app.documents[0].view.current_page, 0);
    arrow_navigation_frame(
        &context,
        &mut app,
        vec![arrow_key(Key::ArrowDown, true, true, Modifiers::NONE)],
    );
    assert_eq!(app.documents[0].view.current_page, 0);
}

#[test]
fn arrow_navigation_targets_focused_split_pane_and_resets_held_owner() {
    for placement in [
        crate::domain::tabs::SplitPlacement::Right,
        crate::domain::tabs::SplitPlacement::Bottom,
    ] {
        let (directory, mut app) = search_interaction_app(4);
        prepare_arrow_view(&mut app, DisplayMode::SinglePage, 4.0);
        let second_path = directory.path().join("second.pdf");
        write_blank_pdf(&second_path);
        app.open_document(second_path.clone());
        let source = app.documents[0].info.as_ref().unwrap();
        let info = DocumentInfo {
            path: second_path,
            page_bounds: source.page_bounds.clone(),
            highlight_count: source.highlight_count,
            can_save_incrementally: source.can_save_incrementally,
            highlight_capability: source.highlight_capability,
            dirty: source.dirty,
            revision: source.revision,
            #[cfg(debug_assertions)]
            open_time: source.open_time,
            #[cfg(debug_assertions)]
            physical_memory_bytes: source.physical_memory_bytes,
            version: source.version,
        };
        app.documents[1].info = Some(info);
        app.documents[1].state = DocumentState::ReadyClean;
        app.documents[1].view.display_mode = DisplayMode::SinglePage;
        app.documents[1].view.zoom_mode = ZoomMode::Fixed;
        app.documents[1].view.zoom = 4.0;
        let first_id = app.tabs.tabs()[0].id();
        let second_id = app.tabs.tabs()[1].id();
        assert!(app.tabs.create_split(first_id, second_id, placement));
        app.sync_pane_viewports();
        let context = egui::Context::default();
        arrow_navigation_frame(&context, &mut app, Vec::new());
        arrow_click(&context, &mut app, Pos2::new(300.0, 200.0));
        assert_eq!(app.focused_side(), SplitSide::First);
        let first = app.active_index().unwrap();
        let other = 1 - first;
        arrow_navigation_frame(&context, &mut app, arrow_press(Key::ArrowRight));
        assert_eq!(app.documents[first].view.current_page, 1);
        assert_eq!(app.documents[other].view.current_page, 0);
        let first_anchor = app.documents[first].view.single_center_anchor.unwrap();
        arrow_navigation_frame(&context, &mut app, arrow_press(Key::ArrowDown));
        assert!(app.documents[first].view.single_center_anchor.unwrap().y > first_anchor.y);
        let other_anchor = app.documents[other].view.single_center_anchor;
        let second_position = match placement {
            crate::domain::tabs::SplitPlacement::Right => Pos2::new(900.0, 200.0),
            _ => Pos2::new(300.0, 550.0),
        };
        arrow_click(&context, &mut app, second_position);
        assert_eq!(app.focused_side(), SplitSide::Second);
        arrow_navigation_frame(
            &context,
            &mut app,
            vec![arrow_key(Key::ArrowDown, true, true, Modifiers::NONE)],
        );
        assert_eq!(app.documents[other].view.single_center_anchor, other_anchor);
        arrow_navigation_frame(&context, &mut app, arrow_press(Key::ArrowDown));
        assert!(
            app.documents[other].view.single_center_anchor.unwrap().y > other_anchor.unwrap().y
        );
        arrow_navigation_frame(&context, &mut app, arrow_press(Key::ArrowRight));
        assert_eq!(app.documents[other].view.current_page, 1);
        arrow_navigation_frame(&context, &mut app, arrow_press(Key::ArrowLeft));
        assert_eq!(app.documents[other].view.current_page, 0);
        assert_eq!(app.documents[first].view.current_page, 1);
    }
}

#[test]
fn arrow_navigation_processes_one_press_once_per_frame() {
    let (_directory, mut app) = search_interaction_app(4);
    prepare_arrow_view(&mut app, DisplayMode::SinglePage, 1.0);
    let context = egui::Context::default();
    arrow_navigation_frame(&context, &mut app, Vec::new());
    let _ = context.run_ui(
        egui::RawInput {
            events: arrow_press(Key::ArrowRight),
            ..Default::default()
        },
        |ui| {
            let keyboard = app.handle_arrow_navigation(ui.ctx());
            assert!(keyboard.is_some());
            assert!(app.handle_arrow_navigation(ui.ctx()).is_none());
            app.single_page_view(ui, SplitSide::First, 0, keyboard);
            assert_eq!(app.documents[0].view.current_page, 1);
        },
    );
}

fn arrow_navigation_frame(context: &egui::Context, app: &mut PrototypeApp, events: Vec<Event>) {
    let modifiers = events
        .iter()
        .find_map(|event| match event {
            Event::Key { modifiers, .. } => Some(*modifiers),
            _ => None,
        })
        .unwrap_or(Modifiers::NONE);
    let _ = context.run_ui(
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 700.0))),
            events,
            modifiers,
            ..Default::default()
        },
        |ui| {
            app.handle_shortcuts(ui.ctx());
            app.menu_bar(ui);
            app.toolbar(ui);
            app.central_panel(ui, None);
        },
    );
}

#[test]
fn pdf_external_link_uses_url_opener_and_displays_errors_in_both_views() {
    use std::{cell::RefCell, rc::Rc};

    let url = "https://example.com/index.pdf#page=2";
    for display_mode in [DisplayMode::Continuous, DisplayMode::SinglePage] {
        for fail in [false, true] {
            let (_directory, mut app) = search_interaction_app(3);
            prepare_arrow_view(&mut app, display_mode, 4.0);
            set_page_link(
                &mut app.documents[0],
                PageLinkTarget::ExternalUrl(url.to_owned()),
            );
            let opened = Rc::new(RefCell::new(Vec::new()));
            let calls = Rc::clone(&opened);
            app.external_url_opener = Box::new(move |url| {
                calls.borrow_mut().push(url.to_owned());
                if fail {
                    Err(std::io::Error::other("browser launch failed"))
                } else {
                    Ok(())
                }
            });

            let context = egui::Context::default();
            click_page_link(&context, &mut app, Pos2::new(600.0, 200.0));
            assert_eq!(&*opened.borrow(), &[url]);
            assert_eq!(app.documents[0].view.current_page, 0);
            if fail {
                let error = app.error.as_deref().unwrap().to_owned();
                assert!(error.contains("ブラウザ"));
                assert!(error.contains("browser launch failed"));
                let output = context.run_ui(Default::default(), |ui| app.error_banner(ui));
                assert!(output.shapes.iter().any(|shape| {
                    matches!(&shape.shape, egui::Shape::Text(text)
                        if text.galley.text().contains(&error))
                }));
            } else {
                assert!(app.error.is_none());
            }
        }
    }
}

#[test]
fn pdf_internal_link_jumps_in_the_clicked_split_pane_in_both_views() {
    for display_mode in [DisplayMode::Continuous, DisplayMode::SinglePage] {
        let (directory, mut app) = search_interaction_app(3);
        prepare_arrow_view(&mut app, display_mode, 4.0);
        let second_path = directory.path().join("second.pdf");
        write_blank_pdf(&second_path);
        app.open_document(second_path.clone());
        let source = app.documents[0].info.as_ref().unwrap();
        app.documents[1].info = Some(DocumentInfo {
            path: second_path,
            page_bounds: source.page_bounds.clone(),
            highlight_count: source.highlight_count,
            can_save_incrementally: source.can_save_incrementally,
            highlight_capability: source.highlight_capability,
            dirty: source.dirty,
            revision: source.revision,
            #[cfg(debug_assertions)]
            open_time: source.open_time,
            #[cfg(debug_assertions)]
            physical_memory_bytes: source.physical_memory_bytes,
            version: source.version,
        });
        app.documents[1].state = DocumentState::ReadyClean;
        app.documents[1].view.display_mode = display_mode;
        app.documents[1].view.zoom_mode = ZoomMode::Fixed;
        app.documents[1].view.zoom = 4.0;
        set_page_link(
            &mut app.documents[1],
            PageLinkTarget::InternalPage { page_index: 2 },
        );
        let first = app.tabs.tabs()[0].id();
        let second = app.tabs.tabs()[1].id();
        assert!(
            app.tabs
                .create_split(second, first, crate::domain::tabs::SplitPlacement::Right)
        );
        app.select_tab(0);
        app.sync_pane_viewports();

        let context = egui::Context::default();
        click_page_link(&context, &mut app, Pos2::new(900.0, 200.0));
        assert_eq!(app.active_index(), Some(1));
        assert_eq!(app.documents[0].view.current_page, 0);
        assert_eq!(app.documents[1].view.current_page, 2);
        if display_mode == DisplayMode::Continuous {
            assert_eq!(app.documents[1].view.scroll_to_page, Some(2));
        }
    }
}

fn set_page_link(tab: &mut DocumentTab, target: PageLinkTarget) {
    let bounds = tab.info.as_ref().unwrap().page_bounds[0];
    tab.text_snapshots.insert(
        TextSnapshotKey {
            page_index: 0,
            revision: 0,
        },
        TextPageSnapshot {
            page_index: 0,
            revision: 0,
            glyphs: Vec::new(),
            links: vec![PageLink {
                quad: PageQuad {
                    upper_left: PagePoint::new(bounds.x0, bounds.y0),
                    upper_right: PagePoint::new(bounds.x1, bounds.y0),
                    lower_left: PagePoint::new(bounds.x0, bounds.y1),
                    lower_right: PagePoint::new(bounds.x1, bounds.y1),
                },
                target,
            }],
            non_text_targets: Vec::new(),
        },
    );
}

fn click_page_link(context: &egui::Context, app: &mut PrototypeApp, pos: Pos2) {
    for events in [
        vec![Event::PointerMoved(pos)],
        vec![Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        }],
        vec![Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        }],
    ] {
        let _ = context.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 700.0))),
                events,
                ..Default::default()
            },
            |ui| {
                app.central_panel(ui, None);
            },
        );
    }
}

#[test]
fn single_page_view_line_wheel_navigates_pages_and_respects_boundaries() {
    let (_directory, mut app) = search_interaction_app(3);
    let context = egui::Context::default();
    let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 700.0));
    let pointer = screen.center();
    app.documents[0].state = DocumentState::ReadyClean;
    app.documents[0].view.display_mode = DisplayMode::SinglePage;
    app.documents[0].view.zoom_mode = ZoomMode::FitPage;

    let _ = context.run_ui(
        egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        },
        |ui| {
            app.central_panel(ui, None);
        },
    );

    for (start_page, delta_y, control_held, expected_page) in [
        (0, -1.0, false, 1),
        (1, 1.0, false, 0),
        (0, 1.0, false, 0),
        (2, -1.0, false, 2),
        (1, -1.0, true, 1),
    ] {
        app.documents[0].view.current_page = start_page;
        let modifiers = if control_held {
            Modifiers::CTRL
        } else {
            Modifiers::NONE
        };
        let input = egui::RawInput {
            screen_rect: Some(screen),
            events: vec![
                Event::PointerMoved(pointer),
                wheel_event(
                    MouseWheelUnit::Line,
                    Vec2::new(0.0, delta_y),
                    TouchPhase::Move,
                    control_held,
                ),
            ],
            modifiers,
            ..Default::default()
        };
        let _ = context.run_ui(input, |ui| {
            app.central_panel(ui, None);
        });

        assert_eq!(app.documents[0].view.current_page, expected_page);
        if expected_page != start_page {
            let expected_anchor_y = if delta_y < 0.0 { 0.0 } else { 1.0 };
            assert_eq!(
                app.documents[0]
                    .view
                    .restore_single_anchor
                    .map(|anchor| anchor.y),
                Some(expected_anchor_y)
            );
        }
    }
}

#[test]
fn page_input_column_capacity_covers_the_largest_page_number() {
    let last_short_number = 10_usize.pow(PAGE_INPUT_MINIMUM_COLUMNS as u32) - 1;

    for page_count in [last_short_number, last_short_number + 1, usize::MAX] {
        assert!(
            page_number_input_columns(page_count) >= page_count.to_string().len(),
            "page number {page_count} must fit"
        );
    }
}

#[test]
fn page_input_width_stays_stable_for_short_documents_and_fits_long_page_numbers() {
    let context = egui::Context::default();
    let last_short_number = 10_usize.pow(PAGE_INPUT_MINIMUM_COLUMNS as u32) - 1;
    let _output = context.run_ui(Default::default(), |ui| {
        let mut measure_input = |page_count: usize| {
            let mut page_number = page_count.to_string();
            let width = page_number_input_width(ui, page_count);
            let size = Vec2::new(width, TOOLBAR_CONTROL_HEIGHT);
            let output = ui
                .allocate_ui(size, |input_ui| {
                    toolbar_singleline_text_edit(&mut page_number)
                        .min_size(size)
                        .desired_width(width)
                        .show(input_ui)
                })
                .inner;
            assert!(output.galley.size().x <= output.text_clip_rect.width());
            output.response.rect.width()
        };
        let short_width = measure_input(9);
        assert_eq!(measure_input(last_short_number), short_width);
        assert!(measure_input(usize::MAX) > short_width);
    });
}

#[test]
fn page_navigation_preserves_the_render_generation() {
    let path = PathBuf::from("missing.pdf");
    let mut tab = DocumentTab::new(1, path.clone(), 0, None);
    let bounds = crate::domain::document::PageRect {
        x0: 0.0,
        y0: 0.0,
        x1: 100.0,
        y1: 200.0,
    };
    tab.info = Some(DocumentInfo {
        path,
        page_bounds: vec![bounds; 2],
        highlight_count: 0,
        can_save_incrementally: false,
        highlight_capability: crate::domain::document::HighlightCapability::Allowed,
        dirty: false,
        revision: 0,
        #[cfg(debug_assertions)]
        open_time: Duration::ZERO,
        #[cfg(debug_assertions)]
        physical_memory_bytes: None,
        version: crate::domain::document::DocumentVersion {
            identity_primary: 0,
            identity_secondary: 0,
            length: 0,
            modified: std::time::SystemTime::UNIX_EPOCH,
        },
    });
    let generation = tab.view.generation;

    tab.jump_to_page(1);

    assert_eq!(tab.view.current_page, 1);
    assert_eq!(tab.view.generation, generation);
}

#[test]
fn reload_success_clamps_page_clears_outline_selection_search_and_advances_generations() {
    let mut tab = DocumentTab::new(1, PathBuf::from("missing.pdf"), 0, None);
    tab.view.current_page = 4;
    tab.view.scroll_to_page = Some(4);
    tab.page_input = "5".to_owned();
    tab.outline = Some(Vec::new());
    tab.outline_requested = true;
    tab.search.query = "needle".to_owned();
    tab.search.record_matches(
        4,
        vec![crate::domain::document::SearchMatch { quads: Vec::new() }],
        5,
    );
    tab.selection_generation = 7;
    tab.search.generation = 9;
    tab.selection = Some(SelectionSnapshot {
        page_index: 4,
        text: "selected".to_owned(),
        display_quads: Vec::new(),
        quads: Vec::new(),
        generation: 7,
        #[cfg(debug_assertions)]
        extraction_time: Duration::ZERO,
    });
    let search_generation = tab.search.generation;
    let selection_generation = tab.selection_generation;
    let render_generation = tab.view.generation;
    let thumbnail_generation = tab.thumbnail_generation;

    tab.prepare_for_external_reload(2);
    tab.invalidate_rendering();
    let _ = tab.invalidate_thumbnails();

    assert_eq!(tab.view.current_page, 1);
    assert_eq!(tab.view.scroll_to_page, Some(1));
    assert_eq!(tab.page_input, "2");
    assert!(tab.outline.is_none());
    assert!(!tab.outline_requested);
    assert!(tab.selection.is_none());
    assert!(tab.search.pages().is_empty());
    assert_eq!(tab.search.query, "needle");
    assert_ne!(tab.search.generation, search_generation);
    assert_ne!(tab.selection_generation, selection_generation);
    assert_ne!(tab.view.generation, render_generation);
    assert_ne!(tab.thumbnail_generation, thumbnail_generation);
}

#[test]
fn pane_transition_restores_the_mode_specific_center_anchor() {
    let mut tab = DocumentTab::new(1, PathBuf::from("missing.pdf"), 0, None);
    let continuous_anchor = PageAnchor {
        page_index: 4,
        page_x_fraction: 0.3,
        page_y_fraction: 0.7,
    };
    tab.view.center_anchor = Some(continuous_anchor);
    tab.view.autoscroll = Some(AutoscrollState {
        anchor: Pos2::ZERO,
        requested_offset: None,
    });

    tab.prepare_for_pane_transition();

    assert_eq!(tab.view.restore_anchor, Some(continuous_anchor));
    assert!(tab.view.autoscroll.is_none());

    let single_anchor = Vec2::new(0.2, 0.8);
    tab.view.display_mode = DisplayMode::SinglePage;
    tab.view.single_center_anchor = Some(single_anchor);
    tab.prepare_for_pane_transition();

    assert_eq!(tab.view.restore_single_anchor, Some(single_anchor));
}

#[test]
fn closing_an_inactive_first_split_member_preserves_the_second_member_anchor() {
    let directory = tempfile::tempdir().unwrap();
    let paths = (0..3)
        .map(|index| {
            let path = directory.path().join(format!("inactive-close-{index}.pdf"));
            write_blank_pdf(&path);
            path
        })
        .collect::<Vec<_>>();
    let mut app = PrototypeApp::from_startup(
        paths,
        SessionStore::new(directory.path().join("session.json")),
    );
    let ids = app
        .tabs
        .tabs()
        .iter()
        .map(|tab| tab.id())
        .collect::<Vec<_>>();
    assert!(
        app.tabs
            .create_split(ids[0], ids[1], crate::domain::tabs::SplitPlacement::Left)
    );
    assert!(app.tabs.select_tab(ids[2]));
    let anchor = PageAnchor {
        page_index: 0,
        page_x_fraction: 0.3,
        page_y_fraction: 0.4,
    };
    let second_index = app.tabs.tab_registry_index(ids[1]).unwrap();
    app.documents[second_index].view.center_anchor = Some(anchor);
    app.documents[second_index].view.restore_anchor = None;

    let first_index = app.tabs.tab_registry_index(ids[0]).unwrap();
    assert!(app.remove_tab_now(first_index));

    let remaining_index = app.tabs.tab_registry_index(ids[1]).unwrap();
    assert_eq!(
        app.documents[remaining_index].view.restore_anchor,
        Some(anchor)
    );
}

#[test]
fn runtime_layout_drops_unavailable_tabs_and_keeps_valid_focus() {
    let (_directory, ids) = runtime_tab_ids(3);
    let saved = SessionLayout {
        entries: vec![
            SessionEntry::Split {
                tab_indices: [0, 1],
                direction: SessionSplitDirection::Horizontal,
                ratio: 0.4,
                focused_tab: 1,
            },
            SessionEntry::Single { tab_index: 2 },
        ],
        active_tab: Some(2),
    };

    let (entries, active) = restored_runtime_layout(&saved, &[Some(ids[0]), None, Some(ids[2])]);

    assert_eq!(
        entries,
        vec![
            RestoredTabEntry::Single(ids[0]),
            RestoredTabEntry::Single(ids[2])
        ]
    );
    assert_eq!(active, Some(ids[2]));

    let (entries, active) = restored_runtime_layout(&saved, &[Some(ids[0]), None, None]);
    assert_eq!(entries, vec![RestoredTabEntry::Single(ids[0])]);
    assert_eq!(active, Some(ids[0]));
}

#[test]
fn floating_windows_and_popups_block_pane_input_but_tooltips_do_not() {
    let id = Id::new("layer-test");

    assert!(!foreground_layer_blocks_pane_input(Some(LayerId::new(
        egui::Order::Background,
        id,
    ))));
    assert!(foreground_layer_blocks_pane_input(Some(LayerId::new(
        egui::Order::Middle,
        id,
    ))));
    assert!(foreground_layer_blocks_pane_input(Some(LayerId::new(
        egui::Order::Foreground,
        id,
    ))));
    assert!(!foreground_layer_blocks_pane_input(Some(LayerId::new(
        egui::Order::Tooltip,
        id,
    ))));
}

#[test]
fn suspension_chooses_oldest_inactive_fully_suspendable_document() {
    let candidates = [(true, 2), (false, 1), (true, 3), (false, 0)];

    assert_eq!(oldest_suspendable_index(&[0], &candidates), Some(2));
    assert_eq!(oldest_suspendable_index(&[2], &candidates), Some(0));
}

#[test]
fn suspension_skips_oldest_document_while_it_is_printing() {
    let candidates = [(false, 0), (true, 1), (true, 2)];

    assert_eq!(oldest_suspendable_index(&[2], &candidates), Some(1));
}

#[test]
fn worker_disconnect_clears_every_close_blocking_operation() {
    let mut tab = DocumentTab::new(1, PathBuf::from("missing.pdf"), 0, None);
    tab.state = DocumentState::Saving;
    tab.pending_edits = 1;
    tab.pending_annotation_pages.insert(AnnotationPageRequest {
        page_index: 0,
        expected_revision: 0,
    });
    tab.undo_in_flight = true;
    tab.save_in_flight = true;
    tab.print_in_flight = true;
    tab.edit_history.push(EditAction::CreateHighlight {
        page_index: 0,
        annotation_xref: 1,
    });
    tab.save_as = SaveAsState::Saving(SaveAsRequest {
        path: PathBuf::from("saved-copy.pdf"),
        expected_destination: None,
    });

    tab.mark_worker_disconnected();

    assert_eq!(tab.pending_edits, 0);
    assert!(tab.pending_annotation_pages.is_empty());
    assert!(!tab.undo_in_flight);
    assert!(!tab.is_saving());
    assert!(matches!(tab.save_as, SaveAsState::Idle));
    assert!(!tab.is_printing());
    assert!(tab.has_unsaved_changes());
    assert_eq!(tab.state, DocumentState::Error);
    assert!(tab.service.is_none());
}

#[test]
fn conflict_state_is_dedicated_and_survives_status_like_local_changes() {
    let version = DocumentVersion {
        identity_primary: 1,
        identity_secondary: 2,
        length: 3,
        modified: std::time::SystemTime::UNIX_EPOCH,
    };
    let mut tab = DocumentTab::new(1, PathBuf::from("conflict.pdf"), 0, None);
    tab.external_conflict = Some(ExternalConflict { version });
    tab.state = DocumentState::ReadyDirty;
    tab.edit_history.clear();

    assert!(tab.error.is_none());
    assert_eq!(tab.external_conflict, Some(ExternalConflict { version }));
    assert!(tab.has_unsaved_changes());
}

#[test]
fn save_as_single_flight_and_cancel_keep_dirty_state_and_worker_disconnect_resets_state() {
    let mut tab = DocumentTab::new(1, PathBuf::from("source.pdf"), 0, None);
    tab.state = DocumentState::ReadyDirty;
    tab.save_as = SaveAsState::Saving(SaveAsRequest {
        path: PathBuf::from("copy.pdf"),
        expected_destination: None,
    });
    assert!(tab.is_saving());
    assert!(tab.has_unsaved_changes());

    tab.save_as = SaveAsState::Idle;
    assert!(!tab.is_saving());
    assert!(tab.has_unsaved_changes());

    tab.save_as = SaveAsState::Saving(SaveAsRequest {
        path: PathBuf::from("copy.pdf"),
        expected_destination: None,
    });
    tab.mark_worker_disconnected();
    assert!(matches!(tab.save_as, SaveAsState::Idle));
    assert!(tab.error.is_some());
}

#[test]
fn worker_errors_have_japanese_guidance_and_keep_diagnostic_detail() {
    let detail = "backend error 42";
    for (operation, failure, advice) in [
        ("save", "保存", "権限"),
        ("print", "印刷", "プリンター"),
        ("search", "検索", "検索語"),
    ] {
        let message = document_failure_message(operation, detail);

        assert!(message.contains(failure));
        assert!(message.contains(advice));
        assert!(message.contains(detail));
    }
}

#[test]
fn error_banner_dismisses_app_and_active_document_errors_independently() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("error-banner.pdf");
    write_blank_pdf(&path);
    let mut app = PrototypeApp::from_startup(
        vec![path],
        SessionStore::new(directory.path().join("session.json")),
    );
    app.select_tab(0);
    assert_eq!(app.active_index(), Some(0));
    app.documents[0].state = DocumentState::Error;
    app.error = Some("app failure".to_owned());
    app.documents[0].error = Some("document failure".to_owned());

    let context = egui::Context::default();
    let run_frame = |app: &mut PrototypeApp, events| {
        context.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0))),
                events,
                ..Default::default()
            },
            |ui| app.error_banner(ui),
        )
    };
    let click = |app: &mut PrototypeApp, control| {
        let position = context
            .read_response(Id::new(control))
            .unwrap()
            .rect
            .center();
        for pressed in [true, false] {
            let _ = run_frame(app, primary_pointer_events(position, pressed));
        }
    };

    let _ = run_frame(&mut app, Vec::new());
    click(&mut app, "dismiss-app-error");

    assert!(app.error.is_none());
    assert_eq!(app.documents[0].error.as_deref(), Some("document failure"));
    assert_eq!(app.documents[0].state, DocumentState::Error);

    app.error = Some("app failure after dismissal".to_owned());
    let _ = run_frame(&mut app, Vec::new());
    click(&mut app, "dismiss-document-error");

    assert_eq!(app.error.as_deref(), Some("app failure after dismissal"));
    assert!(app.documents[0].error.is_none());
    assert_eq!(app.documents[0].state, DocumentState::Error);
}

#[test]
fn external_conflict_warning_uses_theme_warning_foreground() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("external-conflict-warning.pdf");
    write_blank_pdf(&path);
    let mut app = PrototypeApp::from_startup(
        vec![path],
        SessionStore::new(directory.path().join("session.json")),
    );
    app.select_tab(0);
    app.documents[0].external_conflict = Some(ExternalConflict {
        version: DocumentVersion {
            identity_primary: 1,
            identity_secondary: 2,
            length: 3,
            modified: std::time::SystemTime::UNIX_EPOCH,
        },
    });

    let document_id = app.documents[0].document_id;
    for visuals in [egui::Visuals::light(), egui::Visuals::dark()] {
        let context = egui::Context::default();
        let warn_fg_color = visuals.warn_fg_color;
        context.set_visuals(visuals);
        let frame = |app: &mut PrototypeApp, events| {
            context.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    app.error_banner(ui);
                },
            )
        };
        let _ = frame(&mut app, Vec::new());
        let output = frame(&mut app, Vec::new());
        assert!(output.shapes.iter().any(|clipped| {
            matches!(&clipped.shape, egui::Shape::Text(text)
                if text.galley.job.sections.iter().any(|section| section.format.color == warn_fg_color))
        }));

        let reload = context
            .read_response(Id::new("discard-and-reload"))
            .unwrap()
            .rect;
        for pressed in [true, false] {
            let _ = frame(&mut app, primary_pointer_events(reload.center(), pressed));
        }

        assert_eq!(app.discard_reload_confirmation, Some(document_id));
        assert!(app.documents[0].external_conflict.is_some());
        assert!(!app.documents[0].reload_in_flight);
        app.cancel_conflicted_document_reload();
    }
}

#[test]
fn queued_save_blocks_close_until_document_returns_clean() {
    let after_highlight_event = state_after_document_info(DocumentState::Saving, true);
    let save_in_flight = true;
    assert_eq!(after_highlight_event, DocumentState::Saving);
    assert!(document_save_blocks_close(save_in_flight));

    let after_info_failure = DocumentState::Error;
    assert_eq!(after_info_failure, DocumentState::Error);
    assert!(document_save_blocks_close(save_in_flight));

    let after_save_event = state_after_document_info(after_highlight_event, false);
    assert_eq!(after_save_event, DocumentState::ReadyClean);
    assert!(!document_save_blocks_close(false));
}

fn search_interaction_app(page_count: usize) -> (tempfile::TempDir, PrototypeApp) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("search-interaction.pdf");
    write_blank_pdf(&path);
    let mut app = PrototypeApp::from_startup(
        vec![path.clone()],
        SessionStore::new(directory.path().join("session.json")),
    );
    let bounds = crate::domain::document::PageRect {
        x0: 0.0,
        y0: 0.0,
        x1: 100.0,
        y1: 200.0,
    };
    app.documents[0].info = Some(DocumentInfo {
        path,
        page_bounds: vec![bounds; page_count],
        highlight_count: 0,
        can_save_incrementally: false,
        highlight_capability: crate::domain::document::HighlightCapability::Allowed,
        dirty: false,
        revision: 0,
        #[cfg(debug_assertions)]
        open_time: Duration::ZERO,
        #[cfg(debug_assertions)]
        physical_memory_bytes: None,
        version: crate::domain::document::DocumentVersion {
            identity_primary: 0,
            identity_secondary: 0,
            length: 0,
            modified: std::time::SystemTime::UNIX_EPOCH,
        },
    });
    (directory, app)
}

fn search_interaction_frame(context: &egui::Context, app: &mut PrototypeApp, events: Vec<Event>) {
    let modifiers = events
        .iter()
        .find_map(|event| match event {
            Event::Key { modifiers, .. } => Some(*modifiers),
            _ => None,
        })
        .unwrap_or(Modifiers::NONE);
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 700.0))),
        events,
        modifiers,
        ..Default::default()
    };
    let _ = context.run_ui(input, |ui| app.toolbar(ui));
}

fn search_enter(shift: bool) -> Event {
    Event::Key {
        key: Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: if shift {
            Modifiers::SHIFT
        } else {
            Modifiers::NONE
        },
    }
}

#[test]
fn search_text_edit_enter_navigates_matches_without_restarting() {
    let (_directory, mut app) = search_interaction_app(3);
    let search = &mut app.documents[0].search;
    search.query = "needle".to_owned();
    search.generation = 7;
    search.completed_pages = 3;
    search.record_matches(0, vec![SearchMatch { quads: Vec::new() }; 2], 3);
    search.record_matches(2, vec![SearchMatch { quads: Vec::new() }], 3);
    let context = egui::Context::default();
    search_interaction_frame(&context, &mut app, Vec::new());
    context.memory_mut(|memory| memory.request_focus(search_query_id(1)));

    for expected in [
        SearchCursor {
            page_index: 0,
            match_index: 0,
        },
        SearchCursor {
            page_index: 0,
            match_index: 1,
        },
        SearchCursor {
            page_index: 2,
            match_index: 0,
        },
        SearchCursor {
            page_index: 0,
            match_index: 0,
        },
    ] {
        search_interaction_frame(&context, &mut app, vec![search_enter(false)]);
        assert_eq!(app.documents[0].search.selected, Some(expected));
        assert_eq!(app.documents[0].search.generation, 7);
        assert_eq!(app.documents[0].search.completed_pages, 3);
        assert!(context.memory(|memory| memory.has_focus(search_query_id(1))));
    }
    search_interaction_frame(&context, &mut app, vec![search_enter(true)]);
    assert_eq!(
        app.documents[0].search.selected,
        Some(SearchCursor {
            page_index: 2,
            match_index: 0
        })
    );
    app.documents[0].search.in_progress = true;
    app.documents[0].search.completed_pages = 1;
    app.documents[0].search.selected = None;
    search_interaction_frame(&context, &mut app, vec![search_enter(false)]);
    assert_eq!(
        app.documents[0].search.selected,
        Some(SearchCursor {
            page_index: 2,
            match_index: 0
        })
    );
    assert_eq!(app.documents[0].search.generation, 7);
}

#[test]
fn search_text_edit_enter_ignores_zero_matches_and_ime_confirmation() {
    let (_directory, mut app) = search_interaction_app(3);
    app.documents[0].search.query = "needle".to_owned();
    app.documents[0].search.completed_pages = 3;
    let context = egui::Context::default();
    search_interaction_frame(&context, &mut app, Vec::new());
    context.memory_mut(|memory| memory.request_focus(search_query_id(1)));
    search_interaction_frame(&context, &mut app, vec![search_enter(false)]);
    assert_eq!(app.documents[0].search.selected, None);
    assert_eq!(app.documents[0].search.completed_pages, 3);

    app.documents[0]
        .search
        .record_matches(0, vec![SearchMatch { quads: Vec::new() }], 3);
    search_interaction_frame(
        &context,
        &mut app,
        vec![Event::Ime(egui::ImeEvent::Preedit {
            text: "入力".to_owned(),
            active_range_chars: None,
        })],
    );
    app.documents[0]
        .search
        .record_matches(0, vec![SearchMatch { quads: Vec::new() }], 3);
    let generation = app.documents[0].search.generation;
    search_interaction_frame(&context, &mut app, vec![search_enter(false)]);
    assert_eq!(app.documents[0].search.selected, None);
    assert_eq!(app.documents[0].search.generation, generation);
    assert!(context.memory(|memory| memory.has_focus(search_query_id(1))));
    search_interaction_frame(
        &context,
        &mut app,
        vec![Event::Ime(egui::ImeEvent::Commit("入力".to_owned()))],
    );
    assert_eq!(app.documents[0].search.selected, None);

    let search = &mut app.documents[0].search;
    search.completed_pages = 3;
    search.in_progress = false;
    search.record_matches(0, vec![SearchMatch { quads: Vec::new() }; 2], 3);
    search_interaction_frame(
        &context,
        &mut app,
        vec![
            Event::Ime(egui::ImeEvent::Preedit {
                text: String::new(),
                active_range_chars: None,
            }),
            search_enter(false),
        ],
    );
    assert_eq!(
        app.documents[0].search.selected,
        Some(SearchCursor {
            page_index: 0,
            match_index: 0,
        })
    );
    search_interaction_frame(
        &context,
        &mut app,
        vec![
            Event::Ime(egui::ImeEvent::Commit(String::new())),
            search_enter(false),
        ],
    );
    assert_eq!(
        app.documents[0].search.selected,
        Some(SearchCursor {
            page_index: 0,
            match_index: 1,
        })
    );
}

#[test]
fn completed_search_survives_wheel_focus_and_repaint_but_partial_search_restarts() {
    for has_match in [false, true] {
        let (_directory, mut app) = search_interaction_app(3);
        let search = &mut app.documents[0].search;
        search.query = "needle".to_owned();
        search.generation = 7;
        search.completed_pages = 3;
        if has_match {
            search.record_matches(1, vec![SearchMatch { quads: Vec::new() }], 3);
            search.selected = Some(SearchCursor {
                page_index: 1,
                match_index: 0,
            });
        }
        let selected = search.selected;
        let context = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1200.0, 700.0));
        let mut pane = Rect::NOTHING;
        let _ = context.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                pane = app.central_panel(ui, None);
            },
        );
        let mut wheel = wheel_input(MouseWheelUnit::Line, Modifiers::NONE);
        wheel.screen_rect = Some(screen);
        wheel.events.insert(0, Event::PointerMoved(pane.center()));
        let _ = context.run_ui(wheel, |ui| {
            app.central_panel(ui, None);
        });
        search_interaction_frame(&context, &mut app, Vec::new());
        app.focus_side(SplitSide::First);
        assert_eq!(app.documents[0].search.generation, 7);
        assert_eq!(app.documents[0].search.completed_pages, 3);
        assert_eq!(app.documents[0].search.selected, selected);
        assert_eq!(app.documents[0].search.pages().is_empty(), !has_match);

        app.documents[0].search.completed_pages = 1;
        app.documents[0].search.in_progress = false;
        app.select_tab(0);
        assert_ne!(app.documents[0].search.generation, 7);
        assert_eq!(app.documents[0].search.completed_pages, 0);
        assert!(app.documents[0].search.pages().is_empty());
    }
}

#[test]
fn hidden_partial_search_restarts_on_reveal_and_split_focus_preserves_completed_results() {
    let (directory, mut app) = search_interaction_app(3);
    let other_path = directory.path().join("other.pdf");
    write_blank_pdf(&other_path);
    app.open_document_with_intent(other_path, OpenIntent::User)
        .unwrap();
    app.select_tab(0);
    let search = &mut app.documents[0].search;
    search.query = "needle".to_owned();
    search.generation = 7;
    search.completed_pages = 1;
    search.in_progress = true;
    app.select_tab(1);
    let canceled_generation = app.documents[0].search.generation;
    assert_ne!(canceled_generation, 7);
    assert!(!app.documents[0].search.in_progress);
    app.select_tab(0);
    assert_ne!(app.documents[0].search.generation, canceled_generation);
    assert!(app.documents[0].search.in_progress);

    let first_id = app.tabs.tabs()[0].id();
    let second_id = app.tabs.tabs()[1].id();
    assert!(app.tabs.create_split(
        first_id,
        second_id,
        crate::domain::tabs::SplitPlacement::Right,
    ));
    let first_side = if app.tabs.active_split().unwrap().tab(SplitSide::First) == first_id {
        SplitSide::First
    } else {
        SplitSide::Second
    };
    let other_side = if first_side == SplitSide::First {
        SplitSide::Second
    } else {
        SplitSide::First
    };
    app.select_tab(0);
    let search = &mut app.documents[0].search;
    search.generation = 20;
    search.completed_pages = 3;
    search.in_progress = false;
    app.focus_side(first_side);
    let sequence = app.documents[0].last_selected_sequence;
    app.focus_side(first_side);
    assert_eq!(app.documents[0].last_selected_sequence, sequence);
    app.focus_side(other_side);
    assert_eq!(app.active_index(), Some(1));
    app.focus_side(first_side);
    assert_eq!(app.active_index(), Some(0));
    assert_eq!(app.documents[0].search.generation, 20);
    assert_eq!(app.documents[0].search.completed_pages, 3);
    assert!(app.documents[0].search.pages().is_empty());
}

#[test]
fn nonactive_revision_change_invalidates_completed_search_before_reactivation() {
    let directory = tempfile::tempdir().unwrap();
    let paths = (0..2)
        .map(|index| {
            let path = directory
                .path()
                .join(format!("search-revision-{index}.pdf"));
            write_blank_pdf(&path);
            path
        })
        .collect::<Vec<_>>();
    let mut app = PrototypeApp::from_startup(
        paths,
        SessionStore::new(directory.path().join("session.json")),
    );
    finish_async_document_opens(&mut app);
    assert_eq!(app.active_index(), Some(1));
    let old_revision = app.documents[0].info.as_ref().unwrap().revision;
    let page_count = app.documents[0].info.as_ref().unwrap().page_bounds.len();
    let search = &mut app.documents[0].search;
    search.query = "needle".to_owned();
    search.generation = 7;
    search.completed_pages = page_count;
    search.record_matches(0, vec![SearchMatch { quads: Vec::new() }], 3);
    search.selected = Some(SearchCursor {
        page_index: 0,
        match_index: 0,
    });

    assert!(app.documents[0].send(DocumentCommand::Save));
    let context = egui::Context::default();
    let deadline = Instant::now() + Duration::from_secs(5);
    while app.documents[0].info.as_ref().unwrap().revision == old_revision
        && Instant::now() < deadline
    {
        app.receive_document_events(&context);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(app.documents[0].info.as_ref().unwrap().revision > old_revision);
    let search = &app.documents[0].search;
    assert_ne!(search.generation, 7);
    assert_eq!(search.completed_pages, 0);
    assert!(search.pages().is_empty());
    assert_eq!(search.selected, None);
    assert!(!search.in_progress);
    let canceled_generation = search.generation;

    app.select_tab(0);
    assert_ne!(app.documents[0].search.generation, canceled_generation);
    assert!(app.documents[0].search.in_progress);
    app.receive_search_page(
        0,
        SearchPageResult {
            page_index: 0,
            generation: 7,
            revision: old_revision,
            matches: vec![SearchMatch { quads: Vec::new() }],
            truncated: false,
        },
    );
    assert!(app.documents[0].search.pages().is_empty());
}

#[test]
fn search_clear_control_is_inside_field_and_rejects_late_results() {
    let (_directory, mut app) = search_interaction_app(3);
    let search = &mut app.documents[0].search;
    search.query = "needle".repeat(50);
    search.generation = 7;
    search.completed_pages = 3;
    search.in_progress = true;
    search.truncated = true;
    search.record_matches(0, vec![SearchMatch { quads: Vec::new() }], 3);
    search.selected = Some(SearchCursor {
        page_index: 0,
        match_index: 0,
    });
    let context = egui::Context::default();
    search_interaction_frame(&context, &mut app, Vec::new());
    let field = context.read_response(search_query_id(1)).unwrap().rect;
    let clear = context
        .read_response(Id::new(("search-clear", 1)))
        .unwrap()
        .rect;
    assert!(field.contains_rect(clear));

    let click = |app: &mut PrototypeApp, position| {
        for pressed in [true, false] {
            search_interaction_frame(
                &context,
                app,
                vec![
                    Event::PointerMoved(position),
                    Event::PointerButton {
                        pos: position,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
        }
    };
    let text_position = Pos2::new((field.left() + clear.left()) / 2.0, field.center().y);
    click(&mut app, text_position);
    assert!(context.memory(|memory| memory.has_focus(search_query_id(1))));
    click(&mut app, clear.center());
    let search = &app.documents[0].search;
    assert!(search.query.is_empty());
    assert!(search.pages().is_empty());
    assert_eq!(search.selected, None);
    assert_eq!(search.completed_pages, 0);
    assert!(!search.in_progress);
    assert!(!search.truncated);
    assert_ne!(search.generation, 7);
    let generation = search.generation;
    app.receive_search_page(
        0,
        SearchPageResult {
            page_index: 0,
            generation: 7,
            revision: 0,
            matches: vec![SearchMatch { quads: Vec::new() }],
            truncated: false,
        },
    );
    assert_eq!(app.documents[0].search.generation, generation);
    assert!(app.documents[0].search.pages().is_empty());
}

#[test]
fn thumbnail_failure_blocks_only_the_failed_request() {
    let failed_key = ThumbnailCacheKey::for_page(1, 2, 3);
    let other_key = ThumbnailCacheKey::for_page(1, 4, 3);
    let mut pending = HashSet::from([failed_key, other_key]);
    let mut failed = HashSet::new();

    mark_thumbnail_failed(&mut pending, &mut failed, failed_key);

    assert!(!pending.contains(&failed_key));
    assert!(pending.contains(&other_key));
    assert!(failed.contains(&failed_key));
}

#[test]
fn text_snapshot_result_requires_visible_current_page() {
    let key = TextSnapshotKey {
        page_index: 2,
        revision: 4,
    };
    let wanted = HashSet::from([key]);

    assert!(text_snapshot_result_is_current(
        true,
        key,
        Some(4),
        3,
        &wanted
    ));
    assert!(!text_snapshot_result_is_current(
        false,
        key,
        Some(4),
        3,
        &wanted
    ));
    assert!(!text_snapshot_result_is_current(
        true,
        key,
        Some(3),
        3,
        &wanted
    ));
    assert!(!text_snapshot_result_is_current(
        true,
        key,
        Some(4),
        2,
        &wanted
    ));
    assert!(!text_snapshot_result_is_current(
        true,
        key,
        Some(4),
        3,
        &HashSet::new()
    ));
}

#[test]
fn annotation_result_requires_visible_current_revision() {
    let request = AnnotationPageRequest {
        page_index: 2,
        expected_revision: 4,
    };
    let wanted = HashSet::from([request]);

    assert!(annotation_page_result_is_current(
        true,
        request,
        Some(4),
        &wanted
    ));
    assert!(!annotation_page_result_is_current(
        false,
        request,
        Some(4),
        &wanted
    ));
    assert!(!annotation_page_result_is_current(
        true,
        request,
        Some(3),
        &wanted
    ));
    assert!(!annotation_page_result_is_current(
        true,
        request,
        Some(4),
        &HashSet::new()
    ));
}

#[test]
fn text_snapshot_failure_is_cleared_after_page_leaves_visible_scope() {
    let failed_key = TextSnapshotKey {
        page_index: 2,
        revision: 4,
    };
    let next_key = TextSnapshotKey {
        page_index: 3,
        revision: 4,
    };
    let mut failed = HashSet::from([failed_key]);
    let mut error = Some("text snapshot: extraction failed".to_owned());
    let wanted = HashSet::from([next_key]);

    retain_visible_text_failures(&mut failed, &mut error, &wanted);

    assert!(failed.is_empty());
    assert!(error.is_none());
}

#[test]
fn clearing_text_snapshot_failures_preserves_unrelated_error() {
    let mut failed = HashSet::new();
    let mut error = Some("document save: permission denied".to_owned());

    retain_visible_text_failures(&mut failed, &mut error, &HashSet::new());

    assert_eq!(error.as_deref(), Some("document save: permission denied"));
}

#[test]
fn startup_restores_fifty_one_tabs_in_order_and_selects_saved_tab() {
    let directory = tempfile::tempdir().unwrap();
    let paths = (0..51)
        .map(|index| {
            let path = directory.path().join(format!("{index:02}.pdf"));
            write_blank_pdf(&path);
            std::fs::canonicalize(path).unwrap()
        })
        .collect::<Vec<_>>();
    let state = SessionState {
        tabs: paths
            .iter()
            .cloned()
            .map(|path| saved_tab(path, 0))
            .collect(),
        layout: single_pane_layout(51, 12),
        ..SessionState::default()
    };
    let session_path = directory.path().join("session.json");
    SessionStore::new(session_path.clone())
        .save(&state)
        .unwrap();

    let mut app = PrototypeApp::from_startup(Vec::new(), SessionStore::new(session_path));
    finish_async_session_restore(&mut app);

    let restored_paths = app
        .tabs
        .tabs()
        .iter()
        .map(|tab| tab.path().to_path_buf())
        .collect::<Vec<_>>();
    assert_eq!(restored_paths, paths);
    assert_eq!(app.active_index(), Some(12));
}

#[test]
fn startup_restores_shared_order_split_focus_direction_and_ratio() {
    let directory = tempfile::tempdir().unwrap();
    let paths = (0..4)
        .map(|index| {
            let path = directory.path().join(format!("split-{index}.pdf"));
            write_blank_pdf(&path);
            std::fs::canonicalize(path).unwrap()
        })
        .collect::<Vec<_>>();
    let layout = SessionLayout {
        entries: vec![
            SessionEntry::Single { tab_index: 2 },
            SessionEntry::Split {
                tab_indices: [0, 3],
                direction: SessionSplitDirection::Vertical,
                ratio: 0.35,
                focused_tab: 3,
            },
            SessionEntry::Single { tab_index: 1 },
        ],
        active_tab: Some(3),
    };
    let state = SessionState {
        tabs: paths
            .iter()
            .cloned()
            .map(|path| saved_tab(path, 0))
            .collect(),
        layout: layout.clone(),
        ..SessionState::default()
    };
    let session_path = directory.path().join("session.json");
    SessionStore::new(session_path.clone())
        .save(&state)
        .unwrap();

    let mut app = PrototypeApp::from_startup(Vec::new(), SessionStore::new(session_path));
    finish_async_session_restore(&mut app);

    assert_eq!(app.tabs.entries().len(), 3);
    assert_eq!(app.active_index(), Some(3));
    let group = app.tabs.active_split().unwrap();
    assert_eq!(group.direction(), SplitDirection::Vertical);
    assert_eq!(group.ratio(), 0.35);
    assert_eq!(app.current_session().layout, layout);
}

#[test]
fn startup_opens_explicit_pdf_without_restoring_when_session_restore_is_disabled() {
    let directory = tempfile::tempdir().unwrap();
    let saved = directory.path().join("saved.pdf");
    let explicit = directory.path().join("explicit.pdf");
    write_blank_pdf(&saved);
    write_blank_pdf(&explicit);
    let explicit = std::fs::canonicalize(explicit).unwrap();
    let state = SessionState {
        restore_enabled: false,
        tabs: vec![saved_tab(std::fs::canonicalize(saved).unwrap(), 0)],
        layout: single_pane_layout(1, 0),
        ..SessionState::default()
    };
    let session_path = directory.path().join("session.json");
    SessionStore::new(session_path.clone())
        .save(&state)
        .unwrap();

    let app = PrototypeApp::from_startup(vec![explicit.clone()], SessionStore::new(session_path));

    assert!(!app.restore_enabled);
    assert_eq!(app.documents.len(), 1);
    assert_eq!(app.tabs.tabs()[0].path(), explicit);
    assert!(app.session_restore_progress.is_none());
}

#[test]
fn failed_initial_restore_is_removed_and_remaining_tab_stays_selected() {
    let directory = tempfile::tempdir().unwrap();
    let inaccessible = directory.path().join("unreadable.pdf");
    std::fs::write(&inaccessible, b"not a PDF").unwrap();
    let valid = directory.path().join("valid.pdf");
    write_blank_pdf(&valid);
    let inaccessible = std::fs::canonicalize(inaccessible).unwrap();
    let valid = std::fs::canonicalize(valid).unwrap();
    let state = SessionState {
        tabs: vec![saved_tab(inaccessible, 0), saved_tab(valid.clone(), 0)],
        layout: single_pane_layout(2, 0),
        ..SessionState::default()
    };
    let session_path = directory.path().join("session.json");
    SessionStore::new(session_path.clone())
        .save(&state)
        .unwrap();

    let mut app = PrototypeApp::from_startup(Vec::new(), SessionStore::new(session_path));
    assert!(app.session_restore_progress.is_some());
    finish_async_session_restore(&mut app);

    assert_eq!(app.documents.len(), 1);
    assert_eq!(app.tabs.tabs()[0].path(), valid);
    assert_eq!(app.active_index(), Some(0));
}

#[test]
fn closing_restored_tab_consumes_pending_restore_result() {
    let directory = tempfile::tempdir().unwrap();
    let first = directory.path().join("first.pdf");
    let second = directory.path().join("second.pdf");
    write_blank_pdf(&first);
    write_blank_pdf(&second);
    let state = SessionState {
        tabs: vec![
            saved_tab(std::fs::canonicalize(first).unwrap(), 0),
            saved_tab(std::fs::canonicalize(second).unwrap(), 0),
        ],
        layout: single_pane_layout(2, 0),
        ..SessionState::default()
    };
    let session_path = directory.path().join("session.json");
    SessionStore::new(session_path.clone())
        .save(&state)
        .unwrap();

    let mut app = PrototypeApp::from_startup(Vec::new(), SessionStore::new(session_path));
    assert_eq!(
        app.session_restore_progress.as_ref().map(|p| p.pending),
        Some(2)
    );
    app.close_tab(0);

    assert_eq!(app.documents.len(), 1);
    assert_eq!(
        app.session_restore_progress.as_ref().map(|p| p.pending),
        Some(1)
    );
    finish_async_session_restore(&mut app);
}

#[test]
fn closed_tabs_reopen_in_lifo_order_with_saved_view_and_shortcut() {
    let directory = tempfile::tempdir().unwrap();
    let first = directory.path().join("first.pdf");
    let second = directory.path().join("second.pdf");
    write_blank_pdf(&first);
    write_blank_pdf(&second);
    let mut app = PrototypeApp::from_startup(
        vec![first.clone(), second.clone()],
        SessionStore::new(directory.path().join("session.json")),
    );
    finish_async_document_opens(&mut app);

    let first_view = SessionView {
        page_index: 0,
        page_x: 0.2,
        page_y: 0.7,
        display: SessionDisplayMode::SinglePage,
        zoom_mode: SessionZoomMode::Fixed,
        zoom: 1.5,
    };
    let second_view = SessionView {
        page_index: 0,
        page_x: 0.8,
        page_y: 0.3,
        display: SessionDisplayMode::Continuous,
        zoom_mode: SessionZoomMode::FitPage,
        zoom: 0.75,
    };
    app.documents[0].view = ViewState::from_session(first_view.clone());
    app.documents[1].view = ViewState::from_session(second_view.clone());
    app.close_tab(0);
    app.close_tab(0);

    let context = egui::Context::default();
    let _ = context.run_ui(ctrl_t_shortcut_input(), |ui| {
        app.handle_shortcuts(ui.ctx());
    });
    assert!(app.documents.is_empty());

    let _ = context.run_ui(reopen_tab_shortcut_input(), |ui| {
        app.handle_shortcuts(ui.ctx());
    });
    assert_eq!(
        app.tabs.tabs()[0].path(),
        std::fs::canonicalize(second).unwrap()
    );
    assert_eq!(app.documents[0].view.to_session(), second_view);
    assert!(!app.documents[0].restoring_from_session);
    assert!(app.session_restore_progress.is_none());

    let _ = context.run_ui(reopen_tab_shortcut_input(), |ui| {
        app.handle_shortcuts(ui.ctx());
    });
    assert_eq!(
        app.tabs.tabs()[1].path(),
        std::fs::canonicalize(first).unwrap()
    );
    assert_eq!(app.documents[1].view.to_session(), first_view);
    assert!(!app.documents[1].restoring_from_session);

    let _ = context.run_ui(reopen_tab_shortcut_input(), |ui| {
        app.handle_shortcuts(ui.ctx());
    });
    assert_eq!(app.documents.len(), 2);
}

#[test]
fn closed_tab_reopen_selects_existing_pdf_without_overwriting_its_view() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("existing.pdf");
    let other_path = directory.path().join("other.pdf");
    write_blank_pdf(&path);
    write_blank_pdf(&other_path);
    let mut app = PrototypeApp::from_startup(
        vec![path.clone(), other_path.clone()],
        SessionStore::new(directory.path().join("session.json")),
    );
    finish_async_document_opens(&mut app);
    let saved_view = SessionView {
        page_index: 0,
        page_x: 0.3,
        page_y: 0.6,
        display: SessionDisplayMode::SinglePage,
        zoom_mode: SessionZoomMode::FitWidth,
        zoom: 1.25,
    };
    let current_view = SessionView {
        page_index: 0,
        page_x: 0.8,
        page_y: 0.4,
        display: SessionDisplayMode::Continuous,
        zoom_mode: SessionZoomMode::Fixed,
        zoom: 1.75,
    };
    app.documents[0].view = ViewState::from_session(saved_view);
    app.select_tab(0);
    app.close_tab(0);
    app.open_document(path.clone());
    finish_async_document_opens(&mut app);
    assert_eq!(app.documents.len(), 2);
    app.documents[1].view = ViewState::from_session(current_view.clone());
    app.select_tab(0);

    let context = egui::Context::default();
    let _ = context.run_ui(reopen_tab_shortcut_input(), |ui| {
        app.handle_shortcuts(ui.ctx());
    });

    assert_eq!(app.documents.len(), 2);
    assert_eq!(
        app.tabs.tabs()[0].path(),
        std::fs::canonicalize(other_path).unwrap()
    );
    assert_eq!(app.active_index(), Some(1));
    assert_eq!(app.documents[1].view.to_session(), current_view);
    assert!(!app.documents[1].restoring_from_session);
}

#[test]
fn reopening_a_tab_is_blocked_during_a_pending_close_flow() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("pending-close.pdf");
    write_blank_pdf(&path);
    let mut app = PrototypeApp::from_startup(
        vec![path.clone()],
        SessionStore::new(directory.path().join("session.json")),
    );
    finish_async_document_open(&mut app);
    app.close_tab(0);
    app.close_all_pending = true;

    app.restore_closed_tab();

    assert!(app.documents.is_empty());
    app.close_all_pending = false;
    app.restore_closed_tab();
    assert_eq!(app.documents.len(), 1);
    assert_eq!(
        app.tabs.tabs()[0].path(),
        std::fs::canonicalize(path).unwrap()
    );
}

#[test]
fn close_all_tabs_records_user_closed_tabs_for_reopening() {
    let directory = tempfile::tempdir().unwrap();
    let first = directory.path().join("first.pdf");
    let second = directory.path().join("second.pdf");
    write_blank_pdf(&first);
    write_blank_pdf(&second);
    let mut app = PrototypeApp::from_startup(
        vec![first.clone(), second],
        SessionStore::new(directory.path().join("session.json")),
    );
    finish_async_document_opens(&mut app);
    let first_view = SessionView {
        page_index: 0,
        page_x: 0.25,
        page_y: 0.75,
        display: SessionDisplayMode::Continuous,
        zoom_mode: SessionZoomMode::FitWidth,
        zoom: 1.0,
    };
    app.documents[0].view = ViewState::from_session(first_view.clone());
    app.request_close_all();
    assert!(app.documents.is_empty());

    let context = egui::Context::default();
    let _ = context.run_ui(reopen_tab_shortcut_input(), |ui| {
        app.handle_shortcuts(ui.ctx());
    });

    assert_eq!(app.documents.len(), 1);
    assert_eq!(
        app.tabs.tabs()[0].path(),
        std::fs::canonicalize(first).unwrap()
    );
    assert_eq!(app.documents[0].view.to_session(), first_view);
}

#[test]
fn internal_tab_removal_does_not_add_a_reopenable_tab() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("internal-removal.pdf");
    write_blank_pdf(&path);
    let mut app = PrototypeApp::from_startup(
        vec![path],
        SessionStore::new(directory.path().join("session.json")),
    );
    assert!(app.remove_tab_now(0));

    let context = egui::Context::default();
    let _ = context.run_ui(reopen_tab_shortcut_input(), |ui| {
        app.handle_shortcuts(ui.ctx());
    });

    assert!(app.documents.is_empty());
}

#[test]
fn failed_closed_tab_reopen_reports_an_open_error_and_consumes_history() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("missing-then-restored.pdf");
    write_blank_pdf(&path);
    let mut app = PrototypeApp::from_startup(
        vec![path.clone()],
        SessionStore::new(directory.path().join("session.json")),
    );
    finish_async_document_open(&mut app);
    app.close_tab(0);
    std::fs::remove_file(&path).unwrap();

    let context = egui::Context::default();
    let _ = context.run_ui(reopen_tab_shortcut_input(), |ui| {
        app.handle_shortcuts(ui.ctx());
    });
    assert!(app.error.is_some());
    assert!(app.documents.is_empty());

    write_blank_pdf(&path);
    let _ = context.run_ui(reopen_tab_shortcut_input(), |ui| {
        app.handle_shortcuts(ui.ctx());
    });
    assert!(app.documents.is_empty());
}

#[test]
fn window_close_waits_for_pending_session_restore_before_saving() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("restore.pdf");
    write_blank_pdf(&path);
    let state = SessionState {
        restore_enabled: true,
        tabs: vec![saved_tab(std::fs::canonicalize(path).unwrap(), 0)],
        layout: single_pane_layout(1, 0),
        ..SessionState::default()
    };
    let session_path = directory.path().join("session.json");
    SessionStore::new(session_path.clone())
        .save(&state)
        .unwrap();

    let mut app = PrototypeApp::from_startup(Vec::new(), SessionStore::new(session_path.clone()));
    assert!(app.session_restore_progress.is_some());
    app.restore_enabled = false;
    app.window_close_pending = true;
    app.prompt_next_window_document(&egui::Context::default());

    let saved = SessionStore::new(session_path).load().unwrap().unwrap();
    assert!(saved.restore_enabled);
    assert!(app.window_close_pending);
    assert!(!app.allow_window_close);
    finish_async_session_restore(&mut app);
}

#[test]
fn startup_selects_explicit_pdf_already_restored_without_duplicate_tab() {
    let directory = tempfile::tempdir().unwrap();
    let saved = directory.path().join("saved.pdf");
    write_blank_pdf(&saved);
    let saved = std::fs::canonicalize(saved).unwrap();
    let state = SessionState {
        tabs: vec![saved_tab(saved.clone(), 0)],
        layout: single_pane_layout(1, 0),
        ..SessionState::default()
    };
    let session_path = directory.path().join("session.json");
    SessionStore::new(session_path.clone())
        .save(&state)
        .unwrap();

    let mut app = PrototypeApp::from_startup(vec![saved], SessionStore::new(session_path));

    assert_eq!(app.documents.len(), 1);
    assert_eq!(app.tabs.tabs().len(), 1);
    assert_eq!(app.active_index(), Some(0));
    assert!(app.session_restore_progress.is_some());
    finish_async_session_restore(&mut app);
}

#[test]
fn startup_opens_multiple_explicit_pdfs_after_restoring_saved_session_in_order() {
    let directory = tempfile::tempdir().unwrap();
    let saved = directory.path().join("saved.pdf");
    let first = directory.path().join("first.pdf");
    let second = directory.path().join("second.pdf");
    write_blank_pdf(&saved);
    write_blank_pdf(&first);
    write_blank_pdf(&second);
    let saved = std::fs::canonicalize(saved).unwrap();
    let first = std::fs::canonicalize(first).unwrap();
    let second = std::fs::canonicalize(second).unwrap();
    let state = SessionState {
        tabs: vec![saved_tab(saved.clone(), 0)],
        layout: single_pane_layout(1, 0),
        ..SessionState::default()
    };
    let session_path = directory.path().join("session.json");
    SessionStore::new(session_path.clone())
        .save(&state)
        .unwrap();

    let mut app = PrototypeApp::from_startup(
        vec![first.clone(), second.clone()],
        SessionStore::new(session_path),
    );

    let paths = app
        .tabs
        .tabs()
        .iter()
        .map(|tab| tab.path().to_path_buf())
        .collect::<Vec<_>>();
    assert_eq!(paths, vec![saved, first, second]);
    assert_eq!(app.active_index(), Some(2));
    assert!(app.session_restore_progress.is_some());
    finish_async_session_restore(&mut app);
    assert!(app.session_restore_progress.is_none());
}

#[test]
fn startup_pdf_is_added_without_changing_restored_split_layout() {
    let directory = tempfile::tempdir().unwrap();
    let paths = (0..4)
        .map(|index| {
            let path = directory.path().join(format!("split-startup-{index}.pdf"));
            write_blank_pdf(&path);
            std::fs::canonicalize(path).unwrap()
        })
        .collect::<Vec<_>>();
    let explicit = directory.path().join("explicit.pdf");
    write_blank_pdf(&explicit);
    let explicit = std::fs::canonicalize(explicit).unwrap();
    let layout = SessionLayout {
        entries: vec![
            SessionEntry::Single { tab_index: 2 },
            SessionEntry::Split {
                tab_indices: [0, 3],
                direction: SessionSplitDirection::Vertical,
                ratio: 0.35,
                focused_tab: 3,
            },
            SessionEntry::Single { tab_index: 1 },
        ],
        active_tab: Some(3),
    };
    let state = SessionState {
        tabs: paths
            .iter()
            .cloned()
            .map(|path| saved_tab(path, 0))
            .collect(),
        layout: layout.clone(),
        ..SessionState::default()
    };
    let session_path = directory.path().join("session.json");
    SessionStore::new(session_path.clone())
        .save(&state)
        .unwrap();

    let mut app = PrototypeApp::from_startup(vec![explicit], SessionStore::new(session_path));

    let mut expected_layout = layout;
    expected_layout
        .entries
        .insert(2, SessionEntry::Single { tab_index: 4 });
    expected_layout.active_tab = Some(4);
    assert_eq!(app.current_session().layout, expected_layout);
    finish_async_session_restore(&mut app);
}

#[test]
fn explicit_cli_pdf_restores_and_captures_recent_annotation_colors() {
    let directory = tempfile::tempdir().unwrap();
    let explicit = directory.path().join("explicit.pdf");
    write_blank_pdf(&explicit);
    let explicit = std::fs::canonicalize(explicit).unwrap();
    let state = SessionState {
        recent_annotation_colors: vec![[12, 34, 56], [90, 80, 70]],
        ..SessionState::default()
    };
    let session_path = directory.path().join("session.json");
    SessionStore::new(session_path.clone())
        .save(&state)
        .unwrap();

    let app = PrototypeApp::from_startup(vec![explicit], SessionStore::new(session_path));

    assert_eq!(app.recent_annotation_colors, state.recent_annotation_colors);
    assert_eq!(
        app.current_session().recent_annotation_colors,
        state.recent_annotation_colors
    );
}

#[test]
fn startup_applies_loaded_wheel_speed_and_ui_changes_apply_and_persist_immediately() {
    use crate::domain::settings::AppSettings;
    use crate::persistence::settings_store::SettingsStore;

    let directory = tempfile::tempdir().unwrap();
    let session_path = directory.path().join("session.json");
    let settings_path = directory.path().join("settings.json");
    SettingsStore::new(settings_path.clone())
        .save(&AppSettings {
            wheel_scroll_speed: 50,
            ..AppSettings::default()
        })
        .unwrap();

    let context = egui::Context::default();
    let context_default_speed =
        context.memory(|memory| memory.options.input_options.line_scroll_speed);
    let creation_context = eframe::CreationContext::_new_kittest(context.clone());
    let mut app = PrototypeApp::new(
        &creation_context,
        Vec::new(),
        SessionStore::new(session_path),
        crossbeam_channel::never(),
    );

    let initial_speed = context.memory(|memory| memory.options.input_options.line_scroll_speed);
    if cfg!(windows) {
        assert!(initial_speed.is_finite());
        assert!(initial_speed > 0.0);
    } else {
        assert_eq!(initial_speed, context_default_speed * 0.5);
    }

    app.set_wheel_scroll_speed(&context, 200);
    let updated_speed = context.memory(|memory| memory.options.input_options.line_scroll_speed);
    if cfg!(windows) {
        assert_eq!(updated_speed, initial_speed * 4.0);
    } else {
        assert_eq!(updated_speed, context_default_speed * 2.0);
    }
    assert_eq!(
        SettingsStore::new(settings_path)
            .load()
            .unwrap()
            .wheel_scroll_speed,
        200
    );
}

#[test]
fn settings_updates_persist_immediately_without_overwriting_other_values() {
    use crate::domain::settings::{AppSettings, DefaultDisplayMode, DefaultZoomMode};
    use crate::persistence::settings_store::SettingsStore;

    let (directory, context, mut app) = app_with_wheel_speed(100);
    let store = SettingsStore::new(directory.path().join("settings.json"));
    let mut expected = AppSettings::default();

    app.set_default_display_mode(DefaultDisplayMode::SinglePage);
    expected.default_display_mode = DefaultDisplayMode::SinglePage;
    assert_eq!(store.load().unwrap(), expected);

    app.set_default_zoom_mode(DefaultZoomMode::FitPage);
    expected.default_zoom_mode = DefaultZoomMode::FitPage;
    assert_eq!(store.load().unwrap(), expected);

    app.set_wheel_scroll_speed(&context, 175);
    expected.wheel_scroll_speed = 175;
    assert_eq!(app.settings, expected);
    assert_eq!(store.load().unwrap(), expected);
}

#[test]
fn display_defaults_apply_to_each_new_document_without_changing_existing_tabs() {
    use crate::domain::settings::{DefaultDisplayMode, DefaultZoomMode};

    let (directory, _context, mut app) = app_with_wheel_speed(100);
    let first_path = directory.path().join("first.pdf");
    let second_path = directory.path().join("second.pdf");
    write_blank_pdf(&first_path);
    write_blank_pdf(&second_path);

    app.set_default_display_mode(DefaultDisplayMode::SinglePage);
    app.set_default_zoom_mode(DefaultZoomMode::FitPage);
    app.open_document(first_path);
    finish_async_document_open(&mut app);

    let first_view = &app.documents[0].view;
    assert_eq!(first_view.display_mode, DisplayMode::SinglePage);
    assert_eq!(first_view.zoom_mode, ZoomMode::FitPage);
    assert_eq!(first_view.scroll_to_page, None);

    app.set_default_display_mode(DefaultDisplayMode::Continuous);
    app.set_default_zoom_mode(DefaultZoomMode::FitWidth);

    let first_view = &app.documents[0].view;
    assert_eq!(first_view.display_mode, DisplayMode::SinglePage);
    assert_eq!(first_view.zoom_mode, ZoomMode::FitPage);

    app.open_document(second_path);
    finish_async_document_opens(&mut app);

    let second_view = &app.documents[1].view;
    assert_eq!(second_view.display_mode, DisplayMode::Continuous);
    assert_eq!(second_view.zoom_mode, ZoomMode::FitWidth);
    assert_eq!(second_view.scroll_to_page, Some(0));
}

#[test]
fn restored_and_reopened_documents_use_saved_views_over_display_defaults() {
    use crate::domain::settings::{DefaultDisplayMode, DefaultZoomMode};

    let (directory, _context, mut app) = app_with_wheel_speed(100);
    app.set_default_display_mode(DefaultDisplayMode::SinglePage);
    app.set_default_zoom_mode(DefaultZoomMode::FitPage);

    let view = SessionView {
        page_index: 0,
        page_x: 0.3,
        page_y: 0.6,
        display: SessionDisplayMode::Continuous,
        zoom_mode: SessionZoomMode::Fixed,
        zoom: 1.25,
    };
    let restored_path = directory.path().join("restored.pdf");
    write_blank_pdf(&restored_path);
    let canonical_restored = std::fs::canonicalize(&restored_path).unwrap();
    app.restore_session(SessionState {
        tabs: vec![SessionTab {
            path: canonical_restored,
            view: view.clone(),
        }],
        layout: SessionLayout {
            entries: vec![SessionEntry::Single { tab_index: 0 }],
            active_tab: Some(0),
        },
        ..SessionState::default()
    });

    let reopened_path = directory.path().join("reopened.pdf");
    write_blank_pdf(&reopened_path);
    assert!(
        app.open_document_with_intent(reopened_path, OpenIntent::Reopened { view: view.clone() })
            .is_some()
    );
    finish_async_document_opens(&mut app);

    assert_eq!(app.documents.len(), 2);
    for document in &app.documents {
        assert_eq!(document.view.to_session(), view);
    }
}

fn app_with_wheel_speed(percent: u16) -> (tempfile::TempDir, egui::Context, PrototypeApp) {
    use crate::domain::settings::AppSettings;
    use crate::persistence::settings_store::SettingsStore;

    let directory = tempfile::tempdir().unwrap();
    SettingsStore::new(directory.path().join("settings.json"))
        .save(&AppSettings {
            wheel_scroll_speed: percent,
            ..AppSettings::default()
        })
        .unwrap();
    let context = egui::Context::default();
    let creation_context = eframe::CreationContext::_new_kittest(context.clone());
    let app = PrototypeApp::new(
        &creation_context,
        Vec::new(),
        SessionStore::new(directory.path().join("session.json")),
        crossbeam_channel::never(),
    );
    (directory, context, app)
}

fn wheel_input(unit: MouseWheelUnit, modifiers: Modifiers) -> egui::RawInput {
    wheel_input_with_delta(unit, Vec2::new(0.0, -1.0), modifiers)
}

fn wheel_input_with_delta(
    unit: MouseWheelUnit,
    delta: Vec2,
    modifiers: Modifiers,
) -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0))),
        events: vec![Event::MouseWheel {
            unit,
            delta,
            phase: TouchPhase::Move,
            modifiers,
        }],
        ..Default::default()
    }
}

fn observed_scroll_delta(percent: u16, unit: MouseWheelUnit, modifiers: Modifiers) -> Vec2 {
    let (_directory, context, _app) = app_with_wheel_speed(percent);
    let mut observed = Vec2::ZERO;
    let _output = context.run_ui(wheel_input(unit, modifiers), |ui| {
        observed = ui.input(|input| input.smooth_scroll_delta());
    });
    observed
}

#[test]
fn wheel_speed_changes_normal_line_scroll_without_changing_point_input() {
    let line_deltas = [25, 100, 300]
        .map(|percent| observed_scroll_delta(percent, MouseWheelUnit::Line, Modifiers::NONE));
    let point_deltas = [25, 100, 300]
        .map(|percent| observed_scroll_delta(percent, MouseWheelUnit::Point, Modifiers::NONE));

    assert!(line_deltas[0].y.abs() < line_deltas[1].y.abs());
    assert!(line_deltas[1].y.abs() < line_deltas[2].y.abs());
    assert!((line_deltas[2].y / line_deltas[0].y - 12.0).abs() < 1e-5);
    assert_eq!(point_deltas[0], point_deltas[1]);
    assert_eq!(point_deltas[1], point_deltas[2]);
}

fn app_with_wheel_speed_and_pdf(percent: u16) -> (tempfile::TempDir, egui::Context, PrototypeApp) {
    use crate::domain::settings::AppSettings;
    use crate::persistence::settings_store::SettingsStore;

    let directory = tempfile::tempdir().unwrap();
    let pdf_path = directory.path().join("zoom.pdf");
    write_blank_pdf(&pdf_path);
    SettingsStore::new(directory.path().join("settings.json"))
        .save(&AppSettings {
            wheel_scroll_speed: percent,
            ..AppSettings::default()
        })
        .unwrap();
    let context = egui::Context::default();
    let creation_context = eframe::CreationContext::_new_kittest(context.clone());
    let mut app = PrototypeApp::new(
        &creation_context,
        vec![pdf_path],
        SessionStore::new(directory.path().join("session.json")),
        crossbeam_channel::never(),
    );
    finish_async_document_open(&mut app);
    app.documents[0].view.zoom_mode = ZoomMode::Fixed;
    app.documents[0].view.zoom = 1.0;
    (directory, context, app)
}

fn native_ctrl_line_zoom_delta() -> f32 {
    let context = egui::Context::default();
    let mut observed = 1.0;
    let _output = context.run_ui(
        wheel_input(MouseWheelUnit::Line, Modifiers::COMMAND),
        |ui| {
            observed = ui.input(|input| input.zoom_delta());
        },
    );
    observed
}

fn native_ctrl_line_zoom_factors() -> Vec<f32> {
    let context = egui::Context::default();
    let mut observed = Vec::new();
    for input in [
        wheel_input(MouseWheelUnit::Line, Modifiers::COMMAND),
        egui::RawInput::default(),
        egui::RawInput::default(),
        egui::RawInput::default(),
        egui::RawInput::default(),
    ] {
        let _ = context.run_ui(input, |ui| {
            observed.push(ui.input(|input| input.zoom_delta()));
        });
    }
    observed
}

fn observed_ctrl_line_zoom_factors(percent: u16) -> Vec<f32> {
    let (_directory, context, mut app) = app_with_wheel_speed_and_pdf(percent);
    let mut observed = Vec::new();
    for input in [
        wheel_input(MouseWheelUnit::Line, Modifiers::COMMAND),
        egui::RawInput::default(),
        egui::RawInput::default(),
        egui::RawInput::default(),
        egui::RawInput::default(),
    ] {
        observed.push(observe_app_zoom_factor(&context, &mut app, input));
    }
    observed
}

fn observed_ctrl_line_zoom_factor(percent: u16) -> f32 {
    observed_ctrl_line_zoom_factors(percent)[0]
}

fn observe_app_zoom_factor(
    context: &egui::Context,
    app: &mut PrototypeApp,
    input: egui::RawInput,
) -> f32 {
    let before = app.documents[0].view.zoom;
    let _output = context.run_ui(input, |ui| {
        let tab_bar = app.tab_bar(ui);
        app.central_panel(ui, tab_bar.as_ref());
    });
    app.documents[0].view.zoom / before
}

#[test]
fn ctrl_line_zoom_stays_at_native_baseline_for_all_wheel_speed_settings() {
    let native = native_ctrl_line_zoom_delta();

    for percent in [25, 100, 300] {
        let observed = observed_ctrl_line_zoom_factor(percent);
        assert!(
            (observed - native).abs() < 1e-6,
            "{percent}% changed Ctrl+Line zoom from {native} to {observed}"
        );
    }
}

#[test]
fn settings_save_failure_does_not_skip_writable_session_save() {
    use crate::persistence::settings_store::SettingsStore;

    let directory = tempfile::tempdir().unwrap();
    let session_path = directory.path().join("session.json");
    let mut app = PrototypeApp::from_startup(Vec::new(), SessionStore::new(session_path.clone()));
    let blocked_settings_path = directory.path().join("settings-target");
    std::fs::create_dir(&blocked_settings_path).unwrap();
    app.settings_store = SettingsStore::new(blocked_settings_path);

    app.finalize_session_and_close(&egui::Context::default());

    assert!(SessionStore::new(session_path).load().unwrap().is_some());
    assert!(
        app.session_close_failure
            .as_deref()
            .is_some_and(|message| message.contains("設定を保存できませんでした"))
    );
}

fn pointer_moved_input() -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0))),
        events: vec![Event::PointerMoved(Pos2::new(400.0, 300.0))],
        ..Default::default()
    }
}

fn touch_input(events: Vec<Event>) -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0))),
        events,
        ..Default::default()
    }
}

fn touch_event(id: u64, phase: TouchPhase, pos: Pos2) -> Event {
    Event::Touch {
        device_id: egui::TouchDeviceId(1),
        id: egui::TouchId(id),
        phase,
        pos,
        force: None,
    }
}

fn observed_pinch_after_ctrl_line_residual(percent: u16) -> f32 {
    let (_directory, context, mut app) = app_with_wheel_speed_and_pdf(percent);
    observe_app_zoom_factor(&context, &mut app, pointer_moved_input());
    observe_app_zoom_factor(
        &context,
        &mut app,
        touch_input(vec![
            touch_event(1, TouchPhase::Start, Pos2::new(300.0, 300.0)),
            touch_event(2, TouchPhase::Start, Pos2::new(500.0, 300.0)),
        ]),
    );

    observe_app_zoom_factor(
        &context,
        &mut app,
        wheel_input(MouseWheelUnit::Line, Modifiers::COMMAND),
    );
    observe_app_zoom_factor(
        &context,
        &mut app,
        touch_input(vec![
            touch_event(1, TouchPhase::Move, Pos2::new(280.0, 300.0)),
            touch_event(2, TouchPhase::Move, Pos2::new(520.0, 300.0)),
        ]),
    )
}

#[test]
fn ctrl_line_residual_frames_keep_native_zoom_baseline() {
    let native = native_ctrl_line_zoom_factors();

    for percent in [25, 100, 300] {
        let observed = observed_ctrl_line_zoom_factors(percent);

        assert!(
            observed
                .iter()
                .zip(&native)
                .all(|(factor, native)| (factor - native).abs() < 1e-6),
            "{percent}% changed a Ctrl+Line residual zoom frame: {observed:?}, native {native:?}"
        );
    }
}

#[test]
fn non_line_zoom_sources_stop_line_correction_at_the_source_boundary() {
    let transitions = [
        (
            "Ctrl+Point",
            wheel_input_with_delta(
                MouseWheelUnit::Point,
                Vec2::new(0.0, -1.0),
                Modifiers::COMMAND,
            )
            .events,
        ),
        (
            "Page",
            wheel_input_with_delta(
                MouseWheelUnit::Page,
                Vec2::new(0.0, -0.01),
                Modifiers::COMMAND,
            )
            .events,
        ),
        ("Event::Zoom", vec![Event::Zoom(1.2)]),
    ];

    for (name, events) in transitions {
        let (_directory, context, mut app) = app_with_wheel_speed(25);
        let configured_line_scroll_speed =
            context.memory(|memory| memory.options.input_options.line_scroll_speed);
        let raw_zoom_delta = 0.8125;
        app.ctrl_line_zoom_correction_active = true;

        let observed = app.correct_ctrl_line_zoom_delta(
            &events,
            raw_zoom_delta,
            false,
            Modifiers::COMMAND,
            configured_line_scroll_speed,
        );

        assert_eq!(observed, raw_zoom_delta, "{name} was transformed");
        assert!(!app.ctrl_line_zoom_correction_active);
    }
}

#[test]
fn multi_touch_source_clears_line_correction_state() {
    let (_directory, context, mut app) = app_with_wheel_speed(25);
    let configured_line_scroll_speed =
        context.memory(|memory| memory.options.input_options.line_scroll_speed);
    let raw_zoom_delta = 1.2;
    app.ctrl_line_zoom_correction_active = true;

    let observed = app.correct_ctrl_line_zoom_delta(
        &[],
        raw_zoom_delta,
        true,
        Modifiers::COMMAND,
        configured_line_scroll_speed,
    );

    assert_eq!(observed, raw_zoom_delta);
    assert!(!app.ctrl_line_zoom_correction_active);
}

#[test]
fn multi_touch_pinch_during_ctrl_line_residual_is_wheel_speed_independent() {
    let observed = [25, 100, 300].map(observed_pinch_after_ctrl_line_residual);

    assert!(
        observed[1..]
            .iter()
            .all(|factor| (factor - observed[0]).abs() < 1e-6),
        "pinch changed with wheel speed: {observed:?}"
    );
    assert!((observed[0] - 1.2).abs() < 1e-6);
}

#[cfg(debug_assertions)]
#[test]
fn diagnostics_waits_for_first_manual_open_before_warmup() {
    use crate::app::diagnostics::DiagnosticsPhase;

    let directory = tempfile::tempdir().unwrap();
    let mut app = PrototypeApp::from_startup(
        Vec::new(),
        SessionStore::new(directory.path().join("session.json")),
    );

    assert_eq!(app.diagnostics.phase(), DiagnosticsPhase::Startup);
    app.sample_diagnostics();
    assert_eq!(app.diagnostics.phase(), DiagnosticsPhase::Startup);
}

#[cfg(debug_assertions)]
#[test]
fn diagnostics_waits_for_visible_render_after_annotation_failure() {
    use crate::app::diagnostics::DiagnosticsPhase;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("annotation-failure.pdf");
    write_blank_pdf(&path);
    let mut app = PrototypeApp::from_startup(
        vec![path],
        SessionStore::new(directory.path().join("session.json")),
    );
    finish_async_document_open(&mut app);
    let _visible_request = pending_visible_tile_request(&mut app);

    let revision = app.documents[0].info.as_ref().unwrap().revision;
    let request = AnnotationPageRequest {
        page_index: app.documents[0].info.as_ref().unwrap().page_bounds.len(),
        expected_revision: revision,
    };
    app.documents[0].wanted_annotation_pages.insert(request);
    app.documents[0].pending_annotation_pages.insert(request);
    assert!(app.documents[0].send(DocumentCommand::LoadAnnotations(request)));

    // 実際のワーカーから届いた AnnotationsFailed がタブの汎用 error を設定しても、
    // 可視タイルが保留中である間は表示安定点にしてはならない。
    receive_until_document_error(&mut app);
    assert!(
        app.documents[0]
            .error
            .as_deref()
            .is_some_and(|error| error.contains("注釈情報を読み取れませんでした"))
    );
    app.sample_diagnostics();

    assert_eq!(app.diagnostics.phase(), DiagnosticsPhase::Startup);
}

#[cfg(debug_assertions)]
#[test]
fn diagnostics_records_unavailable_and_continues_after_visible_render_failure() {
    use crate::app::diagnostics::DiagnosticsPhase;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("render-failure.pdf");
    write_blank_pdf(&path);
    let mut app = PrototypeApp::from_startup(
        vec![path],
        SessionStore::new(directory.path().join("session.json")),
    );
    finish_async_document_open(&mut app);

    let mut request = pending_visible_tile_request(&mut app);
    request.page_index = app.documents[0].info.as_ref().unwrap().page_bounds.len();
    let old_key = app.documents[0]
        .visible_tiles
        .iter()
        .next()
        .copied()
        .unwrap();
    let tab = &mut app.documents[0];
    let new_key = TileCacheKey::from_request(tab.document_id, &request);
    tab.wanted_tiles.remove(&old_key);
    tab.visible_tiles.remove(&old_key);
    tab.pending_tiles.remove(&old_key);
    tab.wanted_tiles.insert(new_key);
    tab.visible_tiles.insert(new_key);
    tab.pending_tiles.insert(new_key, request);
    assert!(tab.send(DocumentCommand::RenderTile(request)));

    // 不正なページ要求を実際のワーカーへ送り、render 失敗イベントを受け取る。
    receive_until_document_error(&mut app);
    assert!(
        app.documents[0]
            .error
            .as_deref()
            .is_some_and(|error| error.contains("ページを表示できませんでした"))
    );
    app.sample_diagnostics();

    assert_eq!(app.diagnostics.phase(), DiagnosticsPhase::Warmup);
    let log = diagnostics_file_contents(&directory);
    assert!(
        log.lines()
            .any(|line| { line.split('\t').nth(2) == Some("display_unavailable") })
    );
    assert!(
        !log.lines()
            .any(|line| line.split('\t').nth(2) == Some("display_stable"))
    );
}

#[cfg(debug_assertions)]
#[test]
fn diagnostics_keeps_visible_render_failure_when_two_results_are_drained_together() {
    use crate::app::diagnostics::{DiagnosticsPhase, DisplayRenderState};

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("two-tile-render-failure.pdf");
    write_blank_pdf(&path);
    let mut app = PrototypeApp::from_startup(
        vec![path],
        SessionStore::new(directory.path().join("session.json")),
    );
    finish_async_document_open(&mut app);
    let context = egui::Context::default();
    // Opened後に非同期で要求されるoutlineを先に完了させ、event数での待機をrender結果に限定する。
    let outline_deadline = std::time::Instant::now() + Duration::from_secs(5);
    while app.documents[0].outline_in_flight && std::time::Instant::now() < outline_deadline {
        app.receive_document_events(&context);
        if app.documents[0].outline_in_flight {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    assert!(!app.documents[0].outline_in_flight);
    assert!(app.documents[0].outline.is_some());
    let baseline = app.documents[0]
        .service
        .as_ref()
        .unwrap()
        .diagnostics_snapshot()
        .event;
    let generation = app.documents[0].view.generation;
    let bounds = app.documents[0].info.as_ref().unwrap().page_bounds[0];
    let spec = TileSpec {
        pixel_x: 0,
        pixel_y: 0,
        pixel_width: (bounds.x1 - bounds.x0).round() as u32,
        pixel_height: (bounds.y1 - bounds.y0).round() as u32,
    };
    let failed_request = diagnostics_tile_request(
        &app,
        app.documents[0].info.as_ref().unwrap().page_bounds.len(),
        spec,
        RenderPriority::Visible,
        generation,
    );
    let successful_request =
        diagnostics_tile_request(&app, 0, spec, RenderPriority::Visible, generation);
    let failed_key = install_pending_tile(&mut app, failed_request, true);
    let successful_key = install_pending_tile(&mut app, successful_request, true);
    assert_ne!(failed_key, successful_key);
    assert!(app.documents[0].send(DocumentCommand::RenderTile(failed_request)));
    assert!(app.documents[0].send(DocumentCommand::RenderTile(successful_request)));

    wait_for_worker_events(&app, baseline, 2);
    // 失敗→成功を同じイベント drain で処理しても、失敗状態を成功で上書きしない。
    app.receive_document_events(&context);

    assert!(app.documents[0].tiles.contains_key(&successful_key));
    assert!(app.documents[0].pending_tiles.is_empty());
    assert_eq!(
        app.documents[0].initial_display_render,
        DisplayRenderState::Failed
    );
    app.sample_diagnostics();
    assert_eq!(app.diagnostics.phase(), DiagnosticsPhase::Warmup);
    let log = diagnostics_file_contents(&directory);
    assert!(
        log.lines()
            .any(|line| { line.split('\t').nth(2) == Some("display_unavailable") })
    );
    assert!(
        !log.lines()
            .any(|line| line.split('\t').nth(2) == Some("display_stable"))
    );
}

#[cfg(debug_assertions)]
#[test]
fn diagnostics_ignores_stale_prefetch_failure_for_a_current_visible_request() {
    use crate::app::diagnostics::{DiagnosticsPhase, DisplayRenderState};

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("stale-prefetch-failure.pdf");
    write_blank_pdf(&path);
    let mut app = PrototypeApp::from_startup(
        vec![path],
        SessionStore::new(directory.path().join("session.json")),
    );
    finish_async_document_open(&mut app);
    let context = egui::Context::default();
    // Opened後に非同期で要求されるoutlineを先に完了させ、event数での待機をrender結果に限定する。
    let outline_deadline = std::time::Instant::now() + Duration::from_secs(5);
    while app.documents[0].outline_in_flight && std::time::Instant::now() < outline_deadline {
        app.receive_document_events(&context);
        if app.documents[0].outline_in_flight {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    assert!(!app.documents[0].outline_in_flight);
    assert!(app.documents[0].outline.is_some());
    let baseline = app.documents[0]
        .service
        .as_ref()
        .unwrap()
        .diagnostics_snapshot()
        .event;
    let generation = app.documents[0].view.generation;
    let bounds = app.documents[0].info.as_ref().unwrap().page_bounds[0];
    let spec = TileSpec {
        pixel_x: 0,
        pixel_y: 0,
        pixel_width: (bounds.x1 - bounds.x0).round() as u32,
        pixel_height: (bounds.y1 - bounds.y0).round() as u32,
    };
    let stale_prefetch = diagnostics_tile_request(
        &app,
        app.documents[0].info.as_ref().unwrap().page_bounds.len(),
        spec,
        RenderPriority::CurrentViewport,
        generation.wrapping_sub(1),
    );
    let current_visible =
        diagnostics_tile_request(&app, 0, spec, RenderPriority::Visible, generation);
    let stale_key = install_pending_tile(&mut app, stale_prefetch, false);
    let current_key = install_pending_tile(&mut app, current_visible, true);
    assert!(app.documents[0].send(DocumentCommand::RenderTile(stale_prefetch)));

    wait_for_worker_events(&app, baseline, 1);
    app.receive_document_events(&context);

    assert!(app.documents[0].error.is_some());
    assert!(app.documents[0].pending_tiles.contains_key(&current_key));
    assert!(!app.documents[0].pending_tiles.contains_key(&stale_key));
    assert_eq!(
        app.documents[0].initial_display_render,
        DisplayRenderState::Pending
    );
    app.sample_diagnostics();
    assert_eq!(app.diagnostics.phase(), DiagnosticsPhase::Startup);
}

#[test]
fn resident_memory_sampling_reuses_cache_until_the_interval_elapses() {
    let directory = tempfile::tempdir().unwrap();
    let mut app = PrototypeApp::from_startup(
        Vec::new(),
        SessionStore::new(directory.path().join("session.json")),
    );
    let start = Instant::now();
    let expires = start + RESIDENT_MEMORY_SAMPLE_INTERVAL;
    let before_expiry = expires - Duration::from_millis(1);

    assert!(app.refresh_resident_memory(start, || Some(100)));
    assert!(!app.refresh_resident_memory(before_expiry, || panic!("sample is still fresh")));
    assert_eq!(app.resident_memory_sample, Some((start, Some(100))));
    assert!(app.refresh_resident_memory(expires, || Some(200)));
    assert_eq!(app.resident_memory_sample, Some((expires, Some(200))));
}

#[cfg(debug_assertions)]
#[test]
fn diagnostics_write_error_preserves_existing_app_error() {
    let directory = tempfile::tempdir().unwrap();
    let mut app = PrototypeApp::from_startup(
        Vec::new(),
        SessionStore::new(directory.path().join("session.json")),
    );

    app.error = Some("既存のPDFエラー".to_owned());
    app.report_diagnostics_error("診断ログのエラー".to_owned());

    assert_eq!(
        app.error.as_deref(),
        Some("既存のPDFエラー\n診断ログのエラー")
    );
}
