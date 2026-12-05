use super::*;

use crate::domain::lifecycle::external_reload_is_ready;
use crate::domain::selection::PageQuad;
use mupdf::Size;
use mupdf::pdf::PdfDocument;

// =================================================================
// ファイルの置換と同一性の判定
// =================================================================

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

// =================================================================
// 停止中の文書の再オープン
// =================================================================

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
    let old_view_generation = tab.tile_state.generation;
    let old_thumbnail_generation = tab.thumbnail_generation;
    let old_highlight_generation = tab.highlight_index.generation;
    tab.suspend();
    tab.external_candidate = Some((current, 2));
    tab.resume_expected_version = Some(current);

    app.apply_external_poll_action(0, path, ExternalPollAction::Resume((current, 2)));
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
    assert_ne!(tab.tile_state.generation, old_view_generation);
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

// =================================================================
// 競合時の再読込と編集内容の保護
// =================================================================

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
    let render_generation = tab.tile_state.generation;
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
    assert_ne!(tab.tile_state.generation, render_generation);
    assert_ne!(tab.thumbnail_generation, thumbnail_generation);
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

// =================================================================
// 競合時の別名保存
// =================================================================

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
