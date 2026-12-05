use super::navigation::{
    AutoscrollOffsets, MAX_ZOOM, MIN_ZOOM, NavigationArrow, adjacent_page_index,
    clamp_scroll_offset, normalized_page_point, paint_autoscroll_marker, pointer_over_any_rect,
    scroll_area_state_id, single_page_centered_offset, single_page_geometry,
    single_page_wheel_steps, update_autoscroll,
};
use super::rendering::{paint_page_tiles, single_page_tile_requests, tile_requests_for_page};
use super::*;
use crate::domain::document::PageRect;
use crate::domain::selection::PageLinkTarget;
use crate::domain::tabs::SplitGroupId;
use crate::ui::annotation_editor::annotation_overlay_rect;
use crate::ui::tabs::{paint_tab_drag_preview, tab_reveal_for_selection_change};
use crate::ui::viewport::{
    PageCursorTarget, PageInteraction, PageInteractionInput, pdf_cursor_icon,
};
use crate::ui::workspace::{SplitRects, split_rects};

// パネルサイズが確定する過程ではサブピクセル丸めで Fit モードが変化しうる。
// 0.1% 未満の差を無視し、見た目が同じ連続フレームで全ページを無効化しない。
const ZOOM_CHANGE_EPSILON: f32 = 0.001;

// 1 論理ポイントで PAGE_GAP と ScrollArea の小数丸めを吸収するが、可視ページの
// 内容を飛ばすには小さすぎる。
pub(super) const SINGLE_PAGE_EDGE_TOLERANCE_POINTS: f32 = 1.0;

#[derive(Clone, Copy)]
struct PageInputOverlay {
    suppress_annotation_hover: bool,
    excluded_rect: Option<Rect>,
}

impl PrototypeApp {
    // =================================================================
    // 中央ペインと分割表示
    // =================================================================
    pub(super) fn central_panel(
        &mut self,
        root_ui: &mut egui::Ui,
        tab_bar: Option<&TabBarOutput>,
    ) -> Rect {
        let mut focused_pdf_rect = Rect::NOTHING;
        egui::CentralPanel::default().show(root_ui, |ui| {
            if self.documents.is_empty() {
                ui.centered_and_justified(|ui| {
                    ui.label("PDFをこのウィンドウへドロップしてください");
                });
                return;
            }

            let available = ui.available_rect_before_wrap();
            let visible_tabs = self.tabs.visible_tab_ids();
            let active_split = self.tabs.active_split().cloned();
            let (pane_rects, split_layout) = if let Some(group) = &active_split {
                let split = split_rects(available, group.ratio(), group.direction());
                (
                    split.panes.to_vec(),
                    Some((group.id(), group.direction(), split)),
                )
            } else {
                (vec![available], None)
            };

            let (zoom_modifier, configured_line_scroll_speed) = ui.ctx().memory(|memory| {
                let input_options = &memory.options.input_options;
                (input_options.zoom_modifier, input_options.line_scroll_speed)
            });
            let (
                press_origin,
                hover_position,
                pointer_navigation,
                raw_events,
                raw_zoom_delta,
                multi_touch_active,
            ) = ui.input(|input| {
                let wheel_input = input
                    .events
                    .iter()
                    .any(|event| matches!(event, Event::MouseWheel { .. }));
                let raw_events = input.raw.events.clone();
                let raw_zoom_delta = input.zoom_delta();
                (
                    input.pointer.press_origin(),
                    input.pointer.hover_pos(),
                    wheel_input || (raw_zoom_delta - 1.0).abs() > f32::EPSILON,
                    raw_events,
                    raw_zoom_delta,
                    input.multi_touch().is_some(),
                )
            });
            let zoom_delta = self.correct_ctrl_line_zoom_delta(
                &raw_events,
                raw_zoom_delta,
                multi_touch_active,
                zoom_modifier,
                configured_line_scroll_speed,
            );
            let pointer =
                press_origin.or_else(|| pointer_navigation.then_some(hover_position).flatten());
            let foreground_owns_pointer = pointer.is_some_and(|pointer| {
                foreground_layer_blocks_pane_input(ui.ctx().layer_id_at(pointer))
            });
            let pointer_side = (!foreground_owns_pointer)
                .then(|| {
                    pointer.and_then(|pointer| {
                        pane_rects.iter().position(|rect| rect.contains(pointer))
                    })
                })
                .flatten()
                .and_then(|index| match index {
                    0 => Some(SplitSide::First),
                    1 => Some(SplitSide::Second),
                    _ => None,
                });
            if let Some(side) = pointer_side {
                self.focus_side(side);
            }
            if (zoom_delta - 1.0).abs() > f32::EPSILON && !foreground_owns_pointer {
                self.zoom_by(zoom_delta);
            }
            let keyboard = self.handle_arrow_navigation(ui.ctx());
            let keyboard_tab = self.tabs.active_tab_id();

            if let Some((group_id, direction, split)) = split_layout {
                self.separator(ui, available, group_id, direction, split);
            }

            let mut outputs = Vec::with_capacity(visible_tabs.len());
            for (index, (tab_id, pane_rect)) in visible_tabs.into_iter().zip(pane_rects).enumerate()
            {
                let side = if index == 0 {
                    SplitSide::First
                } else {
                    SplitSide::Second
                };
                ui.scope_builder(
                    UiBuilder::new()
                        .id_salt(("document-pane", side))
                        .max_rect(pane_rect),
                    |pane_ui| {
                        self.document_view(
                            pane_ui,
                            side,
                            tab_id,
                            keyboard.filter(|_| keyboard_tab == Some(tab_id)),
                        )
                    },
                );
                outputs.push(PaneUiOutput {
                    side,
                    tab_id,
                    pdf_rect: pane_rect,
                });
                if self.tabs.active_tab_id() == Some(tab_id) {
                    focused_pdf_rect = pane_rect;
                }
            }

            self.paint_pdf_drop_feedback(ui, tab_bar, &outputs);
            if let Some(drag) = self.tab_drag {
                paint_tab_drag_preview(ui, &self.tabs, drag.source);
            }
            self.finish_tab_drag(ui, tab_bar, &outputs);
            ui.allocate_rect(available, Sense::hover());
        });
        focused_pdf_rect
    }

