use super::*;

// =================================================================
// 起動時のセッション復元と明示指定 PDF
// =================================================================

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

// =================================================================
// 閉じたタブの履歴と再オープン
// =================================================================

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
    app.open_document(path);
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
    app.close_flow.close_all_pending = true;

    app.restore_closed_tab();

    assert!(app.documents.is_empty());
    app.close_flow.close_all_pending = false;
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

// =================================================================
// 外部オープンと終了処理
// =================================================================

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
        .send(Ok(vec![first.clone(), second, first.clone()]))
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
    app.close_flow.window_close_pending = true;
    app.close_flow.close_confirmation = Some(CloseConfirmation {
        scope: CloseScope::Window,
        path: first,
        save_in_flight: true,
    });

    sender.send(Ok(vec![second])).unwrap();
    let request_received = app.receive_external_open_events(&egui::Context::default());

    assert!(request_received);
    assert!(!app.close_flow.window_close_pending);
    assert!(app.close_flow.close_confirmation.is_none());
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
    app.close_flow.allow_window_close = true;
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

    assert!(!app.close_flow.allow_window_close);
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
    app.close_flow.window_close_pending = true;
    app.close_flow.close_confirmation = Some(CloseConfirmation {
        scope: CloseScope::Tab,
        path: path.clone(),
        save_in_flight: false,
    });

    sender.send(Ok(Vec::new())).unwrap();
    app.receive_external_open_events(&egui::Context::default());

    assert!(!app.close_flow.window_close_pending);
    assert!(matches!(
        app.close_flow.close_confirmation.as_ref(),
        Some(confirmation)
            if confirmation.scope == CloseScope::Tab && confirmation.path == path
    ));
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
fn window_close_preserves_all_tabs_when_session_save_fails_after_printing() {
    let directory = tempfile::tempdir().unwrap();
    let first = directory.path().join("first.pdf");
    let second = directory.path().join("second.pdf");
    write_blank_pdf(&first);
    write_blank_pdf(&second);
    let session_path = directory.path().join("session.json");
    let mut app =
        PrototypeApp::from_startup(vec![first, second], SessionStore::new(session_path.clone()));
    finish_async_document_opens(&mut app);
    let original_session = app.current_session();
    assert_eq!(original_session.tabs.len(), 2);
    std::fs::create_dir(&session_path).unwrap();

    let context = egui::Context::default();
    let mut close_input = egui::RawInput::default();
    close_input
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .events
        .push(egui::ViewportEvent::Close);

    app.documents[0].print_in_flight = true;
    app.request_close_all();
    assert!(app.close_flow.close_all_pending);
    let _ = context.run_ui(close_input.clone(), |ui| {
        app.handle_window_close(ui.ctx(), false);
    });
    assert!(app.close_flow.session_close_failure.is_none());

    app.documents[0].print_in_flight = false;
    app.resume_pending_closes(&context);
    let message = app.close_flow.session_close_failure.clone().unwrap();
    assert!(!app.close_flow.allow_window_close);
    assert_eq!(app.current_session().tabs, original_session.tabs);

    app.apply_session_close_decision(SessionCloseDecision::Cancel, message, &context);
    app.resume_pending_closes(&context);
    assert!(!app.close_flow.is_active());
    assert_eq!(app.current_session().tabs, original_session.tabs);

    let _ = context.run_ui(close_input, |ui| {
        app.handle_window_close(ui.ctx(), false);
    });
    let message = app.close_flow.session_close_failure.clone().unwrap();
    std::fs::remove_dir(&session_path).unwrap();
    app.apply_session_close_decision(SessionCloseDecision::Retry, message, &context);
    assert!(app.close_flow.allow_window_close);
    let saved = SessionStore::new(session_path).load().unwrap().unwrap();
    assert_eq!(saved.tabs, original_session.tabs);
    assert_eq!(saved.layout, original_session.layout);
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
    app.close_flow.window_close_pending = true;
    app.prompt_next_window_document(&egui::Context::default());

    let saved = SessionStore::new(session_path).load().unwrap().unwrap();
    assert!(saved.restore_enabled);
    assert!(app.close_flow.window_close_pending);
    assert!(!app.close_flow.allow_window_close);
    finish_async_session_restore(&mut app);
}

// =================================================================
// 非アクティブ文書のサスペンド
// =================================================================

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
