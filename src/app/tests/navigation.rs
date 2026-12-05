use super::*;
use crate::app::document_view::SINGLE_PAGE_EDGE_TOLERANCE_POINTS;
use crate::app::navigation::{
    clamp_scroll_offset, scroll_area_state_id, single_page_geometry, single_page_wheel_steps,
};
use crate::domain::selection::{PageLink, PageLinkTarget, PageQuad};
use eframe::egui::LayerId;

// =================================================================
// コピーの入力とキーリピート
// =================================================================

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

// =================================================================
// ホイールによる表示位置とページの移動
// =================================================================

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

// =================================================================
// タブと分割ペインの表示・入力先
// =================================================================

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

// =================================================================
// 矢印キーによる移動と入力先
// =================================================================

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
            4 => app.close_flow.session_close_failure = Some("保存失敗".to_owned()),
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

// =================================================================
// PDF リンクのクリックとページ番号入力
// =================================================================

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