    fn separator(
        &mut self,
        ui: &mut egui::Ui,
        available: Rect,
        group_id: SplitGroupId,
        direction: SplitDirection,
        split: SplitRects,
    ) {
        let response = ui
            .interact(
                split.separator,
                ui.id().with("document-pane-separator"),
                Sense::drag(),
            )
            .on_hover_cursor(match direction {
                SplitDirection::Horizontal => egui::CursorIcon::ResizeHorizontal,
                SplitDirection::Vertical => egui::CursorIcon::ResizeVertical,
            });
        let color = if response.dragged() || response.hovered() {
            ui.visuals().widgets.hovered.bg_fill
        } else {
            ui.visuals().widgets.inactive.bg_fill
        };
        ui.painter().rect_filled(split.separator, 0.0, color);
        if response.dragged_by(PointerButton::Primary)
            && let Some(pointer) = response.interact_pointer_pos()
        {
            let ratio = match direction {
                SplitDirection::Horizontal => {
                    let extent = (available.width() - split.separator.width()).max(1.0);
                    (pointer.x - available.left()) / extent
                }
                SplitDirection::Vertical => {
                    let extent = (available.height() - split.separator.height()).max(1.0);
                    (pointer.y - available.top()) / extent
                }
            };
            let _applied = self.tabs.set_split_ratio(group_id, ratio.clamp(0.1, 0.9));
        } else if self
            .tabs
            .split_group(group_id)
            .is_some_and(|group| group.ratio() != split.ratio)
        {
            // ウィンドウ縮小でpoint最小寸法へclampした比率を保存し、拡大時に操作不能な寸法へ戻さない。
            let _applied = self.tabs.set_split_ratio(group_id, split.ratio);
        }
    }

    fn document_view(
        &mut self,
        ui: &mut egui::Ui,
        side: SplitSide,
        tab_id: TabId,
        keyboard: Option<NavigationArrow>,
    ) {
        let index = self
            .tabs
            .tab_registry_index(tab_id)
            .expect("selected pane tab must exist in document registry");
        if self.documents[index].state == DocumentState::Opening {
            ui.centered_and_justified(|ui| ui.spinner());
            return;
        }
        if self.documents[index].state == DocumentState::Error {
            ui.centered_and_justified(|ui| {
                ui.colored_label(
                    Color32::LIGHT_RED,
                    self.documents[index]
                        .error
                        .as_deref()
                        .unwrap_or("PDF文書ワーカーが停止しました"),
                );
            });
            return;
        }
        if self.documents[index].state == DocumentState::Suspended
            && self.documents[index].error.is_some()
        {
            ui.centered_and_justified(|ui| {
                ui.colored_label(
                    Color32::LIGHT_RED,
                    self.documents[index]
                        .error
                        .as_deref()
                        .unwrap_or("PDFの再開を待っています"),
                );
            });
            return;
        }
        if self.documents[index].info.is_none() {
            return;
        }

        let pixels_per_point = ui.ctx().pixels_per_point();
        if self.documents[index]
            .view
            .update_render_density(pixels_per_point)
        {
            self.documents[index].invalidate_rendering();
        }
        self.update_fit_zoom(index, ui.available_size());
        match self.documents[index].view.display_mode {
            DisplayMode::Continuous => self.continuous_view(ui, side, index, keyboard),
            DisplayMode::SinglePage => self.single_page_view(ui, side, index, keyboard),
        }
    }

    // =================================================================
    // Fit ズーム
    // =================================================================
    fn update_fit_zoom(&mut self, index: usize, available: Vec2) {
        let tab = &mut self.documents[index];
        let Some(info) = &tab.info else {
            return;
        };
        let Some(bounds) = info.page_bounds.get(tab.view.current_page) else {
            return;
        };
        let Some(desired) = Self::fit_zoom_for_page(*bounds, available, tab.view.zoom_mode) else {
            return;
        };

        let now = Instant::now();
        if (tab.view.zoom - desired).abs() > ZOOM_CHANGE_EPSILON {
            let mode = tab.view.zoom_mode;
            tab.defer_fit_render(desired, mode, now);
        }
        tab.commit_deferred_fit_render(now);
    }

