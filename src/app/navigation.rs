use super::*;
use crate::domain::settings::{DefaultDisplayMode, DefaultZoomMode};
use eframe::egui::LayerId;

// =================================================================
// 矢印キーによる移動とページ境界の判定
// =================================================================
#[derive(Clone, Copy)]
pub(super) struct NavigationArrow {
    pub(super) direction: isize,
    pub(super) axis: usize,
    index: usize,
    fresh_press: bool,
}

impl NavigationArrow {
    pub(super) fn edge_anchor(self, mut center: Vec2) -> Vec2 {
        center[self.axis] = if self.direction > 0 { 0.0 } else { 1.0 };
        center
    }
}

#[derive(Default)]
pub(super) struct ArrowNavigationState {
    owner: Option<(u64, DisplayMode)>,
    held: [bool; 4],
    overflow_hold: [bool; 4],
    frame: Option<u64>,
}

impl ArrowNavigationState {
    pub(super) fn read(
        &mut self,
        context: &egui::Context,
        owner: Option<(u64, DisplayMode)>,
    ) -> Option<NavigationArrow> {
        let frame = context.cumulative_frame_nr();
        if self.frame == Some(frame) {
            return None;
        }
        self.frame = Some(frame);
        if self.owner != owner || owner.is_none() {
            self.owner = owner;
            self.held = [false; 4];
            self.overflow_hold = [false; 4];
        }
        owner?;

        let mut command = None;
        context.input_mut(|input| {
            input.events.retain(|event| {
                let Event::Key {
                    key,
                    pressed,
                    repeat,
                    modifiers,
                    ..
                } = event
                else {
                    return true;
                };
                let index = match key {
                    Key::ArrowLeft => 0,
                    Key::ArrowRight => 1,
                    Key::ArrowUp => 2,
                    Key::ArrowDown => 3,
                    _ => return true,
                };
                if !pressed || modifiers.any() {
                    self.held[index] = false;
                    self.overflow_hold[index] = false;
                    return modifiers.any();
                }
                let fresh_press = !repeat && !self.held[index];
                let owned_repeat = *repeat && self.held[index];
                if !repeat {
                    self.held[index] = true;
                }
                if fresh_press {
                    self.overflow_hold[index] = false;
                }
                if command.is_none() && (fresh_press || owned_repeat) {
                    command = Some(NavigationArrow {
                        direction: if index % 2 == 1 { 1 } else { -1 },
                        axis: if index < 2 { 0 } else { 1 },
                        index,
                        fresh_press,
                    });
                }
                false
            });
        });
        command
    }

    pub(super) fn crosses_page(
        &mut self,
        arrow: NavigationArrow,
        page_fits: bool,
        at_edge: bool,
    ) -> bool {
        if !page_fits {
            // overflow を扱った hold は、移動先が小さくてもページを再度跨がない。
            self.overflow_hold[arrow.index] = true;
            return arrow.fresh_press && at_edge;
        }
        !self.overflow_hold[arrow.index]
    }
}

// =================================================================
// 表示モードとページ表示状態
// =================================================================
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DisplayMode {
    Continuous,
    SinglePage,
}

