use super::*;
use crate::domain::annotation::{AnnotationId, AnnotationKind, AnnotationSummary};
use crate::domain::selection::{PageLink, PageQuad};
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
        tabs.open(path).unwrap();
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
fn failed_external_version_is_not_retried_until_a_new_stable_version_arrives() {
    let failed = DocumentVersion {
        identity_primary: 1,
        identity_secondary: 2,
        length: 3,
        modified: std::time::SystemTime::UNIX_EPOCH,
    };
    let next = DocumentVersion {
        length: 4,
        ..failed
    };
    assert!(!external_reload_is_ready(
        Some((failed, 2)),
        Some(failed),
        false
    ));
    assert!(!external_reload_is_ready(
        Some((next, 1)),
        Some(failed),
        false
    ));
    assert!(!external_reload_is_ready(
        Some((next, 2)),
        Some(failed),
        true
    ));
    assert!(external_reload_is_ready(
        Some((next, 2)),
        Some(failed),
        false
    ));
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
    tab.search.pages.insert(0, Vec::new());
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
    assert!(tab.search.pages.is_empty());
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
fn reload_in_flight_disables_annotation_editor_mutation_input() {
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
    let mut editor = AnnotationEditorState::from_summary(1, 1, &annotation);
    let context = egui::Context::default();
    let bounds = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0));
    let mut colors = Vec::new();
    let _ = context.run_ui(Default::default(), |ui| {
        show_annotation_editor(ui.ctx(), bounds, &mut editor, &mut colors, true);
    });
    context.memory_mut(|memory| {
        memory.request_focus(annotation_comment_id(1, annotation.id));
    });
    let _ = context.run_ui(
        egui::RawInput {
            events: vec![egui::Event::Text("changed".to_owned())],
            ..Default::default()
        },
        |ui| {
            show_annotation_editor(ui.ctx(), bounds, &mut editor, &mut colors, false);
        },
    );
    assert_eq!(editor.buffer.contents, "before");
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

#[test]
fn consecutive_versions_reset_stability_to_the_latest_candidate() {
    let first = DocumentVersion {
        identity_primary: 1,
        identity_secondary: 2,
        length: 10,
        modified: std::time::SystemTime::UNIX_EPOCH,
    };
    let second = DocumentVersion {
        length: 11,
        ..first
    };

    assert_eq!(next_external_candidate(None, first), (first, 1));
    assert_eq!(next_external_candidate(Some((first, 1)), first), (first, 2));
    assert_eq!(
        next_external_candidate(Some((first, 2)), second),
        (second, 1)
    );
    assert!(external_reload_is_ready(Some((second, 2)), None, false));
}

#[test]
fn external_poll_reducer_separates_reload_conflict_and_rename_actions() {
    let expected = DocumentVersion {
        identity_primary: 7,
        identity_secondary: 8,
        length: 10,
        modified: std::time::SystemTime::UNIX_EPOCH,
    };
    let direct_overwrite = DocumentVersion {
        length: 11,
        ..expected
    };
    let input = |current,
                 previous_candidate,
                 has_unsaved_changes,
                 editor_dirty,
                 conflict_pending,
                 reload_in_flight| ExternalPollInput {
        expected,
        current,
        previous_candidate,
        failed_version: None,
        reload_in_flight,
        suspended: false,
        has_unsaved_changes,
        editor_dirty,
        conflict_pending,
    };

    assert_eq!(
        external_poll_action(input(
            Some(direct_overwrite),
            None,
            false,
            false,
            false,
            false,
        )),
        ExternalPollAction::Wait((direct_overwrite, 1))
    );
    assert_eq!(
        external_poll_action(input(
            Some(direct_overwrite),
            Some((direct_overwrite, 1)),
            false,
            false,
            false,
            false,
        )),
        ExternalPollAction::Reload((direct_overwrite, 2))
    );
    assert_eq!(
        external_poll_action(input(
            Some(direct_overwrite),
            Some((direct_overwrite, 1)),
            false,
            true,
            false,
            false,
        )),
        ExternalPollAction::Conflict((direct_overwrite, 2))
    );
    assert_eq!(
        external_poll_action(input(
            Some(direct_overwrite),
            Some((direct_overwrite, 1)),
            false,
            false,
            true,
            false,
        )),
        ExternalPollAction::Conflict((direct_overwrite, 2))
    );
    assert_eq!(
        external_poll_action(input(
            Some(direct_overwrite),
            Some((direct_overwrite, 1)),
            false,
            false,
            false,
            true,
        )),
        ExternalPollAction::Wait((direct_overwrite, 2))
    );

    let replacement = DocumentVersion {
        identity_primary: 9,
        ..direct_overwrite
    };
    assert_eq!(
        external_poll_action(input(Some(replacement), None, false, false, false, false,)),
        ExternalPollAction::ScanRename
    );
    assert_eq!(
        external_poll_action(input(None, None, false, false, false, false,)),
        ExternalPollAction::ScanRename
    );
}

#[test]
fn suspended_external_version_requires_stable_valid_resume_before_adoption() {
    let expected = DocumentVersion {
        identity_primary: 11,
        identity_secondary: 12,
        length: 20,
        modified: std::time::SystemTime::UNIX_EPOCH,
    };
    let current = DocumentVersion {
        length: 21,
        ..expected
    };
    let input = |previous_candidate, failed_version| ExternalPollInput {
        expected,
        current: Some(current),
        previous_candidate,
        failed_version,
        reload_in_flight: false,
        suspended: true,
        has_unsaved_changes: false,
        editor_dirty: false,
        conflict_pending: false,
    };

    assert_eq!(
        external_poll_action(input(None, None)),
        ExternalPollAction::Wait((current, 1))
    );
    assert_eq!(
        external_poll_action(input(Some((current, 1)), None)),
        ExternalPollAction::Resume((current, 2))
    );
    assert_eq!(
        external_poll_action(input(Some((current, 1)), Some(current))),
        ExternalPollAction::Wait((current, 2))
    );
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

fn run_autoscroll_frame(
    context: &egui::Context,
    view: &mut ViewState,
    events: Vec<egui::Event>,
    focused: bool,
    primary_interaction_in_progress: bool,
) -> bool {
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::splat(200.0))),
        events,
        focused,
        ..Default::default()
    };
    let mut active = false;
    let _output = context.run_ui(input, |ui| {
        let view_rect = ui.max_rect();
        let _response = ui.allocate_rect(view_rect, Sense::hover());
        active = update_autoscroll(
            ui.ctx(),
            view,
            view_rect,
            &[],
            ui.layer_id(),
            AutoscrollOffsets {
                current: Vec2::ZERO,
                maximum: Vec2::splat(1_000.0),
            },
            primary_interaction_in_progress,
        )
        .is_some();
    });
    active
}