    /// 現在のビューポートから Fit ズームを計算し、リサイズ時の無効化をテスト可能にする。
    pub(super) fn fit_zoom_for_page(
        bounds: PageRect,
        available: Vec2,
        zoom_mode: ZoomMode,
    ) -> Option<f32> {
        let usable_width = (available.x - PAGE_GAP * 2.0).max(1.0);
        let usable_height = (available.y - PAGE_GAP * 2.0).max(1.0);
        let desired = match zoom_mode {
            ZoomMode::Fixed => return None,
            ZoomMode::FitWidth => usable_width / bounds.width(),
            ZoomMode::FitPage => {
                (usable_width / bounds.width()).min(usable_height / bounds.height())
            }
        }
        .clamp(MIN_ZOOM, MAX_ZOOM);
        Some(desired)
    }

    // =================================================================
    // 連続表示の描画とスクロール
    // =================================================================
    fn continuous_view(
        &mut self,
        ui: &mut egui::Ui,
        side: SplitSide,
        index: usize,
        keyboard: Option<NavigationArrow>,
    ) {
        if self.documents[index].view.autoscroll.is_some() {
            // 停止入力を受けるまで autoscroll がナビゲーションを所有するため、古い主ジェスチャーを
            // アンカーと同時に残してはならない。
            self.viewports
                .entry(side)
                .or_default()
                .cancel_primary_interaction();
        }
        let overlay = self.page_input_overlay(ui, index);
        let pixels_per_point = ui.ctx().pixels_per_point();
        let viewport_size = ui.available_size();
        let viewport = self.viewports.entry(side).or_default();
        let gpu_lru = &mut self.gpu_lru;
        let tab = &mut self.documents[index];
        let info = tab.info.as_ref().expect("checked before drawing");
        let path = info.path.clone();
        let revision = info.revision;
        let page_count = info.page_bounds.len();
        let (content_width, layout) =
            tab.continuous_layout
                .get(&info.page_bounds, revision, tab.view.zoom, viewport_size.x);
        let jump_offset = if let Some(page) = tab.view.scroll_to_page.take() {
            tab.view.restore_anchor = None;
            layout
                .placement(page)
                .map(|placement| Vec2::new(0.0, placement.y))
        } else {
            tab.view.restore_anchor.take().and_then(|anchor| {
                layout
                    .centered_offset(anchor, viewport_size.x, viewport_size.y)
                    .map(|(x, y)| Vec2::new(x, y))
            })
        };
        let autoscroll_offset = tab
            .view
            .autoscroll
            .and_then(|autoscroll| autoscroll.requested_offset);
        let pan_offset = tab.view.pan_requested_offset.take();
        let scroll_id = scroll_area_state_id(ui, ("continuous-pdf", &path));
        let starting_offset = egui::scroll_area::State::load(ui.ctx(), scroll_id)
            .map(|state| state.offset)
            .unwrap_or(Vec2::ZERO);
        let mut scroll_area = egui::ScrollArea::both()
            .id_salt(("continuous-pdf", &path))
            .auto_shrink([false, false]);
        if let Some(offset) = jump_offset.or(pan_offset).or(autoscroll_offset) {
            scroll_area = scroll_area.scroll_offset(offset);
        }

        let mut page_interaction = PageInteraction::default();
        let mut page_screen_rects = Vec::new();
        let mut output = scroll_area.show_viewport(ui, |ui, visible_viewport| {
            ui.set_min_size(Vec2::new(content_width, layout.total_height()));
            let visible_text_pages =
                layout.visible_pages(visible_viewport.min.y..visible_viewport.max.y, 0.0);
            tab.prepare_text_snapshots(visible_text_pages.clone(), revision);
            tab.prepare_annotation_pages(visible_text_pages, revision);
            // 1 ビューポート分を先読みして通常のホイールスクロールを滑らかにし、共有バイト LRU で
            // 厳密なメモリ上限を確保する。
            let wanted_pages = layout.visible_pages(
                visible_viewport.min.y..visible_viewport.max.y,
                visible_viewport.height(),
            );
            if !tab.fit_render_is_debounced() {
                let mut requests = Vec::new();
                for page_index in wanted_pages.clone() {
                    let Some(placement) = layout.placement(page_index) else {
                        continue;
                    };
                    let page_content_rect = Rect::from_min_size(
                        Pos2::new(placement.x, placement.y),
                        Vec2::new(placement.width, placement.height),
                    );
                    let Some(mut page_requests) = tile_requests_for_page(
                        tab,
                        page_index,
                        tab.info
                            .as_ref()
                            .expect("checked before drawing")
                            .page_bounds[page_index],
                        page_content_rect,
                        visible_viewport,
                        pixels_per_point,
                    ) else {
                        continue;
                    };
                    requests.append(&mut page_requests);
                }
                tab.prepare_tiles(requests);
            }

            for page_index in wanted_pages {
                let Some(placement) = layout.placement(page_index) else {
                    continue;
                };
                let screen_rect = Rect::from_min_size(
                    ui.max_rect().min + Vec2::new(placement.x, placement.y),
                    Vec2::new(placement.width, placement.height),
                );
                page_screen_rects.push(screen_rect);
                let interaction =
                    paint_placed_page(ui, tab, gpu_lru, viewport, page_index, screen_rect, overlay);
                if interaction.completed_drag.is_some() {
                    page_interaction.completed_drag = interaction.completed_drag;
                }
                if interaction.clicked_link.is_some() {
                    page_interaction.clicked_link = interaction.clicked_link;
                }
                if interaction.annotation_action.is_some() {
                    page_interaction.annotation_action = interaction.annotation_action;
                }
                if interaction.pan_delta.is_some() {
                    page_interaction.pan_delta = interaction.pan_delta;
                }
                if interaction.cursor_target.is_some() {
                    page_interaction.cursor_target = interaction.cursor_target;
                }
                page_interaction.clear_selection |= interaction.clear_selection;
            }
        });

        let maximum_offset = (output.content_size - output.inner_rect.size()).max(Vec2::ZERO);
        let other_position_owner = jump_offset.or(pan_offset).or(autoscroll_offset).is_some()
            || ui.input(|input| {
                input
                    .raw
                    .events
                    .iter()
                    .any(|event| matches!(event, Event::MouseWheel { .. } | Event::Zoom(_)))
            });
        if other_position_owner
            || tab
                .view
                .continuous_arrow_position
                .is_some_and(|(page, offset)| {
                    page != tab.view.current_page || (offset - output.state.offset).length() > 0.01
                })
        {
            tab.view.continuous_arrow_position = None;
        }
        if tab.view.continuous_arrow_position.is_none()
            && keyboard.is_none()
            && let Some(page) = layout.page_at_y(output.state.offset.y + 1.0)
        {
            tab.view.current_page = page;
        }
        if !other_position_owner && let Some(keyboard) = keyboard {
            let page = tab.view.current_page;
            let placement = layout.placement(page).expect("current page exists");
            let rect = Rect::from_min_size(
                Pos2::new(placement.x, placement.y),
                Vec2::new(placement.width, placement.height),
            );
            let axis = keyboard.axis;
            let viewport_size = output.inner_rect.size();
            // 連続表示の文書offsetを、選択ページの余白を含む範囲へ限定する。
            let minimum = (rect.min.to_vec2() - Vec2::splat(PAGE_GAP)).max(Vec2::ZERO);
            let maximum = (rect.max.to_vec2() + Vec2::splat(PAGE_GAP) - viewport_size)
                .max(minimum)
                .min(maximum_offset);
            let minimum = minimum.min(maximum_offset);
            let at_edge = if keyboard.direction > 0 {
                starting_offset[axis] >= maximum[axis] - SINGLE_PAGE_EDGE_TOLERANCE_POINTS
            } else {
                starting_offset[axis] <= minimum[axis] + SINGLE_PAGE_EDGE_TOLERANCE_POINTS
            };
            let fits = rect.size()[axis] <= viewport_size[axis];
            if self.arrow_navigation.crosses_page(keyboard, fits, at_edge) {
                if let Some(target) = adjacent_page_index(page, page_count, keyboard.direction) {
                    let center = normalized_page_point(
                        rect,
                        (output.state.offset + viewport_size / 2.0).to_pos2(),
                    );
                    let anchor = keyboard.edge_anchor(center);
                    let target_rect = layout.placement(target).expect("adjacent page exists");
                    let target_min = Vec2::new(target_rect.x, target_rect.y);
                    let target_size = Vec2::new(target_rect.width, target_rect.height);
                    let mut offset = target_min + target_size * anchor - viewport_size / 2.0;
                    offset[axis] = if keyboard.direction > 0 {
                        target_min[axis] - PAGE_GAP
                    } else {
                        target_min[axis] + target_size[axis] + PAGE_GAP - viewport_size[axis]
                    };
                    output.state.offset = clamp_scroll_offset(offset, maximum_offset);
                    tab.set_page_index(target);
                }
            } else if !fits {
                output.state.offset[axis] = (output.state.offset[axis]
                    + keyboard.direction as f32 * 40.0)
                    .clamp(minimum[axis], maximum[axis]);
            }
            output.state.store(ui.ctx(), output.id);
            tab.view.continuous_arrow_position = Some((tab.view.current_page, output.state.offset));
            ui.ctx().request_repaint();
        }
        let viewport_center = output.state.offset + output.inner_rect.size() / 2.0;
        tab.view.center_anchor = if tab.view.continuous_arrow_position.is_some() {
            // 小ページが複数見える場合も、矢印が選択したページをidleで上書きしない。
            layout.placement(tab.view.current_page).map(|placement| {
                let center = normalized_page_point(
                    Rect::from_min_size(
                        Pos2::new(placement.x, placement.y),
                        Vec2::new(placement.width, placement.height),
                    ),
                    viewport_center.to_pos2(),
                );
                PageAnchor {
                    page_index: tab.view.current_page,
                    page_x_fraction: center.x,
                    page_y_fraction: center.y,
                }
            })
        } else {
            layout.anchor_at(viewport_center.x, viewport_center.y)
        };
        let excluded_rects = overlay.excluded_rect.as_slice();
        let background_interaction = viewport.interact_background(
            ui,
            output.inner_rect,
            &page_screen_rects,
            excluded_rects,
            tab.selection.is_some(),
        );
        let pan_delta = page_interaction
            .pan_delta
            .or(background_interaction.pan_delta);
        page_interaction.cursor_target = page_interaction
            .cursor_target
            .or(background_interaction.cursor_target);
        page_interaction.clear_selection |= background_interaction.clear_selection;
        if let Some(delta) = pan_delta {
            let requested_offset = output.state.offset - delta;
            tab.view.pan_requested_offset =
                Some(clamp_scroll_offset(requested_offset, maximum_offset));
        }
        let autoscroll_frame = update_autoscroll(
            ui.ctx(),
            &mut tab.view,
            output.inner_rect,
            excluded_rects,
            ui.layer_id(),
            AutoscrollOffsets {
                current: output.state.offset,
                maximum: maximum_offset,
            },
            viewport.primary_interaction_in_progress(),
        );
        let autoscroll_active = autoscroll_frame.is_some();
        if let Some(frame) = autoscroll_frame {
            paint_autoscroll_marker(ui, output.inner_rect, frame.anchor);
        }
        apply_page_cursor(
            ui.ctx(),
            page_interaction.cursor_target,
            autoscroll_active,
            viewport.blank_pan_in_progress(),
            excluded_rects,
        );
        self.finish_page_interaction(ui.ctx(), index, revision, page_interaction);
    }