impl From<DefaultDisplayMode> for DisplayMode {
    fn from(mode: DefaultDisplayMode) -> Self {
        match mode {
            DefaultDisplayMode::Continuous => Self::Continuous,
            DefaultDisplayMode::SinglePage => Self::SinglePage,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ZoomMode {
    Fixed,
    FitWidth,
    FitPage,
}

impl From<DefaultZoomMode> for ZoomMode {
    fn from(mode: DefaultZoomMode) -> Self {
        match mode {
            DefaultZoomMode::FitWidth => Self::FitWidth,
            DefaultZoomMode::FitPage => Self::FitPage,
        }
    }
}

pub(super) struct ViewState {
    pub(super) display_mode: DisplayMode,
    pub(super) zoom_mode: ZoomMode,
    pub(super) zoom: f32,
    pub(super) current_page: usize,
    pub(super) scroll_to_page: Option<usize>,
    pub(super) center_anchor: Option<PageAnchor>,
    pub(super) restore_anchor: Option<PageAnchor>,
    pub(super) single_center_anchor: Option<Vec2>,
    pub(super) restore_single_anchor: Option<Vec2>,
    pub(super) continuous_arrow_position: Option<(usize, Vec2)>,
    pub(super) single_wheel: SinglePageWheelState,
    pub(super) autoscroll: Option<AutoscrollState>,
    pub(super) pan_requested_offset: Option<Vec2>,
    pub(super) render_pixels_per_point_bits: Option<u32>,
    pub(super) generation: u64,
}

impl ViewState {
    // =================================================================
    // 表示状態の初期化とセッション復元
    // =================================================================
    #[cfg(test)]
    pub(super) fn new() -> Self {
        Self::with_defaults(DisplayMode::Continuous, ZoomMode::FitWidth)
    }

    pub(super) fn with_defaults(display_mode: DisplayMode, zoom_mode: ZoomMode) -> Self {
        Self {
            display_mode,
            zoom_mode,
            zoom: 1.0,
            current_page: 0,
            scroll_to_page: (display_mode == DisplayMode::Continuous).then_some(0),
            center_anchor: None,
            restore_anchor: None,
            single_center_anchor: None,
            restore_single_anchor: None,
            continuous_arrow_position: None,
            single_wheel: SinglePageWheelState::default(),
            autoscroll: None,
            pan_requested_offset: None,
            render_pixels_per_point_bits: None,
            generation: 1,
        }
    }

    pub(super) fn from_session(saved: SessionView) -> Self {
        let display_mode = match saved.display {
            SessionDisplayMode::Continuous => DisplayMode::Continuous,
            SessionDisplayMode::SinglePage => DisplayMode::SinglePage,
        };
        let zoom_mode = match saved.zoom_mode {
            SessionZoomMode::Fixed => ZoomMode::Fixed,
            SessionZoomMode::FitWidth => ZoomMode::FitWidth,
            SessionZoomMode::FitPage => ZoomMode::FitPage,
        };
        let page_anchor = PageAnchor {
            page_index: saved.page_index,
            page_x_fraction: saved.page_x,
            page_y_fraction: saved.page_y,
        };
        let single_anchor = Vec2::new(saved.page_x, saved.page_y);

        Self {
            display_mode,
            zoom_mode,
            zoom: saved.zoom,
            current_page: saved.page_index,
            scroll_to_page: None,
            center_anchor: (display_mode == DisplayMode::Continuous).then_some(page_anchor),
            restore_anchor: (display_mode == DisplayMode::Continuous).then_some(page_anchor),
            single_center_anchor: (display_mode == DisplayMode::SinglePage)
                .then_some(single_anchor),
            restore_single_anchor: (display_mode == DisplayMode::SinglePage)
                .then_some(single_anchor),
            continuous_arrow_position: None,
            single_wheel: SinglePageWheelState::default(),
            autoscroll: None,
            pan_requested_offset: None,
            render_pixels_per_point_bits: None,
            generation: 1,
        }
    }

    pub(super) fn to_session(&self) -> SessionView {
        let (page_index, page_x, page_y) = match self.display_mode {
            DisplayMode::Continuous => {
                // キューされたページ移動はまだスクロール領域の中心を更新していないため、
                // 前フレームのアンカーより優先する必要がある。
                let anchor = self
                    .scroll_to_page
                    .map(|page_index| PageAnchor {
                        page_index,
                        page_x_fraction: 0.5,
                        page_y_fraction: 0.5,
                    })
                    .or(self.center_anchor)
                    .or(self.restore_anchor)
                    .unwrap_or(PageAnchor {
                        page_index: self.current_page,
                        page_x_fraction: 0.5,
                        page_y_fraction: 0.5,
                    });
                (
                    anchor.page_index,
                    anchor.page_x_fraction,
                    anchor.page_y_fraction,
                )
            }
            DisplayMode::SinglePage => {
                let anchor = self
                    .single_center_anchor
                    .or(self.restore_single_anchor)
                    .unwrap_or(Vec2::splat(0.5));
                (self.current_page, anchor.x, anchor.y)
            }
        };

        SessionView {
            page_index,
            page_x,
            page_y,
            display: match self.display_mode {
                DisplayMode::Continuous => SessionDisplayMode::Continuous,
                DisplayMode::SinglePage => SessionDisplayMode::SinglePage,
            },
            zoom_mode: match self.zoom_mode {
                ZoomMode::Fixed => SessionZoomMode::Fixed,
                ZoomMode::FitWidth => SessionZoomMode::FitWidth,
                ZoomMode::FitPage => SessionZoomMode::FitPage,
            },
            zoom: self.zoom,
        }
    }

    // =================================================================
    // ページ数と表示モードの変更
    // =================================================================
    pub(super) fn clamp_to_page_count(&mut self, page_count: usize) {
        let last_page = page_count.saturating_sub(1);
        self.current_page = self.current_page.min(last_page);
        self.scroll_to_page = self.scroll_to_page.map(|page| page.min(last_page));
        for anchor in [&mut self.center_anchor, &mut self.restore_anchor]
            .into_iter()
            .flatten()
        {
            // セッション位置は次のオープンがページ数を知る前に取得されるため、
            // より短い置換 PDF でも範囲内に収める。
            anchor.page_index = anchor.page_index.min(last_page);
        }
    }

    /// 2 つの表示モード間で PDF の中央座標を引き継ぐ。
    pub(super) fn switch_display_mode(&mut self, mode: DisplayMode) -> bool {
        if self.display_mode == mode {
            return false;
        }

        match (self.display_mode, mode) {
            (DisplayMode::Continuous, DisplayMode::SinglePage) => {
                let anchor = self.center_anchor.unwrap_or(PageAnchor {
                    page_index: self.current_page,
                    page_x_fraction: 0.5,
                    page_y_fraction: 0.5,
                });
                self.current_page = anchor.page_index;
                let normalized = Vec2::new(anchor.page_x_fraction, anchor.page_y_fraction);
                self.single_center_anchor = Some(normalized);
                self.restore_single_anchor = Some(normalized);
                self.scroll_to_page = None;
            }
            (DisplayMode::SinglePage, DisplayMode::Continuous) => {
                let normalized = self.single_center_anchor.unwrap_or(Vec2::splat(0.5));
                let anchor = PageAnchor {
                    page_index: self.current_page,
                    page_x_fraction: normalized.x,
                    page_y_fraction: normalized.y,
                };
                self.center_anchor = Some(anchor);
                self.restore_anchor = Some(anchor);
                self.scroll_to_page = None;
            }
            _ => unreachable!("LunaPDF has exactly two display modes"),
        }
        self.display_mode = mode;
        self.continuous_arrow_position = None;
        // どちらのポインタースクロールモードも現在の ScrollArea の座標系でオフセットを
        // 保存する。モード切り替え時は別レイアウトを表示する前にアンカーと保留中の
        // 2 軸移動を破棄しなければならない。
        self.autoscroll = None;
        self.pan_requested_offset = None;
        true
    }

    // =================================================================
    // 描画密度の更新と自動スクロールの中断
    // =================================================================
    /// 有効な表示密度を記録し、既存の描画要求が古い密度のデバイスピクセル座標を
    /// 使っているかを報告する。
    pub(super) fn update_render_density(&mut self, pixels_per_point: f32) -> bool {
        let current_bits = pixels_per_point.to_bits();
        let changed = self
            .render_pixels_per_point_bits
            .is_some_and(|previous_bits| previous_bits != current_bits);
        self.render_pixels_per_point_bits = Some(current_bits);
        changed
    }

    pub(super) fn stop_autoscroll(&mut self) {
        self.autoscroll = None;
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct SinglePageWheelState {
    pub(super) accumulated_points: f32,
    pub(super) latched: bool,
    pub(super) direction: f32,
    pub(super) last_input_time: Option<f64>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct AutoscrollState {
    pub(super) anchor: Pos2,
    pub(super) requested_offset: Option<Vec2>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct SinglePageGeometry {
    pub(super) content_size: Vec2,
    pub(super) page_rect: Rect,
}

// =================================================================
// ページ番号とページ内座標
// =================================================================
pub(super) fn adjacent_page_index(
    current: usize,
    page_count: usize,
    delta: isize,
) -> Option<usize> {
    let last_page = page_count.checked_sub(1)?;
    let target = current.saturating_add_signed(delta).min(last_page);
    (target != current).then_some(target)
}

/// 1 始まりのユーザーページ番号を既存の 0 始まりページインデックスへ変換する。
pub(super) fn page_index_from_input(input: &str, page_count: usize) -> Option<usize> {
    let page_number = input.trim().parse::<usize>().ok()?;
    if page_number > page_count {
        return None;
    }
    page_number.checked_sub(1)
}

/// ビューポート中心をズーム復元用のページ相対座標へ変換する。
pub(super) fn normalized_page_point(page_rect: Rect, point: Pos2) -> Vec2 {
    Vec2::new(
        ((point.x - page_rect.left()) / page_rect.width()).clamp(0.0, 1.0),
        ((point.y - page_rect.top()) / page_rect.height()).clamp(0.0, 1.0),
    )
}

// =================================================================
// 単ページ表示のホイール操作
// =================================================================
/// 生のホイールイベントを、上限付きの単一ページ移動ステップへ変換する。
///
/// 端フラグはこのフレームの ScrollArea 処理前のスクロール位置を表す。
/// 端に到達しただけのイベントでページも変わることを防ぐ。
pub(super) fn single_page_wheel_steps(
    events: &[Event],
    pointer_over_view: bool,
    at_top: bool,
    at_bottom: bool,
    page_fits_vertically: bool,
    now: f64,
    state: &mut SinglePageWheelState,
) -> isize {
    expire_wheel_gesture_after_idle(now, state);
    let mut page_steps = 0_isize;

    for event in events {
        let Event::MouseWheel {
            unit,
            delta,
            phase,
            modifiers,
        } = event
        else {
            continue;
        };

        // バックエンドが最終フェーズを届ける前にポインターが PDF 領域を離れても、
        // End とキャンセルではラッチを解放する必要がある。
        if matches!(phase, TouchPhase::End | TouchPhase::Cancel) {
            reset_wheel_gesture(state);
            continue;
        }
        let vertical_input = delta.y.abs() > delta.x.abs() && delta.y.abs() > f32::EPSILON;
        if !pointer_over_view || modifiers.ctrl || !vertical_input {
            continue;
        }

        if *phase == TouchPhase::Start {
            reset_wheel_gesture(state);
        }
        let direction = delta.y.signum();
        let reversed = state.direction != 0.0 && state.direction != direction;
        if reversed {
            // 反転は意図的な新しい操作であり、累積距離も前ページのラッチも
            // 引き継いではならない。
            reset_wheel_gesture(state);
        }
        state.direction = direction;
        state.last_input_time = Some(now);

        let moves_to_previous = direction > 0.0 && at_top;
        let moves_to_next = direction < 0.0 && at_bottom;
        if !moves_to_previous && !moves_to_next {
            state.accumulated_points = 0.0;
            continue;
        }
        let page_delta = if moves_to_next { 1 } else { -1 };

        match unit {
            MouseWheelUnit::Line | MouseWheelUnit::Page => {
                // 生の離散イベントは 1 回の物理ホイール操作を表すため、プラットフォーム固有の
                // 数値の大きさでページ数を増やしてはならない。
                state.accumulated_points = 0.0;
                state.latched = false;
                page_steps += page_delta;
            }
            MouseWheelUnit::Point => {
                if state.latched {
                    continue;
                }
                state.accumulated_points += delta.y;
                if state.accumulated_points.abs() >= TRACKPAD_PAGE_THRESHOLD_POINTS {
                    state.accumulated_points = 0.0;
                    state.latched = true;
                    page_steps += page_delta;
                }
            }
        }
    }

    if page_fits_vertically {
        page_steps
    } else {
        // 1 回の端遷移後、拡大された隣接ページは反対側の端から始まるため、
        // 次のフレームまで評価できない。
        page_steps.signum()
    }
}

pub(super) fn expire_wheel_gesture_after_idle(now: f64, state: &mut SinglePageWheelState) {
    let idle = state
        .last_input_time
        .is_some_and(|last| now - last >= WHEEL_GESTURE_IDLE_SECONDS);
    if idle {
        reset_wheel_gesture(state);
    }
}

pub(super) fn reset_wheel_gesture(state: &mut SinglePageWheelState) {
    state.accumulated_points = 0.0;
    state.latched = false;
    state.direction = 0.0;
    state.last_input_time = None;
}

// =================================================================
// 自動スクロールの更新とマーカー表示
// =================================================================
pub(super) struct AutoscrollFrame {
    pub(super) anchor: Pos2,
}

pub(super) struct AutoscrollOffsets {
    pub(super) current: Vec2,
    pub(super) maximum: Vec2,
}

/// 1 つの PDF ScrollArea のブラウザ風 autoscroll を開始・更新・停止する。
pub(super) fn update_autoscroll(
    context: &egui::Context,
    view: &mut ViewState,
    view_rect: Rect,
    excluded_rects: &[Rect],
    view_layer: LayerId,
    offsets: AutoscrollOffsets,
    primary_interaction_in_progress: bool,
) -> Option<AutoscrollFrame> {
    if view.display_mode != DisplayMode::Continuous {
        view.autoscroll = None;
        return None;
    }
    let input = context.input(|input| {
        (
            input.pointer.button_clicked(PointerButton::Middle),
            input.pointer.button_clicked(PointerButton::Primary),
            input.pointer.button_clicked(PointerButton::Secondary),
            input.key_pressed(Key::Escape),
            input.focused,
            input.pointer.hover_pos(),
            input.stable_dt.min(AUTOSCROLL_MAX_FRAME_SECONDS),
        )
    });
    let (middle_clicked, primary_clicked, secondary_clicked, escape, focused, pointer, dt) = input;

    if view.autoscroll.is_some() {
        let stop_requested =
            middle_clicked || primary_clicked || secondary_clicked || escape || !focused;
        if stop_requested {
            view.autoscroll = None;
            return None;
        }
    } else if middle_clicked
        && !primary_interaction_in_progress
        && pointer.is_some_and(|position| {
            // 前面ウィンドウや注釈エディターが中央矩形に重なることがある。
            // 中央レイヤーの除外されていない領域だけが中クリック開始を所有する。
            view_rect.contains(position)
                && excluded_rects.iter().all(|rect| !rect.contains(position))
                && context.layer_id_at(position) == Some(view_layer)
        })
    {
        let anchor = pointer.expect("the start condition requires a pointer position");
        view.autoscroll = Some(AutoscrollState {
            anchor,
            requested_offset: None,
        });
    }

    let autoscroll = view.autoscroll.as_mut()?;
    let velocity = pointer.map_or(Vec2::ZERO, |position| {
        autoscroll_velocity(autoscroll.anchor, position)
    });
    let desired_offset = offsets.current + velocity * dt;
    let offset = clamp_scroll_offset(desired_offset, offsets.maximum);
    autoscroll.requested_offset = (offset != offsets.current).then_some(offset);
    if autoscroll.requested_offset.is_some() {
        context.request_repaint();
    }
    Some(AutoscrollFrame {
        anchor: autoscroll.anchor,
    })
}

pub(super) fn autoscroll_velocity(anchor: Pos2, pointer: Pos2) -> Vec2 {
    let displacement = pointer - anchor;
    let distance = displacement.length();
    if distance <= AUTOSCROLL_DEAD_ZONE_POINTS {
        return Vec2::ZERO;
    }

    // 放射方向のスケーリングは、速度上限付近で軸ごとに独立してクリップして方向が
    // ずれる場合と異なり、斜め移動の方向を安定させる。
    let requested_speed = (distance - AUTOSCROLL_DEAD_ZONE_POINTS) * AUTOSCROLL_SPEED_PER_POINT;
    let speed = requested_speed.min(AUTOSCROLL_MAX_SPEED_POINTS_PER_SECOND);
    displacement / distance * speed
}

pub(super) fn clamp_scroll_offset(offset: Vec2, maximum: Vec2) -> Vec2 {
    Vec2::new(
        offset.x.clamp(0.0, maximum.x.max(0.0)),
        offset.y.clamp(0.0, maximum.y.max(0.0)),
    )
}

pub(super) fn pointer_over_any_rect(context: &egui::Context, rects: &[Rect]) -> bool {
    context.input(|input| {
        input
            .pointer
            .hover_pos()
            .is_some_and(|position| rects.iter().any(|rect| rect.contains(position)))
    })
}

/// `ScrollArea::id_salt` が保存する永続 ID を正確に生成する。
pub(super) fn scroll_area_state_id(ui: &egui::Ui, id_salt: impl egui::AsIdSalt) -> Id {
    // ScrollArea は呼び出し側のソルトを IdSalt にハッシュしてから親と結合する。
    // 生のタプルを make_persistent_id に直接渡すと別の値になり、常に空のスクロール状態を読む。
    ui.make_persistent_id(egui::IdSalt::new(id_salt))
}

pub(super) fn paint_autoscroll_marker(ui: &egui::Ui, view_rect: Rect, anchor: Pos2) {
    let painter = ui.painter().with_clip_rect(view_rect);
    let stroke = Stroke::new(1.5, ui.visuals().strong_text_color());
    painter.circle_filled(
        anchor,
        AUTOSCROLL_MARKER_RADIUS_POINTS,
        ui.visuals().panel_fill,
    );
    painter.circle_stroke(anchor, AUTOSCROLL_MARKER_RADIUS_POINTS, stroke);
    painter.circle_filled(anchor, 2.0, stroke.color);
}

// =================================================================
// 単ページの表示領域とスクロール位置
// =================================================================
/// 現在ページと先読みページで同じ中央揃えの ScrollArea 座標を構築する。
pub(super) fn single_page_geometry(
    bounds: crate::domain::document::PageRect,
    zoom: f32,
    viewport_size: Vec2,
) -> SinglePageGeometry {
    let display_size = Vec2::new(bounds.width() * zoom, bounds.height() * zoom);
    let content_size = Vec2::new(
        viewport_size.x.max(display_size.x + PAGE_GAP * 2.0),
        viewport_size.y.max(display_size.y + PAGE_GAP * 2.0),
    );
    let page_x = ((content_size.x - display_size.x) / 2.0).max(PAGE_GAP);
    let page_y = ((content_size.y - display_size.y) / 2.0).max(PAGE_GAP);
    SinglePageGeometry {
        content_size,
        page_rect: Rect::from_min_size(Pos2::new(page_x, page_y), display_size),
    }
}

pub(super) fn single_page_centered_offset(
    page_rect: Rect,
    normalized_anchor: Vec2,
    viewport_size: Vec2,
    content_size: Vec2,
) -> Vec2 {
    let anchor = Pos2::new(
        page_rect.left() + page_rect.width() * normalized_anchor.x,
        page_rect.top() + page_rect.height() * normalized_anchor.y,
    );
    let desired = anchor.to_vec2() - viewport_size / 2.0;
    let maximum = (content_size - viewport_size).max(Vec2::ZERO);
    Vec2::new(
        desired.x.clamp(0.0, maximum.x),
        desired.y.clamp(0.0, maximum.y),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn display_density_invalidates_only_after_the_recorded_value_changes() {
        let mut view = ViewState::new();

        assert!(!view.update_render_density(1.0));
        assert!(!view.update_render_density(1.0));
        assert!(view.update_render_density(1.25));
        assert!(!view.update_render_density(1.25));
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
    fn single_page_wheel_does_not_cross_document_boundaries() {
        assert_eq!(adjacent_page_index(0, 3, -1), None);
        assert_eq!(adjacent_page_index(0, 3, 1), Some(1));
        assert_eq!(adjacent_page_index(1, 3, -1), Some(0));
        assert_eq!(adjacent_page_index(2, 3, 1), None);
        assert_eq!(adjacent_page_index(0, 0, 1), None);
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
    fn autoscroll_queues_an_offset_only_when_it_can_move() {
        let context = egui::Context::default();
        let mut view = ViewState::new();
        let anchor = Pos2::new(100.0, 100.0);
        view.autoscroll = Some(AutoscrollState {
            anchor,
            requested_offset: None,
        });
        for (pointer, can_move) in [
            (anchor, false),
            (Pos2::new(30.0, 100.0), false),
            (Pos2::new(170.0, 100.0), true),
            (anchor, false),
        ] {
            assert!(run_autoscroll_frame(
                &context,
                &mut view,
                vec![egui::Event::PointerMoved(pointer)],
                true,
                false,
            ));
            assert_eq!(
                view.autoscroll.unwrap().requested_offset.is_some(),
                can_move
            );
        }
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

    fn wheel_event(
        unit: MouseWheelUnit,
        delta: Vec2,
        phase: TouchPhase,
        control_held: bool,
    ) -> Event {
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
}
