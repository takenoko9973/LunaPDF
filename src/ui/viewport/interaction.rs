use std::cell::OnceCell;

use eframe::egui::{
    Color32, CursorIcon, Event, PointerButton, Popup, Pos2, Rect, Sense, Stroke, Ui, Vec2,
};

use super::paint::{page_point_from_screen, paint_quad};
use super::{PageCursorTarget, PageInteraction, PageInteractionInput, PageViewport};
use crate::domain::annotation::{
    AnnotationCandidateDecision, AnnotationPageSnapshot, AnnotationSnapshot, annotations_at_point,
    decide_annotation_candidates,
};
use crate::domain::document::PageRect;
use crate::domain::selection::{
    PageLink, PageLinkTarget, PagePoint, SelectionSnapshot, TextPageSnapshot,
    selection_contains_point, snap_to_glyph, snap_to_glyph_with_max_distance,
};
use crate::ui::annotation_editor::{
    AnnotationContextTarget, AnnotationUiAction, annotation_hover_comments,
    annotation_menu_candidates, show_annotation_context_menu,
};

// =================================================================
// プライマリボタンのジェスチャー状態
// =================================================================
#[derive(Default)]
pub(super) enum PrimaryInteraction {
    #[default]
    Idle,
    Page {
        page_index: usize,
        press: PagePrimaryPress,
        clear_selection_on_click: bool,
    },
    Background {
        pan: BlankPanState,
        clear_selection_on_click: bool,
    },
}

pub(super) enum PagePrimaryPress {
    TextSelection(TextSelectionDrag),
    BlankPan(BlankPanState),
    Link { link: PageLink, origin: Pos2 },
    Other,
}

#[derive(Clone, Copy)]
pub(super) enum TextSelectionDrag {
    Pending {
        start: PagePoint,
        origin: Pos2,
    },
    Active {
        start: PagePoint,
        current: Option<PagePoint>,
    },
}

impl TextSelectionDrag {
    fn update(
        &mut self,
        position: Option<Pos2>,
        threshold: f32,
        current_glyph: impl FnOnce() -> Option<PagePoint>,
    ) {
        let start = match *self {
            Self::Active { start, .. } => start,
            Self::Pending { start, origin }
                if position.is_some_and(|pos| {
                    selection_drag_exceeds_threshold(origin, pos, threshold)
                }) =>
            {
                start
            }
            Self::Pending { .. } => return,
        };
        *self = Self::Active {
            start,
            current: current_glyph(),
        };
    }
}