    // =================================================================
    // 単ページ表示の描画とスクロール
    // =================================================================
    pub(super) fn single_page_view(
        &mut self,
        ui: &mut egui::Ui,
        side: SplitSide,
        index: usize,
        keyboard: Option<NavigationArrow>,
    ) {
        let overlay = self.page_input_overlay(ui, index);
        let pixels_per_point = ui.ctx().pixels_per_point();
        let viewport = self.viewports.entry(side).or_default();
        let gpu_lru = &mut self.gpu_lru;
        let tab = &mut self.documents[index];
        let info = tab.info.as_ref().expect("checked before drawing");
        let path = info.path.clone();
        let revision = info.revision;
        let page_count = info.page_bounds.len();
        let page_index = tab.view.current_page;
        let bounds = info.page_bounds[page_index];
        let viewport_size = ui.available_size();
        let geometry = single_page_geometry(bounds, tab.view.zoom, viewport_size);
        let content_size = geometry.content_size;
        let page_content_rect = geometry.page_rect;
        let restored_offset = tab.view.restore_single_anchor.take().map(|anchor| {
            single_page_centered_offset(page_content_rect, anchor, viewport_size, content_size)
        });
        let maximum_offset = (content_size - viewport_size).max(Vec2::ZERO);
        let scroll_id = scroll_area_state_id(ui, ("single-pdf", &path));
        let stored_offset = egui::scroll_area::State::load(ui.ctx(), scroll_id)
            .map(|state| state.offset)
            .unwrap_or(Vec2::ZERO);
        let starting_offset =
            clamp_scroll_offset(restored_offset.unwrap_or(stored_offset), maximum_offset);
        let was_at_top = starting_offset.y <= SINGLE_PAGE_EDGE_TOLERANCE_POINTS;
        let was_at_bottom =
            starting_offset.y >= maximum_offset.y - SINGLE_PAGE_EDGE_TOLERANCE_POINTS;
        let page_fits_vertically = maximum_offset.y <= SINGLE_PAGE_EDGE_TOLERANCE_POINTS;
        let pan_offset = tab.view.pan_requested_offset.take();
        let mut interaction = PageInteraction::default();
        let mut page_screen_rect = None;
        let mut scroll_area = egui::ScrollArea::both()
            .id_salt(("single-pdf", &path))
            .auto_shrink([false, false]);
        if let Some(offset) = restored_offset.or(pan_offset) {
            scroll_area = scroll_area.scroll_offset(offset);
        }
        let mut output = scroll_area.show_viewport(ui, |ui, visible_viewport| {
            ui.set_min_size(content_size);
            tab.prepare_text_snapshots(std::iter::once(page_index), revision);
            tab.prepare_annotation_pages(std::iter::once(page_index), revision);
            let screen_rect = Rect::from_min_size(
                ui.max_rect().min + page_content_rect.min.to_vec2(),
                page_content_rect.size(),
            );
            page_screen_rect = Some(screen_rect);
            if !tab.fit_render_is_debounced() {
                let page_bounds = &tab
                    .info
                    .as_ref()
                    .expect("checked before drawing")
                    .page_bounds;
                let requests = single_page_tile_requests(
                    tab,
                    page_bounds,
                    page_index,
                    page_content_rect,
                    visible_viewport,
                    viewport_size,
                    pixels_per_point,
                );
                tab.prepare_tiles(requests);
            }
            interaction =
                paint_placed_page(ui, tab, gpu_lru, viewport, page_index, screen_rect, overlay);
        });

        let maximum_output_offset =
            (output.content_size - output.inner_rect.size()).max(Vec2::ZERO);
        let mut keyboard_page_delta = 0;
        if pan_offset.is_none()
            && let Some(keyboard) = keyboard
        {
            // 平滑化スクロールの残留による端到達を、押し始めから端だったことにしない。
            let keyboard_start = clamp_scroll_offset(
                restored_offset.unwrap_or(stored_offset),
                maximum_output_offset,
            );
            let axis = keyboard.axis;
            let at_edge = if keyboard.direction > 0 {
                keyboard_start[axis]
                    >= maximum_output_offset[axis] - SINGLE_PAGE_EDGE_TOLERANCE_POINTS
            } else {
                keyboard_start[axis] <= SINGLE_PAGE_EDGE_TOLERANCE_POINTS
            };
            let fits = page_content_rect.size()[axis] <= output.inner_rect.size()[axis];
            if self.arrow_navigation.crosses_page(keyboard, fits, at_edge) {
                keyboard_page_delta = keyboard.direction;
            } else if !fits {
                output.state.offset[axis] = (output.state.offset[axis]
                    + keyboard.direction as f32 * 40.0)
                    .clamp(0.0, maximum_output_offset[axis]);
                output.state.store(ui.ctx(), output.id);
                ui.ctx().request_repaint();
            }
        }
        let viewport_center = output.state.offset + output.inner_rect.size() / 2.0;
        tab.view.single_center_anchor = Some(normalized_page_point(
            page_content_rect,
            viewport_center.to_pos2(),
        ));

        let (raw_events, pointer_position, now) = ui.ctx().input(|input| {
            (
                input.raw.events.clone(),
                input.pointer.hover_pos(),
                input.time,
            )
        });
        let pointer_over_view = pointer_position.is_some_and(|position| {
            output.inner_rect.contains(position)
                && overlay
                    .excluded_rect
                    .is_none_or(|rect| !rect.contains(position))
        });
        let wheel_page_delta = single_page_wheel_steps(
            &raw_events,
            pointer_over_view,
            was_at_top,
            was_at_bottom,
            page_fits_vertically,
            now,
            &mut tab.view.single_wheel,
        );

        let excluded_rects = overlay.excluded_rect.as_slice();
        let background_interaction = viewport.interact_background(
            ui,
            output.inner_rect,
            page_screen_rect.as_slice(),
            excluded_rects,
            tab.selection.is_some(),
        );
        interaction.cursor_target = interaction
            .cursor_target
            .or(background_interaction.cursor_target);
        let pan_delta = interaction.pan_delta.or(background_interaction.pan_delta);
        if let Some(delta) = pan_delta {
            let requested_offset = output.state.offset - delta;
            tab.view.pan_requested_offset =
                Some(clamp_scroll_offset(requested_offset, maximum_output_offset));
        }
        let page_delta = if wheel_page_delta != 0 {
            wheel_page_delta
        } else {
            keyboard_page_delta
        };
        if page_delta != 0
            && let Some(target) = adjacent_page_index(page_index, page_count, page_delta)
        {
            let center = tab.view.single_center_anchor.unwrap_or(Vec2::splat(0.5));
            let anchor = if wheel_page_delta == 0 {
                keyboard
                    .expect("keyboard page step has an arrow")
                    .edge_anchor(center)
            } else {
                // ホイールの上下方向と既存の端アンカーは変更しない。
                Vec2::new(center.x, if page_delta > 0 { 0.0 } else { 1.0 })
            };
            tab.jump_to_single_page_edge(target, anchor);
        }

        apply_page_cursor(
            ui.ctx(),
            interaction.cursor_target,
            false,
            viewport.blank_pan_in_progress(),
            excluded_rects,
        );
        interaction.clear_selection |= background_interaction.clear_selection;
        self.finish_page_interaction(ui.ctx(), index, revision, interaction);
    }