#[test]
fn excluded_editor_rect_keeps_pdf_from_owning_the_cursor() {
    let context = egui::Context::default();
    let input = egui::RawInput {
        events: vec![egui::Event::PointerMoved(Pos2::new(50.0, 50.0))],
        ..Default::default()
    };
    let mut editor_owns_cursor = false;
    let mut distant_rect_does_not = false;
    let _output = context.run_ui(input, |ui| {
        editor_owns_cursor = pointer_over_any_rect(
            ui.ctx(),
            &[Rect::from_min_size(
                Pos2::new(40.0, 40.0),
                Vec2::splat(20.0),
            )],
        );
        distant_rect_does_not = !pointer_over_any_rect(
            ui.ctx(),
            &[Rect::from_min_size(
                Pos2::new(100.0, 100.0),
                Vec2::splat(20.0),
            )],
        );
    });

    assert!(editor_owns_cursor);
    assert!(distant_rect_does_not);
}

#[test]
fn rgba_upload_releases_the_worker_transfer_allocation() {
    let mut pixels_rgba = Vec::with_capacity(64);
    pixels_rgba.extend_from_slice(&[255, 0, 0, 255, 0, 255, 0, 255]);

    let image = take_rgba_image(&mut pixels_rgba, [2, 1]);

    assert_eq!(image.pixels.len(), 2);
    assert!(pixels_rgba.is_empty());
    assert_eq!(pixels_rgba.capacity(), 0);
}

#[test]
fn tab_width_handles_empty_and_single_tab_bars() {
    assert_eq!(tab_width_for_count(800.0, 0, 1.0, 96.0, 240.0), 0.0);
    assert_eq!(tab_width_for_count(800.0, 1, 1.0, 96.0, 240.0), 240.0);
}

#[test]
fn tab_width_shrinks_monotonically_until_the_minimum() {
    let widths = (1..=20)
        .map(|count| tab_width_for_count(1_000.0, count, 1.0, 96.0, 240.0))
        .collect::<Vec<_>>();

    assert!(widths.windows(2).all(|pair| pair[1] <= pair[0]));
    assert_eq!(widths.last().copied(), Some(96.0));
}

#[test]
fn tab_width_accounts_for_spacing_before_horizontal_scroll() {
    let available = 1_000.0;
    let count = 10;
    let spacing = 1.0;
    let width = tab_width_for_count(available, count, spacing, 96.0, 240.0);
    let total = width * count as f32 + spacing * count.saturating_sub(1) as f32;

    assert_eq!(total, available);

    let minimum_width = tab_width_for_count(available, 11, spacing, 96.0, 240.0);
    let minimum_total = minimum_width * 11.0 + spacing * 10.0;
    assert_eq!(minimum_width, 96.0);
    assert!(minimum_total > available);
}

#[test]
fn tab_title_and_close_regions_do_not_overlap_at_minimum_width() {
    let tab_rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(96.0, 24.0));
    let content = tab_content_rects(tab_rect, 8.0, 24.0, 4.0);

    assert!(content.title.is_positive());
    assert_eq!(content.close.width(), 24.0);
    assert!(content.selection.right() <= content.close.left());
    assert!(content.title.right() <= content.close.left());
}

#[test]
fn tab_close_region_reaches_tab_right_edge() {
    let tab_rect = Rect::from_min_size(Pos2::new(10.0, 5.0), Vec2::new(96.0, 24.0));
    let content = tab_content_rects(tab_rect, 8.0, 24.0, 4.0);

    assert_eq!(content.close.right(), tab_rect.right());
}

#[test]
fn tab_middle_click_closes_without_selecting_first() {
    assert_eq!(
        tab_pointer_action(false, true),
        Some(TabPointerAction::Close)
    );
    assert_eq!(
        tab_pointer_action(true, false),
        Some(TabPointerAction::Select)
    );
    assert_eq!(
        tab_pointer_action(true, true),
        Some(TabPointerAction::Close)
    );
}

#[test]
fn tab_close_icon_uses_two_equal_vector_strokes() {
    let close_rect = Rect::from_min_size(Pos2::new(10.0, 5.0), Vec2::splat(24.0));
    let segments = close_icon_segments(close_rect);
    let first_length = segments[0][0].distance(segments[0][1]);
    let second_length = segments[1][0].distance(segments[1][1]);

    assert_eq!(first_length, second_length);
    assert_eq!(segments[0][0].x, segments[1][0].x);
    assert_eq!(segments[0][1].x, segments[1][1].x);
}

#[test]
fn tab_reveal_requests_only_follow_selection_changes() {
    assert_eq!(tab_reveal_for_selection_change(Some(2), 2), None);
    assert_eq!(tab_reveal_for_selection_change(Some(2), 7), Some(7));
    assert_eq!(tab_reveal_for_selection_change(None, 0), Some(0));

    assert_eq!(tab_reveal_after_close(Some(2), 3, Some(2)), None);
    assert_eq!(tab_reveal_after_close(Some(2), 0, Some(1)), None);
    assert_eq!(tab_reveal_after_close(Some(2), 2, Some(2)), Some(2));
    assert_eq!(tab_reveal_after_close(Some(2), 2, Some(1)), Some(1));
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

    let output = context.run_ui(copy_event_input(), |ui| app.handle_shortcuts(ui.ctx()));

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
    assert_eq!(app.status, "Selected text copied");

    let repeated = context.run_ui(copy_event_input(), |ui| app.handle_shortcuts(ui.ctx()));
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
    assert!(app.tabs.create_split(
        first_id,
        second_id,
        crate::domain::tabs::SplitPlacement::Right
    ));

    let context = egui::Context::default();
    let input = egui::RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0))),
        ..Default::default()
    };
    let mut tab_bar_rect = Rect::NOTHING;
    let mut entry_count = 0;
    let mut entry_widths = Vec::new();
    let mut tab_rects = Vec::new();
    let mut tab_ids = Vec::new();
    let mut selected_fill = Color32::TRANSPARENT;
    let mut focused_pdf_rect = Rect::NOTHING;
    let output = context.run_ui(input, |ui| {
        let tab_bar = app.tab_bar(ui);
        let tab_bar = tab_bar.as_ref().unwrap();
        tab_bar_rect = tab_bar.bar_rect;
        entry_count = tab_bar.entry_rects.len();
        entry_widths = tab_bar
            .entry_rects
            .iter()
            .map(Rect::width)
            .collect::<Vec<_>>();
        tab_rects = tab_bar.tab_rects.clone();
        tab_ids = tab_bar.tab_ids.clone();
        selected_fill = ui.visuals().selection.bg_fill;
        app.toolbar(ui);
        focused_pdf_rect = app.central_panel(ui, Some(tab_bar));
    });

    assert_eq!(entry_count, 2);
    assert!((entry_widths[0] - entry_widths[1]).abs() < f32::EPSILON);
    let group = app.tabs.split_for_tab(first_id).unwrap();
    let first_member = tab_ids
        .iter()
        .position(|tab_id| *tab_id == group.tab(SplitSide::First))
        .unwrap();
    let second_member = tab_ids
        .iter()
        .position(|tab_id| *tab_id == group.tab(SplitSide::Second))
        .unwrap();
    assert_eq!(
        tab_rects[first_member].right(),
        tab_rects[second_member].left()
    );

    let active_tab = app.tabs.active_tab_id().unwrap();
    for (tab_id, tab_rect) in tab_ids.iter().zip(&tab_rects) {
        if !group.tabs().contains(tab_id) {
            continue;
        }
        let uses_selected_fill = output.shapes.iter().any(|clipped| {
            matches!(
                &clipped.shape,
                egui::Shape::Rect(shape)
                    if shape.rect == *tab_rect && shape.fill == selected_fill
            )
        });
        assert_eq!(uses_selected_fill, *tab_id == active_tab);
    }
    assert!(focused_pdf_rect.top() > tab_bar_rect.bottom());
}

