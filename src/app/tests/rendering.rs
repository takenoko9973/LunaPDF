use super::*;

use crate::app::navigation::single_page_geometry;
use crate::app::rendering::tile_specs_intersecting_viewport;
use crate::render::tiles::TileGrid;
use crate::ui::viewport::tile_rect_for_page;

// =================================================================
// Fit の表示範囲と描画世代の更新
// =================================================================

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
                tile_rect_for_page(
                    metrics.page_content_rect,
                    grid.pixel_width(),
                    grid.pixel_height(),
                    *rightmost
                )
                .right(),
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
    let generation = tab.tile_state.generation;

    tab.defer_fit_render(1.1, ZoomMode::FitWidth, now);
    assert_eq!(tab.view.zoom, 1.1);
    assert_eq!(tab.tile_state.generation, generation);
    assert!(tab.tile_state.fit_render_deadline.is_some());
    let first_deadline = now + debounce_delay;
    assert!(!tab.commit_deferred_fit_render(first_deadline - before_deadline));

    let second_resize_at = now + debounce_delay / 2;
    tab.defer_fit_render(1.2, ZoomMode::FitWidth, second_resize_at);
    assert_eq!(tab.view.zoom, 1.2);
    assert_eq!(tab.tile_state.generation, generation);
    assert!(!tab.commit_deferred_fit_render(first_deadline));
    let latest_deadline = second_resize_at + debounce_delay;
    assert!(!tab.commit_deferred_fit_render(latest_deadline - before_deadline));
    assert!(tab.commit_deferred_fit_render(latest_deadline));
    assert_eq!(tab.tile_state.generation, generation.wrapping_add(1));
    assert!(tab.tile_state.fit_render_deadline.is_none());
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
        generation: tab.tile_state.generation,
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
    tab.tile_state.pending.insert(key, request);
    tab.tile_state.wanted.insert(key);
    tab.tile_state.visible.insert(key);

    tab.defer_fit_render(1.1, ZoomMode::FitWidth, now);

    assert!(tab.tile_state.pending.is_empty());
    assert!(tab.tile_state.wanted.is_empty());
    assert!(tab.tile_state.visible.is_empty());
    assert!(!tile_result_is_current(
        true,
        key,
        request.generation,
        tab.tile_state.generation,
        Some(request.expected_revision),
        &tab.tile_state.wanted,
    ));
}

#[test]
fn fixed_zoom_resize_does_not_schedule_a_fit_render_invalidation() {
    let tab = DocumentTab::new(1, PathBuf::from("missing.pdf"), 0, None);
    let generation = tab.tile_state.generation;
    let bounds = crate::domain::document::PageRect {
        x0: 0.0,
        y0: 0.0,
        x1: 1_280.0,
        y1: 720.0,
    };

    assert!(
        PrototypeApp::fit_zoom_for_page(bounds, Vec2::new(800.0, 600.0), ZoomMode::Fixed).is_none()
    );
    assert_eq!(tab.tile_state.generation, generation);
    assert!(tab.tile_state.fit_render_deadline.is_none());
}

#[test]
fn hidden_fit_render_deadline_does_not_schedule_repaints() {
    let now = Instant::now();
    let mut documents = vec![
        DocumentTab::new(1, PathBuf::from("hidden.pdf"), 0, None),
        DocumentTab::new(2, PathBuf::from("visible.pdf"), 0, None),
    ];
    documents[0].tile_state.fit_render_deadline = Some(now);

    assert_eq!(earliest_visible_fit_render_deadline(&documents, &[1]), None);

    documents[1].tile_state.fit_render_deadline = Some(now + Duration::from_millis(125));
    assert_eq!(
        earliest_visible_fit_render_deadline(&documents, &[1]),
        Some(now + Duration::from_millis(125))
    );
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
    let generation = tab.tile_state.generation;

    tab.jump_to_page(1);

    assert_eq!(tab.view.current_page, 1);
    assert_eq!(tab.tile_state.generation, generation);
}

// =================================================================
// タイルとサムネイルの失敗追跡
// =================================================================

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
        generation: tab.tile_state.generation,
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
    tab.tile_state.pending.insert(failed_key, failed_request);
    tab.tile_state.pending.insert(other_key, other_request);
    assert!(tab.has_active_work());

    app.receive_render_failure(0, failed_request);
    assert!(
        !app.documents[0]
            .tile_state
            .pending
            .contains_key(&failed_key)
    );
    assert!(app.documents[0].tile_state.pending.contains_key(&other_key));
    assert!(app.documents[0].has_active_work());

    app.receive_render_failure(0, other_request);
    assert!(app.documents[0].tile_state.pending.is_empty());
    assert!(!app.documents[0].has_active_work());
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

// =================================================================
// ページ情報の要求追跡と結果の採否
// =================================================================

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