    // =================================================================
    // 注釈オーバーレイとページ入力結果の反映
    // =================================================================
    fn page_input_overlay(&self, ui: &egui::Ui, index: usize) -> PageInputOverlay {
        let tab = &self.documents[index];
        let editor_is_open = self
            .annotation_editor
            .as_ref()
            .is_some_and(|editor| editor.document_id == tab.document_id);
        let picker_is_open = self
            .annotation_picker
            .as_ref()
            .is_some_and(|picker| picker.document_id == tab.document_id);
        PageInputOverlay {
            suppress_annotation_hover: tab.view.autoscroll.is_some()
                || editor_is_open
                || picker_is_open,
            excluded_rect: editor_is_open.then(|| annotation_overlay_rect(ui.max_rect())),
        }
    }

    fn finish_page_interaction(
        &mut self,
        context: &egui::Context,
        index: usize,
        revision: u64,
        interaction: PageInteraction,
    ) {
        let tab = &mut self.documents[index];
        if let Some((page_index, start, end)) = interaction.completed_drag {
            tab.request_selection(page_index, start, end);
            self.status = "Resolving selection on the document worker…".to_owned();
        } else if interaction.clear_selection {
            tab.clear_selection();
        }
        if let Some(action) = interaction.annotation_action {
            self.handle_annotation_ui_action(index, revision, action, context);
        }
        if let Some(target) = interaction.clicked_link {
            self.activate_page_link(index, target);
        }
    }

