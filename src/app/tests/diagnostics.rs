use super::*;

// =================================================================
// 再描画の待機時間と測定値の採取
// =================================================================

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

// =================================================================
// 初回表示の診断と描画失敗の記録
// =================================================================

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
    tab.tile_state.wanted.insert(key);
    if visible {
        tab.tile_state.visible.insert(key);
    }
    tab.tile_state.pending.insert(key, request);
    key
}

#[cfg(debug_assertions)]
fn pending_visible_tile_request(app: &mut PrototypeApp) -> TileRequest {
    let generation = app.documents[0].tile_state.generation;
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
        .tile_state
        .visible
        .iter()
        .next()
        .copied()
        .unwrap();
    let tab = &mut app.documents[0];
    let new_key = TileCacheKey::from_request(tab.document_id, &request);
    tab.tile_state.wanted.remove(&old_key);
    tab.tile_state.visible.remove(&old_key);
    tab.tile_state.pending.remove(&old_key);
    tab.tile_state.wanted.insert(new_key);
    tab.tile_state.visible.insert(new_key);
    tab.tile_state.pending.insert(new_key, request);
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
    let generation = app.documents[0].tile_state.generation;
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

    assert!(
        app.documents[0]
            .tile_state
            .cache
            .contains_key(&successful_key)
    );
    assert!(app.documents[0].tile_state.pending.is_empty());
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
    let generation = app.documents[0].tile_state.generation;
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
    assert!(
        app.documents[0]
            .tile_state
            .pending
            .contains_key(&current_key)
    );
    assert!(!app.documents[0].tile_state.pending.contains_key(&stale_key));
    assert_eq!(
        app.documents[0].initial_display_render,
        DisplayRenderState::Pending
    );
    app.sample_diagnostics();
    assert_eq!(app.diagnostics.phase(), DiagnosticsPhase::Startup);
}

// =================================================================
// エラーと警告の表示
// =================================================================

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