#[test]
fn tab_drag_preview_identifies_a_single_tab_and_both_split_members() {
    let directory = tempfile::tempdir().unwrap();
    let paths = (0..2)
        .map(|index| {
            let path = directory.path().join(format!("drag-preview-{index}.pdf"));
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
    assert_eq!(
        app.tab_drag_preview_label(TabDragSource::Tab(ids[0])),
        Some("drag-preview-0.pdf".to_owned())
    );
    assert!(
        app.tabs
            .create_split(ids[0], ids[1], crate::domain::tabs::SplitPlacement::Right)
    );
    let group = app.tabs.active_split().unwrap();
    let expected = format!(
        "drag-preview-{}.pdf ｜ drag-preview-{}.pdf",
        app.tabs
            .tab_registry_index(group.tab(SplitSide::First))
            .unwrap(),
        app.tabs
            .tab_registry_index(group.tab(SplitSide::Second))
            .unwrap()
    );

    assert_eq!(
        app.tab_drag_preview_label(TabDragSource::Group(group.id())),
        Some(expected)
    );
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

#[test]
fn render_result_requires_visible_tab_and_current_document_state() {
    let key = TileCacheKey {
        document_id: 1,
        page_index: 3,
        zoom_bits: 1.0_f32.to_bits(),
        pixels_per_point_bits: 1.0_f32.to_bits(),
        rotation_quarter_turns: 0,
        spec: TileSpec {
            pixel_x: 0,
            pixel_y: 0,
            pixel_width: 512,
            pixel_height: 512,
        },
        revision: 4,
    };
    let wanted = HashSet::from([key]);

    assert!(tile_result_is_current(true, key, 8, 8, Some(4), &wanted));
    assert!(!tile_result_is_current(false, key, 8, 8, Some(4), &wanted));
    assert!(!tile_result_is_current(true, key, 7, 8, Some(4), &wanted));
}

#[test]
fn tile_requests_and_cache_keys_separate_display_density() {
    let spec = TileSpec {
        pixel_x: 0,
        pixel_y: 0,
        pixel_width: 512,
        pixel_height: 512,
    };
    let request_1x = TileRequest {
        page_index: 0,
        zoom: 1.0,
        pixels_per_point: 1.0,
        scale: 1.0,
        generation: 1,
        expected_revision: 0,
        spec,
        priority: RenderPriority::Visible,
    };
    let request_2x = TileRequest {
        pixels_per_point: 2.0,
        scale: 2.0,
        ..request_1x
    };

    assert_ne!(request_1x.scale, request_2x.scale);
    assert_ne!(
        TileCacheKey::from_request(1, &request_1x),
        TileCacheKey::from_request(1, &request_2x)
    );
}

#[test]
fn display_density_invalidates_only_after_the_recorded_value_changes() {
    let mut view = ViewState::new();

    assert!(!view.update_render_density(1.0));
    assert!(!view.update_render_density(1.0));
    assert!(view.update_render_density(1.25));
    assert!(!view.update_render_density(1.25));
}

#[test]
fn provisional_tiles_keep_the_last_complete_identity_over_a_nearer_partial_identity() {
    let spec = TileSpec {
        pixel_x: 0,
        pixel_y: 0,
        pixel_width: 512,
        pixel_height: 512,
    };
    let base = TileCacheKey {
        document_id: 1,
        page_index: 2,
        zoom_bits: 1.0_f32.to_bits(),
        pixels_per_point_bits: 1.0_f32.to_bits(),
        rotation_quarter_turns: 0,
        spec,
        revision: 4,
    };
    let complete_identity = TileRenderIdentity::from_key(base);
    let complete_second_tile = TileCacheKey {
        spec: TileSpec {
            pixel_x: 512,
            ..spec
        },
        ..base
    };
    let prefetched_tile = TileCacheKey {
        spec: TileSpec {
            pixel_x: 1024,
            ..spec
        },
        ..base
    };
    let nearer_partial_key = TileCacheKey {
        zoom_bits: 1.4_f32.to_bits(),
        ..base
    };
    let cached_keys = vec![
        base,
        complete_second_tile,
        prefetched_tile,
        nearer_partial_key,
        TileCacheKey {
            zoom_bits: 1.4_f32.to_bits(),
            spec: TileSpec {
                pixel_x: 512,
                ..spec
            },
            ..base
        },
        TileCacheKey {
            zoom_bits: 1.49_f32.to_bits(),
            revision: 3,
            ..base
        },
    ];

    let selected = closest_provisional_tile_keys(Some(complete_identity), cached_keys.into_iter());

    assert_eq!(selected.len(), 3);
    assert!(
        selected
            .iter()
            .all(|key| key.zoom_bits == 1.0_f32.to_bits() && key.revision == 4)
    );
    assert!(selected.contains(&prefetched_tile));
}

#[test]
fn provisional_tiles_accept_an_old_density_but_reject_an_old_revision() {
    let spec = TileSpec {
        pixel_x: 0,
        pixel_y: 0,
        pixel_width: 512,
        pixel_height: 512,
    };
    let old_density = TileCacheKey {
        document_id: 1,
        page_index: 2,
        zoom_bits: 1.0_f32.to_bits(),
        pixels_per_point_bits: 1.25_f32.to_bits(),
        rotation_quarter_turns: 0,
        spec,
        revision: 4,
    };
    let old_revision = TileCacheKey {
        revision: 3,
        ..old_density
    };

    let selected = closest_provisional_tile_keys(
        Some(TileRenderIdentity::from_key(old_density)),
        vec![old_density, old_revision].into_iter(),
    );

    assert_eq!(selected, vec![old_density]);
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

#[test]
fn huge_page_requests_stay_bounded_to_three_viewports() {
    let bounds = crate::domain::document::PageRect {
        x0: 0.0,
        y0: 0.0,
        x1: 10_000.0,
        y1: 10_000_000.0,
    };
    let grid = TileGrid::new(bounds, 16.0).unwrap();
    let page_rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(10_000.0, 10_000_000.0));
    let visible = Rect::from_min_size(Pos2::ZERO, Vec2::new(1_000.0, 800.0));

    let requested = prioritized_tile_specs(grid, page_rect, visible).unwrap();

    assert_eq!(requested.len(), 63 * 50);
}

fn requested_right_edge(
    bounds: crate::domain::document::PageRect,
    zoom: f32,
    pixels_per_point: f32,
    page_rect: Rect,
    viewport: Rect,
) -> (TileGrid, Vec<TileSpec>) {
    let grid = TileGrid::new(bounds, zoom * pixels_per_point).unwrap();
    let specs = tile_specs_intersecting_viewport(grid, page_rect, viewport).unwrap();
    (grid, specs)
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
fn landscape_fit_page_requests_the_rightmost_tile() {
    let bounds = crate::domain::document::PageRect {
        x0: 0.0,
        y0: 0.0,
        x1: 1_280.0,
        y1: 720.0,
    };
    let page_rect = Rect::from_min_size(Pos2::new(20.0, 20.0), Vec2::new(960.0, 540.0));
    let viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(1_000.0, 580.0));

    let (grid, specs) = requested_right_edge(bounds, 0.75, 1.25, page_rect, viewport);
    let rightmost = specs.iter().max_by_key(|spec| spec.pixel_x).unwrap();

    assert_eq!(
        rightmost.pixel_x + rightmost.pixel_width,
        grid.pixel_width()
    );
    assert_eq!(
        logical_tile_rect(page_rect, grid, *rightmost).right(),
        page_rect.right()
    );
}

#[test]
fn fit_page_right_edge_handles_nonzero_page_and_layout_origins() {
    let bounds = crate::domain::document::PageRect {
        x0: 100.25,
        y0: 200.5,
        x1: 1_300.75,
        y1: 900.5,
    };
    let page_rect = Rect::from_min_size(Pos2::new(137.0, 41.0), Vec2::new(900.375, 525.0));
    let viewport = Rect::from_min_size(Pos2::new(100.0, 0.0), Vec2::new(980.0, 620.0));

    let (grid, specs) = requested_right_edge(bounds, 0.75, 1.5, page_rect, viewport);
    let rightmost = specs.iter().max_by_key(|spec| spec.pixel_x).unwrap();

    assert_eq!(
        rightmost.pixel_x + rightmost.pixel_width,
        grid.pixel_width()
    );
    assert_eq!(
        logical_tile_rect(page_rect, grid, *rightmost).right(),
        page_rect.right()
    );
}

#[test]
fn square_and_portrait_fit_pages_keep_their_right_edges() {
    for (width, height) in [(700.0, 700.0), (600.0, 900.0)] {
        let bounds = crate::domain::document::PageRect {
            x0: 0.0,
            y0: 0.0,
            x1: width,
            y1: height,
        };
        let zoom = (760.0_f32 / width).min(560.0_f32 / height);
        let page_size = Vec2::new(width * zoom, height * zoom);
        let page_rect = Rect::from_center_size(Pos2::new(400.0, 300.0), page_size);
        let viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0));

        let (grid, specs) = requested_right_edge(bounds, zoom, 2.0, page_rect, viewport);
        let rightmost = specs.iter().max_by_key(|spec| spec.pixel_x).unwrap();

        assert_eq!(
            rightmost.pixel_x + rightmost.pixel_width,
            grid.pixel_width()
        );
        assert_eq!(
            logical_tile_rect(page_rect, grid, *rightmost).right(),
            page_rect.right()
        );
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

#[test]
fn enlarged_landscape_page_does_not_request_every_tile() {
    let bounds = crate::domain::document::PageRect {
        x0: 0.0,
        y0: 0.0,
        x1: 8_000.0,
        y1: 4_500.0,
    };
    let grid = TileGrid::new(bounds, 2.0).unwrap();
    let page_rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(16_000.0, 9_000.0));
    let viewport = Rect::from_min_size(Pos2::new(4_000.0, 2_000.0), Vec2::new(1_000.0, 700.0));

    let requested = prioritized_tile_specs(grid, page_rect, viewport).unwrap();
    let full_grid_count = grid
        .specs_in_pixel_rect(0, 0, grid.pixel_width(), grid.pixel_height())
        .unwrap()
        .len();

    assert!(requested.len() < full_grid_count);
}

#[test]
fn adjacent_enlarged_page_prefetches_only_the_transition_viewport() {
    let bounds = crate::domain::document::PageRect {
        x0: 0.0,
        y0: 0.0,
        x1: 100.0,
        y1: 10_000.0,
    };
    let grid = TileGrid::new(bounds, 1.0).unwrap();
    let page_rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(100.0, 10_000.0));
    let transition_viewport = Rect::from_min_size(Pos2::ZERO, Vec2::new(100.0, 400.0));

    let requested = tile_specs_intersecting_viewport(grid, page_rect, transition_viewport).unwrap();

    assert_eq!(requested.len(), 1);
    assert_eq!(requested[0].pixel_y, 0);
}

#[test]
fn prefetched_tile_becomes_visible_when_viewport_reaches_it() {
    let bounds = crate::domain::document::PageRect {
        x0: 0.0,
        y0: 0.0,
        x1: 100.0,
        y1: 2_000.0,
    };
    let grid = TileGrid::new(bounds, 1.0).unwrap();
    let page_rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(100.0, 2_000.0));
    let first_view = Rect::from_min_size(Pos2::ZERO, Vec2::new(100.0, 400.0));
    let later_view = Rect::from_min_size(Pos2::new(0.0, 500.0), Vec2::new(100.0, 400.0));

    let first = prioritized_tile_specs(grid, page_rect, first_view).unwrap();
    let later = prioritized_tile_specs(grid, page_rect, later_view).unwrap();
    let target = TileSpec {
        pixel_x: 0,
        pixel_y: 512,
        pixel_width: 100,
        pixel_height: 512,
    };

    assert_eq!(
        first.iter().find(|(spec, _)| *spec == target).unwrap().1,
        RenderPriority::NextViewport
    );
    assert_eq!(
        later.iter().find(|(spec, _)| *spec == target).unwrap().1,
        RenderPriority::Visible
    );
}