    fn activate_page_link(&mut self, index: usize, target: PageLinkTarget) {
        match target {
            PageLinkTarget::InternalPage { page_index } => {
                self.documents[index].jump_to_page(page_index);
            }
            PageLinkTarget::ExternalUrl(url) => {
                #[cfg(not(test))]
                let result = crate::platform::open_external_url(&url);
                #[cfg(test)]
                let result = (self.external_url_opener)(&url);
                if let Err(error) = result {
                    self.error = Some(format!(
                        "リンクを既定のブラウザーで開けませんでした。詳細: {error}"
                    ));
                }
            }
        }
    }
}

// =================================================================
// 配置済みページの描画と入力
// =================================================================
impl PrototypeApp {
    // =================================================================
    // ポインター操作と自動スクロールの中断
    // =================================================================
    pub(super) fn stop_visible_autoscroll(&mut self) {
        for index in self.visible_indices() {
            self.documents[index].view.stop_autoscroll();
        }
    }

    pub(super) fn cancel_all_viewport_interactions(&mut self) {
        for viewport in self.viewports.values_mut() {
            viewport.cancel_primary_interaction();
        }
    }

    pub(super) fn cancel_active_viewport_interaction(&mut self) {
        let side = self.focused_side();
        if let Some(viewport) = self.viewports.get_mut(&side) {
            viewport.cancel_primary_interaction();
        }
    }