impl PrimaryInteraction {
    pub(super) fn suppresses_page_hover(&self) -> bool {
        matches!(
            self,
            Self::Page {
                press: PagePrimaryPress::TextSelection(TextSelectionDrag::Active { .. })
                    | PagePrimaryPress::BlankPan(_),
                ..
            } | Self::Background { .. }
        )
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct BlankPanState {
    pub(super) origin: Pos2,
    pub(super) last_position: Pos2,
    pub(super) active: bool,
}

impl BlankPanState {
    pub(super) fn new(origin: Pos2) -> Self {
        Self {
            origin,
            last_position: origin,
            active: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum PagePressKind {
    Text(PagePoint),
    Blank,
    Selection,
    Link,
    Annotation,
    OtherInteractive,
    Unavailable,
}

impl PagePressKind {
    pub(super) fn cursor_target(self) -> PageCursorTarget {
        match self {
            Self::Text(_) | Self::Selection => PageCursorTarget::Text,
            Self::Link => PageCursorTarget::Link,
            Self::Annotation => PageCursorTarget::Annotation,
            Self::OtherInteractive | Self::Unavailable => PageCursorTarget::OtherInteractive,
            Self::Blank => PageCursorTarget::Blank,
        }
    }
}

impl PageViewport {
    // =================================================================
    // ページと余白のポインター操作
    // =================================================================
    /// 1つの論理 PDF ページの選択操作とオーバーレイを処理する。
    pub(crate) fn interact_at(
        &mut self,
        ui: &mut Ui,
        input: PageInteractionInput<'_>,
    ) -> PageInteraction {
        let PageInteractionInput {
            screen_rect,
            page_index,
            bounds,
            text_snapshot,
            selection,
            annotation_page,
            can_create_highlight,
            suppress_annotation_hover,
            input_excluded_rect,
        } = input;
        let response = ui.interact(
            screen_rect,
            ui.id().with(("pdf-page", page_index)),
            Sense::click_and_drag(),
        );
        // ScrollArea内のページ矩形はツールバー、サイドバー、ステータス領域の背後まで
        // 延びうる。PDF入力は実際に露出しているclip範囲だけへ限定する。
        let interaction_rect = response.rect.intersect(ui.clip_rect());
        let contains_pointer = |position| {
            interaction_rect.contains(position)
                && input_excluded_rect.is_none_or(|rect| !rect.contains(position))
                && ui.ctx().layer_id_at(position) == Some(ui.layer_id())
        };
        let page_point_at = |position| page_point_from_screen(position, screen_rect, bounds);
        let (primary_pressed_at, primary_released_at, pointer_position, pointer_dragging) = ui
            .input(|input| {
                let mut pressed_at = None;
                let mut released_at = None;
                for event in &input.events {
                    if let Event::PointerButton {
                        pos,
                        button: PointerButton::Primary,
                        pressed,
                        ..
                    } = event
                    {
                        if *pressed {
                            pressed_at = Some(*pos);
                            released_at = None;
                        } else {
                            released_at = Some(*pos);
                        }
                    }
                }
                (
                    pressed_at,
                    released_at,
                    input.pointer.latest_pos(),
                    input.pointer.is_decidedly_dragging(),
                )
            });
        let drag_threshold = ui
            .ctx()
            .options(|options| options.input_options.max_click_dist);
        let page_tolerance =
            glyph_hit_tolerance_in_page_points(screen_rect, bounds, drag_threshold);
        let hit_at = |position| {
            contains_pointer(position).then(|| {
                PagePointHit::new(
                    page_point_at(position),
                    page_index,
                    text_snapshot,
                    selection,
                )
            })
        };
        let pointer_hit = pointer_position.and_then(hit_at);
        let response_position = response.interact_pointer_pos().or(pointer_position);
        let alternate_hit = response_position
            .filter(|position| Some(*position) != pointer_position)
            .and_then(hit_at);
        let response_hit = if response_position == pointer_position {
            pointer_hit.as_ref()
        } else {
            alternate_hit.as_ref()
        };
        let known_hit_at = |position| {
            if Some(position) == pointer_position {
                pointer_hit.as_ref()
            } else if Some(position) == response_position {
                response_hit
            } else {
                None
            }
        };
        let popup_was_open = Popup::is_any_open(ui.ctx());

        if let Some(selection) = selection.filter(|value| value.page_index == page_index) {
            for quad in &selection.display_quads {
                paint_quad(
                    ui,
                    screen_rect,
                    bounds,
                    *quad,
                    Color32::from_rgba_unmultiplied(255, 210, 0, 72),
                    Stroke::NONE,
                );
            }
        }
        let mut interaction = PageInteraction::default();
        let (secondary_released, secondary_position) = ui.input(|input| {
            (
                input.pointer.button_released(PointerButton::Secondary),
                input.pointer.latest_pos(),
            )
        });
        let secondary_released_here =
            secondary_released && secondary_position.is_some_and(contains_pointer);
        let page_click_allowed = !suppress_annotation_hover && !popup_was_open;
        let primary_click_allowed = page_click_allowed && !secondary_released_here;
        if secondary_released_here {
            let selection_available = response_hit.is_some_and(PagePointHit::inside_selection);
            let annotation_hits =
                response_hit.map_or(&[][..], |hit| hit.annotations(annotation_page));
            if selection_available || !annotation_hits.is_empty() {
                self.context_page = Some(page_index);
                self.context_target = Some(AnnotationContextTarget {
                    selection_available,
                    candidates: annotation_menu_candidates(annotation_hits),
                });
            } else {
                self.context_page = None;
                self.context_target = None;
                Popup::close_id(ui.ctx(), Popup::default_response_id(&response));
            }
        }

        if response.double_clicked_by(PointerButton::Primary)
            && let Some(hit) = response_hit
            && hit.link.is_none()
        {
            let hits = hit.annotations(annotation_page);
            interaction.annotation_action = match decide_annotation_candidates(hits) {
                AnnotationCandidateDecision::None => None,
                AnnotationCandidateDecision::Open(id) => {
                    Some(AnnotationUiAction::EditAnnotation(id))
                }
                AnnotationCandidateDecision::Choose => Some(AnnotationUiAction::ChooseAnnotation(
                    annotation_menu_candidates(hits),
                )),
            };
        }

        if let Some(origin) = primary_pressed_at.filter(|position| contains_pointer(*position)) {
            let origin_hit;
            let hit = if let Some(hit) = known_hit_at(origin) {
                hit
            } else {
                origin_hit =
                    PagePointHit::new(page_point_at(origin), page_index, text_snapshot, selection);
                &origin_hit
            };
            // 同じ位置で注釈ツールチップも出せる場合は、その判定結果を共有する。
            let can_hover_annotation = primary_click_allowed
                && !pointer_dragging
                && pointer_hit.as_ref().is_none_or(|hit| hit.link.is_none());
            let needs_annotation_details =
                can_hover_annotation && response_position == Some(origin);
            let press_kind = hit.press_kind(
                page_tolerance,
                text_snapshot,
                annotation_page,
                needs_annotation_details,
            );

            let press = match press_kind {
                PagePressKind::Text(start) => {
                    PagePrimaryPress::TextSelection(TextSelectionDrag::Pending { start, origin })
                }
                PagePressKind::Blank => PagePrimaryPress::BlankPan(BlankPanState::new(origin)),
                PagePressKind::Link if page_click_allowed => {
                    let link = hit.link.expect("リンクの押下にはリンクのヒットが必要");
                    PagePrimaryPress::Link {
                        link: link.clone(),
                        origin,
                    }
                }
                _ => PagePrimaryPress::Other,
            };
            self.primary_interaction = PrimaryInteraction::Page {
                page_index,
                press,
                clear_selection_on_click: selection.is_some() && !hit.inside_selection(),
            };
        }

        if let PrimaryInteraction::Page {
            page_index: owner,
            press,
            clear_selection_on_click,
        } = &mut self.primary_interaction
            && *owner == page_index
        {
            match press {
                PagePrimaryPress::TextSelection(drag) => {
                    drag.update(pointer_position, drag_threshold, || {
                        response
                            .interact_pointer_pos()
                            .or(pointer_position)
                            .map(page_point_at)
                            .and_then(|point| {
                                text_snapshot.and_then(|text| snap_to_glyph(&text.glyphs, point))
                            })
                    });
                    if let (
                        TextSelectionDrag::Active {
                            start,
                            current: Some(current),
                        },
                        Some(text),
                    ) = (*drag, text_snapshot)
                    {
                        Self::paint_drag_preview(ui, screen_rect, bounds, text, start, current);
                    }
                }
                PagePrimaryPress::BlankPan(pan) => {
                    if let Some(position) = pointer_position {
                        interaction.pan_delta = update_blank_pan(pan, position, drag_threshold);
                    }
                }
                PagePrimaryPress::Link { .. } | PagePrimaryPress::Other => {}
            }

            if let Some(released_at) = primary_released_at {
                match press {
                    PagePrimaryPress::TextSelection(TextSelectionDrag::Active {
                        start,
                        current,
                    }) => {
                        interaction.completed_drag = current.map(|end| (page_index, *start, end));
                    }
                    PagePrimaryPress::BlankPan(pan) if pan.active => {}
                    PagePrimaryPress::Link { link, origin } => {
                        interaction.clear_selection = *clear_selection_on_click;
                        let is_click = response.clicked_by(PointerButton::Primary)
                            && !selection_drag_exceeds_threshold(
                                *origin,
                                released_at,
                                drag_threshold,
                            );
                        if primary_click_allowed && is_click && contains_pointer(released_at) {
                            let released_link = known_hit_at(released_at).map_or_else(
                                || {
                                    text_snapshot
                                        .and_then(|text| text.link_at(page_point_at(released_at)))
                                },
                                |hit| hit.link,
                            );
                            if released_link == Some(&*link) {
                                interaction.clicked_link = Some(link.target.clone());
                            }
                        }
                    }
                    _ => interaction.clear_selection = *clear_selection_on_click,
                }
                self.cancel_primary_interaction();
            }
        }
        if self.context_page == Some(page_index)
            && let Some(target) = &self.context_target
            && let Some(action) = show_annotation_context_menu(
                &response,
                target,
                can_create_highlight,
                secondary_released_here,
            )
        {
            interaction.annotation_action = Some(action);
        }
        let context_menu_open = popup_was_open || Popup::is_any_open(ui.ctx());
        let hover_allowed = page_hover_is_allowed(
            suppress_annotation_hover,
            self.primary_interaction.suppresses_page_hover() || pointer_dragging,
            context_menu_open,
        );
        if let Some(link) = pointer_hit
            .as_ref()
            .and_then(|hit| hit.link)
            .filter(|_| hover_allowed)
        {
            paint_quad(
                ui,
                screen_rect,
                bounds,
                link.quad,
                Color32::from_rgba_unmultiplied(70, 155, 235, 40),
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(45, 120, 200, 120)),
            );
            response.on_hover_ui_at_pointer(|ui| {
                match &link.target {
                    PageLinkTarget::ExternalUrl(url) => ui.label(url),
                    PageLinkTarget::InternalPage { page_index } => {
                        ui.label(format!("ページ {} へ移動", page_index + 1))
                    }
                };
            });
        } else if hover_allowed && let Some(hit) = response_hit {
            let comments = annotation_hover_comments(hit.annotations(annotation_page));
            if !comments.is_empty() {
                response.on_hover_ui_at_pointer(|ui| {
                    for (index, comment) in comments.iter().enumerate() {
                        if index > 0 {
                            ui.separator();
                        }
                        ui.label(*comment);
                    }
                });
            }
        }
        interaction.cursor_target = pointer_hit.as_ref().map(|hit| {
            let press_kind = hit.press_kind(page_tolerance, text_snapshot, annotation_page, false);
            if press_kind == PagePressKind::Link && !hover_allowed {
                PageCursorTarget::OtherInteractive
            } else {
                press_kind.cursor_target()
            }
        });
        interaction
    }

    /// すべての描画済み PDF ページの外側にある灰色のビューポート領域を処理する。
    pub(crate) fn interact_background(
        &mut self,
        ui: &mut Ui,
        view_rect: Rect,
        page_rects: &[Rect],
        excluded_rects: &[Rect],
        selection_present: bool,
    ) -> PageInteraction {
        let mut interaction = PageInteraction::default();
        let (primary_pressed, primary_released, pointer_position, press_origin) =
            ui.input(|input| {
                (
                    input.pointer.button_pressed(PointerButton::Primary),
                    input.pointer.button_released(PointerButton::Primary),
                    input.pointer.latest_pos(),
                    input.pointer.press_origin(),
                )
            });
        let contains_background = |position| {
            view_rect.contains(position)
                && page_rects.iter().all(|rect| !rect.contains(position))
                && excluded_rects.iter().all(|rect| !rect.contains(position))
                && ui.ctx().layer_id_at(position) == Some(ui.layer_id())
        };
        if primary_pressed
            && matches!(self.primary_interaction, PrimaryInteraction::Idle)
            && let Some(origin) = press_origin
                .or(pointer_position)
                .filter(|pos| contains_background(*pos))
        {
            self.primary_interaction = PrimaryInteraction::Background {
                pan: BlankPanState::new(origin),
                clear_selection_on_click: selection_present,
            };
        }

        let drag_threshold = ui
            .ctx()
            .options(|options| options.input_options.max_click_dist);
        if let PrimaryInteraction::Background {
            pan,
            clear_selection_on_click,
        } = &mut self.primary_interaction
        {
            if let Some(position) = pointer_position {
                interaction.pan_delta = update_blank_pan(pan, position, drag_threshold);
            }
            if primary_released {
                interaction.clear_selection = *clear_selection_on_click && !pan.active;
                self.cancel_primary_interaction();
            }
        }

        if pointer_position.is_some_and(contains_background) {
            interaction.cursor_target = Some(PageCursorTarget::Background);
        }
        interaction
    }

    // =================================================================
    // ジェスチャーの状態確認とキャンセル
    // =================================================================
    /// 共有ビューポートが現在プライマリボタンのジェスチャーを所有しているか報告する。
    pub(crate) fn primary_interaction_in_progress(&self) -> bool {
        !matches!(self.primary_interaction, PrimaryInteraction::Idle)
    }

    /// 空白ページのパンがドラッグしきい値を越えたか報告する。
    pub(crate) fn blank_pan_in_progress(&self) -> bool {
        match &self.primary_interaction {
            PrimaryInteraction::Page {
                press: PagePrimaryPress::BlankPan(pan),
                ..
            }
            | PrimaryInteraction::Background { pan, .. } => pan.active,
            _ => false,
        }
    }

    /// 選択やスクロール位置を変更せず、ページが所有するプライマリ入力をキャンセルする。
    pub(crate) fn cancel_primary_interaction(&mut self) {
        self.primary_interaction = PrimaryInteraction::Idle;
    }
}

// =================================================================
// ポインター位置のヒット判定
// =================================================================
pub(super) fn page_hover_is_allowed(
    externally_suppressed: bool,
    selection_drag_active: bool,
    context_menu_open: bool,
) -> bool {
    // 別のポインタ所有の注釈操作または文書操作が有効な間はツールチップを作らず、
    // 同じヒットを取り合わないようにする。
    !externally_suppressed && !selection_drag_active && !context_menu_open
}

struct PagePointHit<'a> {
    point: PagePoint,
    page_index: usize,
    link: Option<&'a PageLink>,
    selection: Option<&'a SelectionSnapshot>,
    inside_selection: OnceCell<bool>,
    annotations: OnceCell<Vec<&'a AnnotationSnapshot>>,
    kind: OnceCell<PagePressKind>,
}

impl<'a> PagePointHit<'a> {
    fn new(
        point: PagePoint,
        page_index: usize,
        text: Option<&'a TextPageSnapshot>,
        selection: Option<&'a SelectionSnapshot>,
    ) -> Self {
        Self {
            point,
            page_index,
            link: text.and_then(|snapshot| snapshot.link_at(point)),
            selection,
            inside_selection: OnceCell::new(),
            annotations: OnceCell::new(),
            kind: OnceCell::new(),
        }
    }

    fn inside_selection(&self) -> bool {
        *self.inside_selection.get_or_init(|| {
            self.selection.is_some_and(|selection| {
                selection_contains_point(selection, self.page_index, self.point)
            })
        })
    }

    fn annotations(&self, page: Option<&'a AnnotationPageSnapshot>) -> &[&'a AnnotationSnapshot] {
        self.annotations.get_or_init(|| {
            page.map_or_else(Vec::new, |page| {
                annotations_at_point(&page.annotations, self.point)
            })
        })
    }

    fn press_kind(
        &self,
        glyph_tolerance: f32,
        text_snapshot: Option<&TextPageSnapshot>,
        annotation_page: Option<&'a AnnotationPageSnapshot>,
        needs_annotation_details: bool,
    ) -> PagePressKind {
        *self.kind.get_or_init(|| {
            if self.link.is_some() {
                return PagePressKind::Link;
            }
            if self.inside_selection() {
                return PagePressKind::Selection;
            }
            let Some(text_snapshot) = text_snapshot else {
                return PagePressKind::Unavailable;
            };
            if let Some(glyph) =
                snap_to_glyph_with_max_distance(&text_snapshot.glyphs, self.point, glyph_tolerance)
            {
                return PagePressKind::Text(glyph);
            }
            let Some(annotation_page) = annotation_page else {
                // 注釈メタデータが届くまでは、テキスト以外のページ領域を占有済みとして扱う。
                // これにより、ワーカーがまだ記述していない Highlight を通過してパンすることを防ぐ。
                // グリフ選択は引き続き利用できる。
                return PagePressKind::Unavailable;
            };
            let annotation_hit = if let Some(annotations) = self.annotations.get() {
                !annotations.is_empty()
            } else if needs_annotation_details {
                !self.annotations(Some(annotation_page)).is_empty()
            } else {
                annotation_page.annotations.iter().any(|annotation| {
                    annotation
                        .quads
                        .iter()
                        .any(|quad| quad.contains(self.point))
                })
            };
            if annotation_hit {
                return PagePressKind::Annotation;
            }
            let independent_hit = text_snapshot
                .non_text_targets
                .iter()
                .any(|quad| quad.contains(self.point));
            // このビューアーが現在すべての種類に専用の左クリック操作を提供していなくても、
            // フォームと画像はポインタ領域を引き続き所有する。
            if independent_hit {
                PagePressKind::OtherInteractive
            } else {
                PagePressKind::Blank
            }
        })
    }
}

// =================================================================
// クリック・ドラッグの判定と余白のパン
// =================================================================
#[cfg(test)]
pub(super) fn classify_page_press(
    page_index: usize,
    point: PagePoint,
    glyph_tolerance: f32,
    text_snapshot: Option<&TextPageSnapshot>,
    selection: Option<&SelectionSnapshot>,
    annotation_page: Option<&AnnotationPageSnapshot>,
) -> PagePressKind {
    PagePointHit::new(point, page_index, text_snapshot, selection).press_kind(
        glyph_tolerance,
        text_snapshot,
        annotation_page,
        false,
    )
}

pub(super) fn glyph_hit_tolerance_in_page_points(
    screen_rect: Rect,
    bounds: PageRect,
    logical_tolerance: f32,
) -> f32 {
    if screen_rect.width() <= 0.0 || screen_rect.height() <= 0.0 {
        return 0.0;
    }
    // egui のクリック許容値は DPI 非依存の論理ポイントで表されている。描画済みページの
    // スケールを通じて変換することで、固定デバイスピクセルしきい値なしに PDF の各ズームで
    // 同じ画面上のヒット半径を保つ。
    let page_units_per_screen_x = bounds.width() / screen_rect.width();
    let page_units_per_screen_y = bounds.height() / screen_rect.height();
    logical_tolerance * page_units_per_screen_x.max(page_units_per_screen_y)
}

pub(super) fn selection_drag_exceeds_threshold(
    origin: Pos2,
    current: Pos2,
    threshold: f32,
) -> bool {
    // このしきい値は egui の論理ポイントによるクリック許容値なので、ネイティブ DPI と
    // アプリケーションのズーム設定をまたいでも判定が一貫する。
    origin.distance_sq(current) > threshold * threshold
}

pub(super) fn update_blank_pan(
    pan: &mut BlankPanState,
    pointer_position: Pos2,
    drag_threshold: f32,
) -> Option<Vec2> {
    if !pan.active {
        if !selection_drag_exceeds_threshold(pan.origin, pointer_position, drag_threshold) {
            return None;
        }
        pan.active = true;
        let delta = pointer_position - pan.origin;
        pan.last_position = pointer_position;
        return (delta != Vec2::ZERO).then_some(delta);
    }

    let delta = pointer_position - pan.last_position;
    pan.last_position = pointer_position;
    (delta != Vec2::ZERO).then_some(delta)
}

// =================================================================
// PDF のカーソル
// =================================================================
/// 操作状態を変更せず、1つの PDF フレームに対するカーソルを返す。
pub(crate) fn pdf_cursor_icon(
    target: Option<PageCursorTarget>,
    _autoscroll_active: bool,
    blank_pan_active: bool,
) -> CursorIcon {
    if blank_pan_active {
        // 開始済みのパンではテキスト上を通過しても4方向矢印を維持し、
        // カスタム画像ではなく egui の標準カーソルを使う。
        CursorIcon::AllScroll
    } else {
        // 中ボタンのオートスクロールでは意図的に対象カーソルを上書きしないため、
        // ホイールを押してもカーソルだけが視覚的に変化することはない。
        match target {
            Some(PageCursorTarget::Text) => CursorIcon::Text,
            Some(PageCursorTarget::Link) => CursorIcon::PointingHand,
            Some(
                PageCursorTarget::Annotation
                | PageCursorTarget::OtherInteractive
                | PageCursorTarget::Blank
                | PageCursorTarget::Background,
            )
            | None => CursorIcon::Default,
        }
    }
}