#[test]
fn single_page_zoom_keeps_two_dimensional_page_anchor() {
    let viewport_size = Vec2::new(500.0, 400.0);
    let page_rect = Rect::from_min_size(Pos2::new(20.0, 20.0), Vec2::new(2_000.0, 3_000.0));
    let content_size = page_rect.size() + Vec2::splat(40.0);
    let expected_anchor = Vec2::new(0.7, 0.6);

    let offset =
        single_page_centered_offset(page_rect, expected_anchor, viewport_size, content_size);
    let restored_anchor =
        normalized_page_point(page_rect, (offset + viewport_size / 2.0).to_pos2());

    assert!((restored_anchor.x - expected_anchor.x).abs() < f32::EPSILON);
    assert!((restored_anchor.y - expected_anchor.y).abs() < f32::EPSILON);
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
fn discrete_single_page_wheel_uses_one_step_per_raw_event() {
    let events = vec![
        wheel_event(
            MouseWheelUnit::Line,
            Vec2::new(0.0, -3.0),
            TouchPhase::Move,
            false,
        ),
        wheel_event(
            MouseWheelUnit::Page,
            Vec2::new(0.0, -1.0),
            TouchPhase::Move,
            false,
        ),
    ];
    let mut state = SinglePageWheelState::default();

    assert_eq!(
        single_page_wheel_steps(&events, true, true, true, true, 1.0, &mut state),
        2
    );
}

#[test]
fn point_wheel_accumulates_once_until_end_idle_or_reversal() {
    let small = [wheel_event(
        MouseWheelUnit::Point,
        Vec2::new(0.0, -12.0),
        TouchPhase::Move,
        false,
    )];
    let full = [wheel_event(
        MouseWheelUnit::Point,
        Vec2::new(0.0, -24.0),
        TouchPhase::Move,
        false,
    )];
    let end = [wheel_event(
        MouseWheelUnit::Point,
        Vec2::ZERO,
        TouchPhase::End,
        false,
    )];
    let reverse = [wheel_event(
        MouseWheelUnit::Point,
        Vec2::new(0.0, 24.0),
        TouchPhase::Move,
        false,
    )];
    let mut state = SinglePageWheelState::default();

    assert_eq!(
        single_page_wheel_steps(&small, true, true, true, true, 1.0, &mut state),
        0
    );
    assert_eq!(
        single_page_wheel_steps(&small, true, true, true, true, 1.01, &mut state),
        1
    );
    assert_eq!(
        single_page_wheel_steps(&full, true, true, true, true, 1.02, &mut state),
        0
    );
    assert_eq!(
        single_page_wheel_steps(&end, false, false, false, true, 1.03, &mut state),
        0
    );
    assert_eq!(
        single_page_wheel_steps(&full, true, true, true, true, 1.04, &mut state),
        1
    );
    assert_eq!(
        single_page_wheel_steps(&reverse, true, true, true, true, 1.05, &mut state),
        -1
    );
    assert_eq!(
        single_page_wheel_steps(&full, true, true, true, true, 1.30, &mut state),
        1
    );
}

#[test]
fn single_page_wheel_ignores_control_horizontal_and_outside_input() {
    let control = [wheel_event(
        MouseWheelUnit::Line,
        Vec2::new(0.0, -1.0),
        TouchPhase::Move,
        true,
    )];
    let horizontal = [wheel_event(
        MouseWheelUnit::Line,
        Vec2::new(2.0, -1.0),
        TouchPhase::Move,
        false,
    )];
    let vertical = [wheel_event(
        MouseWheelUnit::Line,
        Vec2::new(0.0, -1.0),
        TouchPhase::Move,
        false,
    )];
    let mut state = SinglePageWheelState::default();

    assert_eq!(
        single_page_wheel_steps(&control, true, true, true, true, 1.0, &mut state),
        0
    );
    assert_eq!(
        single_page_wheel_steps(&horizontal, true, true, true, true, 1.0, &mut state),
        0
    );
    assert_eq!(
        single_page_wheel_steps(&vertical, false, true, true, true, 1.0, &mut state),
        0
    );
}

#[test]
fn enlarged_page_changes_only_after_it_was_already_at_the_edge() {
    let events = vec![
        wheel_event(
            MouseWheelUnit::Line,
            Vec2::new(0.0, -1.0),
            TouchPhase::Move,
            false,
        ),
        wheel_event(
            MouseWheelUnit::Line,
            Vec2::new(0.0, -1.0),
            TouchPhase::Move,
            false,
        ),
    ];
    let mut state = SinglePageWheelState::default();

    assert_eq!(
        single_page_wheel_steps(&events, true, false, false, false, 1.0, &mut state),
        0
    );
    assert_eq!(
        single_page_wheel_steps(&events, true, false, true, false, 1.1, &mut state),
        1
    );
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
fn single_page_wheel_does_not_cross_document_boundaries() {
    assert_eq!(adjacent_page_index(0, 3, -1), None);
    assert_eq!(adjacent_page_index(0, 3, 1), Some(1));
    assert_eq!(adjacent_page_index(1, 3, -1), Some(0));
    assert_eq!(adjacent_page_index(2, 3, 1), None);
    assert_eq!(adjacent_page_index(0, 0, 1), None);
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
            6 => app.documents[0].search.ime_composing = true,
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
                let output = context.run_ui(Default::default(), |ui| app.error_banner(ui));
                assert!(output.shapes.iter().any(|shape| {
                    matches!(&shape.shape, egui::Shape::Text(text)
                        if text.galley.text().contains("リンクを既定のブラウザーで開けませんでした。")
                        && text.galley.text().contains("browser launch failed"))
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
fn autoscroll_velocity_has_dead_zone_and_speed_ceiling() {
    let anchor = Pos2::new(100.0, 100.0);
    assert_eq!(
        autoscroll_velocity(anchor, Pos2::new(110.0, 100.0)),
        Vec2::ZERO
    );

    let moderate = autoscroll_velocity(anchor, Pos2::new(40.0, 100.0));
    let distant = autoscroll_velocity(anchor, Pos2::new(10_000.0, 100.0));
    assert!(moderate.x < 0.0);
    assert!(moderate.length() < distant.length());
    assert!(distant.x > 0.0);
    assert_eq!(distant.y, 0.0);
    assert!(distant.length() <= AUTOSCROLL_MAX_SPEED_POINTS_PER_SECOND + f32::EPSILON);
}

#[test]
fn single_page_mode_rejects_and_clears_autoscroll_state() {
    let mut view = ViewState::new();
    view.display_mode = DisplayMode::SinglePage;
    view.autoscroll = Some(AutoscrollState {
        anchor: Pos2::new(20.0, 30.0),
        requested_offset: Some(Vec2::new(40.0, 50.0)),
    });

    let frame = update_autoscroll(
        &egui::Context::default(),
        &mut view,
        Rect::from_min_size(Pos2::ZERO, Vec2::splat(200.0)),
        &[],
        LayerId::background(),
        AutoscrollOffsets {
            current: Vec2::ZERO,
            maximum: Vec2::splat(1_000.0),
        },
        false,
    );

    assert!(frame.is_none());
    assert!(view.autoscroll.is_none());
}

#[test]
fn autoscroll_start_is_rejected_during_primary_page_interaction() {
    let context = egui::Context::default();
    let mut view = ViewState::new();
    let pointer = Pos2::new(100.0, 100.0);
    let events = vec![
        egui::Event::PointerMoved(pointer),
        egui::Event::PointerButton {
            pos: pointer,
            button: PointerButton::Middle,
            pressed: true,
            modifiers: Modifiers::NONE,
        },
        egui::Event::PointerButton {
            pos: pointer,
            button: PointerButton::Middle,
            pressed: false,
            modifiers: Modifiers::NONE,
        },
    ];

    let active = run_autoscroll_frame(&context, &mut view, events, true, true);

    assert!(!active);
    assert!(view.autoscroll.is_none());
}

#[test]
fn autoscroll_is_active_only_between_start_and_stop_clicks() {
    let context = egui::Context::default();
    let mut view = ViewState::new();
    let pointer = Pos2::new(100.0, 100.0);
    let middle_click = vec![
        egui::Event::PointerMoved(pointer),
        egui::Event::PointerButton {
            pos: pointer,
            button: PointerButton::Middle,
            pressed: true,
            modifiers: Modifiers::NONE,
        },
        egui::Event::PointerButton {
            pos: pointer,
            button: PointerButton::Middle,
            pressed: false,
            modifiers: Modifiers::NONE,
        },
    ];
    assert!(run_autoscroll_frame(
        &context,
        &mut view,
        middle_click,
        true,
        false,
    ));
    assert!(view.autoscroll.is_some());

    let primary_click = vec![
        egui::Event::PointerMoved(pointer),
        egui::Event::PointerButton {
            pos: pointer,
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        },
        egui::Event::PointerButton {
            pos: pointer,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        },
    ];
    assert!(!run_autoscroll_frame(
        &context,
        &mut view,
        primary_click,
        true,
        false,
    ));
    assert!(view.autoscroll.is_none());
}

#[test]
fn focus_loss_stops_active_autoscroll() {
    let context = egui::Context::default();
    let mut view = ViewState::new();
    view.autoscroll = Some(AutoscrollState {
        anchor: Pos2::new(20.0, 30.0),
        requested_offset: Some(Vec2::new(40.0, 50.0)),
    });

    let active = run_autoscroll_frame(&context, &mut view, Vec::new(), false, false);

    assert!(!active);
    assert!(view.autoscroll.is_none());
}

#[test]
fn page_input_accepts_only_one_based_in_range_numbers() {
    assert_eq!(page_index_from_input(" 4 ", 5), Some(3));
    assert_eq!(page_index_from_input("", 5), None);
    assert_eq!(page_index_from_input("0", 5), None);
    assert_eq!(page_index_from_input("-1", 5), None);
    assert_eq!(page_index_from_input("abc", 5), None);
    assert_eq!(page_index_from_input("6", 5), None);
}

#[test]
fn page_input_column_capacity_covers_the_largest_page_number() {
    for page_count in [1, 9, 10, 99, 100, 999, 1_000, 12_345] {
        assert!(
            page_number_input_columns(page_count) >= page_count.to_string().len(),
            "page number {page_count} must fit"
        );
    }
}

#[test]
fn page_input_width_stays_stable_for_short_documents_and_fits_long_page_numbers() {
    let context = egui::Context::default();
    let minimum_columns = PAGE_INPUT_MINIMUM_COLUMNS;
    let short_page_counts = (1..=minimum_columns)
        .map(|digit_count| 10_usize.pow(digit_count as u32) - 1)
        .collect::<Vec<_>>();
    let mut widths = Vec::new();
    let _output = context.run_ui(Default::default(), |ui| {
        for page_count in &short_page_counts {
            let page_count = *page_count;
            let mut page_number = page_count.to_string();
            let width = page_number_input_width(ui, page_count);
            let output = ui
                .allocate_ui(Vec2::new(width, TOOLBAR_CONTROL_HEIGHT), |input_ui| {
                    toolbar_singleline_text_edit(&mut page_number)
                        .min_size(Vec2::new(width, TOOLBAR_CONTROL_HEIGHT))
                        .desired_width(width)
                        .show(input_ui)
                })
                .inner;
            widths.push(output.response.rect.width());
            assert!(output.galley.size().x <= output.text_clip_rect.width());
        }

        let page_count = 10_usize.pow(minimum_columns as u32 + 5);
        let mut page_number = page_count.to_string();
        let width = page_number_input_width(ui, page_count);
        let output = ui
            .allocate_ui(Vec2::new(width, TOOLBAR_CONTROL_HEIGHT), |input_ui| {
                toolbar_singleline_text_edit(&mut page_number)
                    .min_size(Vec2::new(width, TOOLBAR_CONTROL_HEIGHT))
                    .desired_width(width)
                    .show(input_ui)
            })
            .inner;
        assert!(
            width > widths[0],
            "long desired width {width} must exceed short rendered width {}",
            widths[0]
        );
        assert!(output.galley.size().x <= output.text_clip_rect.width());
    });

    assert!(widths.windows(2).all(|pair| pair[0] == pair[1]));
}

#[test]
fn toolbar_singleline_text_is_centered_inside_its_clip_rect() {
    let context = egui::Context::default();
    let _output = context.run_ui(Default::default(), |ui| {
        let mut text = "日本語ABC123".to_owned();
        let output = toolbar_singleline_text_edit(&mut text)
            .min_size(Vec2::new(180.0, TOOLBAR_CONTROL_HEIGHT))
            .show(ui);
        let galley_center = output.galley_pos.y + output.galley.size().y / 2.0;

        assert!((galley_center - output.text_clip_rect.center().y).abs() < 0.01);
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
    tab.search.pages.insert(4, Vec::new());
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
    assert!(tab.search.pages.is_empty());
    assert_eq!(tab.search.query, "needle");
    assert_ne!(tab.search.generation, search_generation);
    assert_ne!(tab.selection_generation, selection_generation);
    assert_ne!(tab.view.generation, render_generation);
    assert_ne!(tab.thumbnail_generation, thumbnail_generation);
}

#[test]
fn display_mode_roundtrip_preserves_page_and_normalized_position() {
    let expected = PageAnchor {
        page_index: 4,
        page_x_fraction: 0.7,
        page_y_fraction: 0.75,
    };
    let mut view = ViewState {
        display_mode: DisplayMode::Continuous,
        zoom_mode: ZoomMode::Fixed,
        zoom: 2.0,
        current_page: 3,
        scroll_to_page: None,
        center_anchor: Some(expected),
        restore_anchor: None,
        single_center_anchor: None,
        restore_single_anchor: None,
        continuous_arrow_position: None,
        single_wheel: SinglePageWheelState::default(),
        autoscroll: None,
        pan_requested_offset: None,
        render_pixels_per_point_bits: None,
        generation: 1,
    };
    view.autoscroll = Some(AutoscrollState {
        anchor: Pos2::new(10.0, 20.0),
        requested_offset: Some(Vec2::new(30.0, 40.0)),
    });
    view.pan_requested_offset = Some(Vec2::new(50.0, 60.0));

    assert!(view.switch_display_mode(DisplayMode::SinglePage));
    assert!(view.autoscroll.is_none());
    assert!(view.pan_requested_offset.is_none());
    assert_eq!(view.current_page, expected.page_index);
    assert_eq!(
        view.restore_single_anchor,
        Some(Vec2::new(
            expected.page_x_fraction,
            expected.page_y_fraction
        ))
    );

    assert!(view.switch_display_mode(DisplayMode::Continuous));
    assert_eq!(view.restore_anchor, Some(expected));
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
    let message = document_failure_message("save", "permission denied");

    assert!(message.starts_with("PDFを保存できませんでした。"));
    assert!(message.contains("書き込み権限"));
    assert!(message.ends_with("詳細: permission denied"));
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
    let close_positions = |output: &egui::FullOutput| {
        output
            .shapes
            .iter()
            .filter_map(|clipped_shape| match &clipped_shape.shape {
                egui::Shape::Text(text) if text.galley.text() == "×" => {
                    Some(text.pos + text.galley.size() * 0.5)
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let click = |app: &mut PrototypeApp, position: Pos2| {
        for pressed in [true, false] {
            run_frame(
                app,
                vec![
                    egui::Event::PointerMoved(position),
                    egui::Event::PointerButton {
                        pos: position,
                        button: PointerButton::Primary,
                        pressed,
                        modifiers: Modifiers::NONE,
                    },
                ],
            );
        }
    };

    let _ = run_frame(&mut app, Vec::new());
    let output = run_frame(&mut app, Vec::new());
    let mut positions = close_positions(&output);
    assert_eq!(positions.len(), 2);
    positions.sort_by(|left, right| left.y.total_cmp(&right.y));

    click(&mut app, positions[0]);

    assert!(app.error.is_none());
    assert_eq!(app.documents[0].error.as_deref(), Some("document failure"));
    assert_eq!(app.documents[0].state, DocumentState::Error);

    app.error = Some("app failure after dismissal".to_owned());
    let _ = run_frame(&mut app, Vec::new());
    let output = run_frame(&mut app, Vec::new());
    let mut positions = close_positions(&output);
    assert_eq!(positions.len(), 2);
    positions.sort_by(|left, right| left.y.total_cmp(&right.y));

    click(&mut app, positions[1]);

    assert_eq!(app.error.as_deref(), Some("app failure after dismissal"));
    assert!(app.documents[0].error.is_none());
    assert_eq!(app.documents[0].state, DocumentState::Error);

    let _ = run_frame(&mut app, Vec::new());
    let output = run_frame(&mut app, Vec::new());
    let positions = close_positions(&output);
    assert_eq!(positions.len(), 1);
    click(&mut app, positions[0]);

    assert!(app.error.is_none());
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

    for visuals in [egui::Visuals::light(), egui::Visuals::dark()] {
        let context = egui::Context::default();
        context.set_visuals(visuals.clone());
        let _ = context.run_ui(egui::RawInput::default(), |ui| app.error_banner(ui));
        let output = context.run_ui(egui::RawInput::default(), |ui| app.error_banner(ui));
        let warning = output
            .shapes
            .iter()
            .find_map(|clipped_shape| match &clipped_shape.shape {
                egui::Shape::Text(text)
                    if text.galley.text().starts_with("外部でPDFが更新されました") =>
                {
                    Some(text)
                }
                _ => None,
            })
            .expect("external conflict warning should be rendered");

        assert!(output.shapes.iter().any(|clipped_shape| matches!(
            &clipped_shape.shape,
            egui::Shape::Text(text) if text.galley.text() == "保存しないで更新"
        )));

        assert_eq!(
            warning.galley.job.sections[0].format.color,
            visuals.warn_fg_color
        );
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
    assert_eq!(search_match_ordinal(&pages, second_on_page_four), Some(3));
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
    search
        .pages
        .insert(0, vec![SearchMatch { quads: Vec::new() }; 2]);
    search
        .pages
        .insert(2, vec![SearchMatch { quads: Vec::new() }]);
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
        .pages
        .insert(0, vec![SearchMatch { quads: Vec::new() }]);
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
        .pages
        .insert(0, vec![SearchMatch { quads: Vec::new() }]);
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
    search
        .pages
        .insert(0, vec![SearchMatch { quads: Vec::new() }; 2]);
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
            search
                .pages
                .insert(1, vec![SearchMatch { quads: Vec::new() }]);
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
        assert_eq!(app.documents[0].search.pages.is_empty(), !has_match);

        app.documents[0].search.completed_pages = 1;
        app.documents[0].search.in_progress = false;
        app.select_tab(0);
        assert_ne!(app.documents[0].search.generation, 7);
        assert_eq!(app.documents[0].search.completed_pages, 0);
        assert!(app.documents[0].search.pages.is_empty());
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
    search.pages.clear();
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
    assert!(app.documents[0].search.pages.is_empty());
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
    search
        .pages
        .insert(0, vec![SearchMatch { quads: Vec::new() }]);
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
    assert!(search.pages.is_empty());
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
    assert!(app.documents[0].search.pages.is_empty());
}

#[test]
fn search_clear_control_is_inside_field_and_rejects_late_results() {
    let (_directory, mut app) = search_interaction_app(3);
    let search = &mut app.documents[0].search;
    search.query = "needle".repeat(50);
    search.generation = 7;
    search.completed_pages = 3;
    search
        .pages
        .insert(0, vec![SearchMatch { quads: Vec::new() }]);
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
    assert_eq!(field.height(), TOOLBAR_CONTROL_HEIGHT);
    assert!(field.contains_rect(clear));
    assert!(clear.left() > field.left() + field.width() / 2.0);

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
    click(&mut app, Pos2::new(field.left() + 20.0, field.center().y));
    assert!(context.memory(|memory| memory.has_focus(search_query_id(1))));
    click(&mut app, clear.center());
    let search = &app.documents[0].search;
    assert!(search.query.is_empty());
    assert!(search.pages.is_empty());
    assert_eq!(search.selected, None);
    assert_eq!(search.completed_pages, 0);
    assert!(!search.in_progress);
    assert_ne!(search.generation, 7);
    let generation = search.generation;
    assert_eq!(
        context.read_response(search_query_id(1)).unwrap().rect,
        field
    );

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
    assert!(app.documents[0].search.pages.is_empty());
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
fn continuous_session_view_restores_anchor_and_clamps_shorter_document() {
    let saved = SessionView {
        page_index: 9,
        page_x: 0.25,
        page_y: 0.75,
        display: SessionDisplayMode::Continuous,
        zoom_mode: SessionZoomMode::Fixed,
        zoom: 1.5,
    };
    let mut view = ViewState::from_session(saved);

    view.clamp_to_page_count(4);
    let restored = view.to_session();

    assert_eq!(restored.page_index, 3);
    assert_eq!(restored.page_x, 0.25);
    assert_eq!(restored.page_y, 0.75);
    assert_eq!(restored.display, SessionDisplayMode::Continuous);
    assert_eq!(restored.zoom_mode, SessionZoomMode::Fixed);
    assert_eq!(restored.zoom, 1.5);
}

#[test]
fn single_page_session_view_preserves_fit_mode_and_two_axis_anchor() {
    let saved = SessionView {
        page_index: 6,
        page_x: 0.2,
        page_y: 0.8,
        display: SessionDisplayMode::SinglePage,
        zoom_mode: SessionZoomMode::FitPage,
        zoom: 0.75,
    };

    let restored = ViewState::from_session(saved).to_session();

    assert_eq!(restored.page_index, 6);
    assert_eq!(restored.page_x, 0.2);
    assert_eq!(restored.page_y, 0.8);
    assert_eq!(restored.display, SessionDisplayMode::SinglePage);
    assert_eq!(restored.zoom_mode, SessionZoomMode::FitPage);
    assert_eq!(restored.zoom, 0.75);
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
fn startup_restores_saved_session_before_opening_an_explicit_pdf() {
    let directory = tempfile::tempdir().unwrap();
    let saved = directory.path().join("saved.pdf");
    let explicit = directory.path().join("explicit.pdf");
    write_blank_pdf(&saved);
    write_blank_pdf(&explicit);
    let saved = std::fs::canonicalize(saved).unwrap();
    let explicit = std::fs::canonicalize(explicit).unwrap();
    let state = SessionState {
        tabs: vec![saved_tab(saved.clone(), 0)],
        layout: single_pane_layout(1, 0),
        ..SessionState::default()
    };
    let session_path = directory.path().join("session.json");
    SessionStore::new(session_path.clone())
        .save(&state)
        .unwrap();

    let mut app =
        PrototypeApp::from_startup(vec![explicit.clone()], SessionStore::new(session_path));

    assert_eq!(app.documents.len(), 2);
    assert_eq!(app.tabs.tabs()[0].path(), saved);
    assert_eq!(app.tabs.tabs()[1].path(), explicit);
    assert_eq!(app.active_index(), Some(1));
    assert!(app.session_restore_progress.is_some());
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
    finish_async_session_restore(&mut app);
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

#[test]
fn windows_wheel_calculation_uses_sumatra_base_and_safe_line_fallback() {
    use crate::platform::windows::wheel::{
        DEFAULT_WHEEL_SCROLL_LINES, calculate_line_scroll_speed, effective_wheel_lines,
    };

    assert_eq!(calculate_line_scroll_speed(3, 100), 48.0);
    assert_eq!(calculate_line_scroll_speed(3, 50), 24.0);
    assert_eq!(calculate_line_scroll_speed(5, 100), 80.0);
    assert_eq!(calculate_line_scroll_speed(1, 200), 32.0);
    assert_eq!(calculate_line_scroll_speed(3, 25), 12.0);
    assert_eq!(calculate_line_scroll_speed(3, 300), 144.0);
    assert_eq!(effective_wheel_lines(0), DEFAULT_WHEEL_SCROLL_LINES);
    assert_eq!(effective_wheel_lines(u32::MAX), DEFAULT_WHEEL_SCROLL_LINES);
    assert_eq!(effective_wheel_lines(1), 1);
}

#[test]
fn wheel_settings_store_defaults_round_trips_and_stays_separate_from_session() {
    use crate::domain::settings::{AppSettings, DEFAULT_WHEEL_SCROLL_SPEED_PERCENT};
    use crate::persistence::settings_store::SettingsStore;

    let directory = tempfile::tempdir().unwrap();
    let settings_path = directory.path().join("settings.json");
    let store = SettingsStore::new(settings_path.clone());

    assert_eq!(store.load().unwrap(), AppSettings::default());
    assert_eq!(
        AppSettings::default().wheel_scroll_speed,
        DEFAULT_WHEEL_SCROLL_SPEED_PERCENT
    );

    let settings = AppSettings {
        wheel_scroll_speed: 175,
        ..AppSettings::default()
    };
    store.save(&settings).unwrap();
    assert_eq!(store.load().unwrap(), settings);

    let session_path = directory.path().join("session.json");
    crate::persistence::session_store::SessionStore::new(session_path.clone())
        .save(&crate::domain::session::SessionState::default())
        .unwrap();
    let session_json = std::fs::read_to_string(session_path).unwrap();
    assert!(!session_json.contains("wheel_scroll_speed"));
    assert!(settings_path.is_file());
}

#[test]
fn invalid_wheel_settings_are_rejected_without_affecting_the_default() {
    use crate::domain::settings::AppSettings;
    use crate::persistence::settings_store::SettingsStore;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.json");
    let store = SettingsStore::new(path.clone());

    std::fs::write(&path, "not json").unwrap();
    assert!(store.load().is_err());

    std::fs::write(&path, r#"{"wheel_scroll_speed": 24}"#).unwrap();
    assert!(store.load().is_err());
    std::fs::write(&path, r#"{"wheel_scroll_speed": 301}"#).unwrap();
    assert!(store.load().is_err());
    assert_eq!(AppSettings::default().wheel_scroll_speed, 100);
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
fn diagnostics_rows_map_every_metric_to_its_header() {
    use crate::app::diagnostics::{
        ContainerCounts, DiagnosticsSnapshot, DocumentDiagnosticsSnapshot, LruSnapshot,
        header_line, render_detail_line, render_sample_line,
    };
    use crate::pdf::WorkerQueueSnapshot;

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
    let detail = render_detail_line("detail_phase", "detail_event", 67.89, &snapshot, &document);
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

#[cfg(debug_assertions)]
#[test]
fn diagnostics_phase_transition_and_cadence_are_deterministic() {
    use crate::app::diagnostics::{
        DiagnosticsPhase, DiagnosticsSnapshot, SAMPLE_INTERVAL, SamplingState, WARMUP_DURATION,
    };
    use std::time::{Duration, Instant};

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

#[cfg(debug_assertions)]
#[test]
fn diagnostics_display_stability_requires_a_visible_tile_signal() {
    use crate::app::diagnostics::{
        DisplayReadiness, DisplayRenderState, display_is_stable, display_is_unavailable,
    };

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

#[cfg(debug_assertions)]
#[test]
fn diagnostics_rss_high_water_detail_is_single_shot_until_next_threshold() {
    use crate::app::diagnostics::{RSS_DETAIL_THRESHOLD_BYTES, SAMPLE_INTERVAL, SamplingState};
    use std::time::Instant;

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