    pub(super) fn cancel_viewport_for_index(&mut self, index: usize) {
        if let Some(side) = self.side_for_index(index)
            && let Some(viewport) = self.viewports.get_mut(&side)
        {
            viewport.cancel_primary_interaction();
        }
    }

    // =================================================================
    // タブ選択と分割ペインのフォーカス
    // =================================================================
    pub(super) fn active_index(&self) -> Option<usize> {
        self.tabs.selected_index()
    }

    pub(super) fn active_tab_mut(&mut self) -> Option<&mut DocumentTab> {
        let index = self.active_index()?;
        self.documents.get_mut(index)
    }

    pub(super) fn visible_indices(&self) -> Vec<usize> {
        self.tabs
            .visible_tab_ids()
            .into_iter()
            .filter_map(|tab_id| self.tabs.tab_registry_index(tab_id))
            .collect()
    }

    pub(super) fn is_visible_index(&self, index: usize) -> bool {
        self.tabs
            .tabs()
            .get(index)
            .is_some_and(|tab| self.tabs.visible_tab_ids().contains(&tab.id()))
    }

    pub(super) fn side_for_index(&self, index: usize) -> Option<SplitSide> {
        let tab_id = self.tabs.tabs().get(index)?.id();
        match self
            .tabs
            .visible_tab_ids()
            .iter()
            .position(|id| *id == tab_id)?
        {
            0 => Some(SplitSide::First),
            1 => Some(SplitSide::Second),
            _ => None,
        }
    }

    pub(super) fn focused_side(&self) -> SplitSide {
        let Some(active) = self.tabs.active_tab_id() else {
            return SplitSide::First;
        };
        let Some(group) = self.tabs.active_split() else {
            return SplitSide::First;
        };
        if group.tab(SplitSide::First) == active {
            SplitSide::First
        } else {
            SplitSide::Second
        }
    }

    pub(super) fn sync_pane_viewports(&mut self) {
        let split_visible = self.tabs.active_split().is_some();
        self.viewports.retain(|side, viewport| {
            let retained = *side == SplitSide::First || split_visible;
            if !retained {
                viewport.cancel_primary_interaction();
            }
            retained
        });
        self.viewports.entry(SplitSide::First).or_default();
        if split_visible {
            self.viewports.entry(SplitSide::Second).or_default();
        }
    }

    pub(super) fn activate_document(
        &mut self,
        index: usize,
        previous: Option<usize>,
        previously_visible: &[usize],
    ) {
        if let Some(tab_to_reveal) = tab_reveal_for_selection_change(previous, index) {
            self.tab_to_reveal = Some(tab_to_reveal);
        }
        if let Some(previous) = previous.filter(|previous| *previous != index) {
            self.documents[previous].view.stop_autoscroll();
            // 表示セットの切替では同じスロットへ別文書が入るため、古い文書の未完了操作を
            // どちらの新しいPDF面にも引き継がない。
            self.cancel_all_viewport_interactions();
        }

        let currently_visible = self.visible_indices();
        for previous_visible in previously_visible
            .iter()
            .copied()
            .filter(|previous| !currently_visible.contains(previous))
        {
            // ペイン内選択が変わって画面から外れた文書だけを取り消す。フォーカスだけが
            // 変わった反対側ペインの可視要求は残す。
            self.documents[previous_visible].cancel_rendering_requests();
            self.documents[previous_visible].fit_render_deadline = None;
            self.documents[previous_visible].invalidate_text_snapshots();
            self.documents[previous_visible].invalidate_annotation_pages();
            let generation = self.documents[previous_visible].search.interrupt();
            let _queued = self.documents[previous_visible]
                .send(DocumentCommand::SetSearchGeneration(generation));
        }

        self.sync_pane_viewports();
        for visible_index in currently_visible {
            if self.documents[visible_index].state == DocumentState::Suspended {
                let path = self.tabs.tabs()[visible_index].path().to_path_buf();
                let expected = self.documents[visible_index].resume_version_for_activation();
                if expected.is_some_and(|version| {
                    self.documents[visible_index].failed_external_version == Some(version)
                }) {
                    continue;
                }
                if let Some(expected) = expected {
                    self.documents[visible_index].resume(path, expected);
                    self.status = "Reopening suspended PDF after external-change check…".to_owned();
                }
            }
        }
        let sequence = self.next_activity_sequence();
        self.documents[index].last_selected_sequence = sequence;
        let page_count = self.documents[index]
            .info
            .as_ref()
            .map_or(0, |info| info.page_bounds.len());
        if self.documents[index].search.needs_restart(page_count) {
            self.begin_search(index);
        }
    }

    pub(super) fn select_tab(&mut self, index: usize) {
        let previous = self.active_index();
        let previously_visible = self.visible_indices();
        if !self.tabs.select(index) {
            return;
        }
        self.activate_document(index, previous, &previously_visible);
    }

    pub(super) fn focus_side(&mut self, side: SplitSide) {
        let previous = self.active_index();
        let previously_visible = self.visible_indices();
        let Some(tab_id) = self.tabs.visible_tab_ids().get(side.index()).copied() else {
            return;
        };
        if self.tabs.active_tab_id() == Some(tab_id) {
            return;
        }
        if !self.tabs.select_tab(tab_id) {
            return;
        }
        if let Some(index) = self.active_index() {
            self.activate_document(index, previous, &previously_visible);
        }
    }

    pub(super) fn select_next_tab(&mut self) {
        let next_tab = self
            .tabs
            .next_entry_tab()
            .and_then(|tab_id| self.tabs.tab_registry_index(tab_id));
        if let Some(index) = next_tab {
            self.select_tab(index);
        }
    }
}

fn paint_placed_page(
    ui: &mut egui::Ui,
    tab: &mut DocumentTab,
    gpu_lru: &mut WeightedLruCache<TileCacheKey, ()>,
    viewport: &mut PageViewport,
    page_index: usize,
    screen_rect: Rect,
    overlay: PageInputOverlay,
) -> PageInteraction {
    paint_page_tiles(ui, screen_rect, page_index, tab, gpu_lru);
    let info = tab.info.as_ref().expect("checked before drawing");
    let bounds = info.page_bounds[page_index];
    if let Some(matches) = tab.search.pages().get(&page_index) {
        let selected_match = tab
            .search
            .selected
            .filter(|cursor| cursor.page_index == page_index)
            .map(|cursor| cursor.match_index);
        PageViewport::paint_search_matches(ui, screen_rect, bounds, matches, selected_match);
    }
    let text_key = TextSnapshotKey {
        page_index,
        revision: info.revision,
    };
    let annotation_key = AnnotationPageRequest {
        page_index,
        expected_revision: info.revision,
    };
    ui.scope_builder(UiBuilder::new().max_rect(screen_rect), |page_ui| {
        viewport.interact_at(
            page_ui,
            PageInteractionInput {
                screen_rect,
                page_index,
                bounds,
                text_snapshot: tab.text_snapshots.get(&text_key),
                selection: tab.selection.as_ref(),
                annotation_page: tab.annotation_pages.get(&annotation_key),
                can_create_highlight: info.highlight_capability.is_allowed()
                    && !tab.print_in_flight,
                suppress_annotation_hover: overlay.suppress_annotation_hover,
                input_excluded_rect: overlay.excluded_rect,
            },
        )
    })
    .inner
}

fn apply_page_cursor(
    context: &egui::Context,
    cursor_target: Option<PageCursorTarget>,
    autoscroll_active: bool,
    blank_pan_active: bool,
    excluded_rects: &[Rect],
) {
    let dedicated_cursor_owner = pointer_over_any_rect(context, excluded_rects);
    if !dedicated_cursor_owner && (cursor_target.is_some() || autoscroll_active || blank_pan_active)
    {
        // 注釈エディターは PDF の後に描画される。ここで PDF カーソルを省略すると、ウィジェットが
        // Default を使うエディター領域を所有できる。
        context.set_cursor_icon(pdf_cursor_icon(
            cursor_target,
            autoscroll_active,
            blank_pan_active,
        ));
    }
}
