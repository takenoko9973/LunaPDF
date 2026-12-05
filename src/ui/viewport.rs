use std::cell::OnceCell;

use eframe::egui::{
    Color32, CursorIcon, Event, PointerButton, Popup, Pos2, Rect, Sense, Shape, Stroke,
    TextureHandle, Ui, Vec2,
};

use crate::domain::annotation::{
    AnnotationCandidateDecision, AnnotationPageSnapshot, AnnotationSnapshot, annotations_at_point,
    decide_annotation_candidates,
};
use crate::domain::document::{PageRect, RenderedTile, SearchMatch};
use crate::domain::selection::{
    PageLink, PageLinkTarget, PagePoint, PageQuad, SelectionSnapshot, TextPageSnapshot,
    for_each_selection_quad, selected_glyphs, selection_contains_point, snap_to_glyph,
    snap_to_glyph_with_max_distance,
};
use crate::ui::annotation_editor::{
    AnnotationContextTarget, AnnotationUiAction, annotation_hover_comments,
    annotation_menu_candidates, show_annotation_context_menu,
};

#[derive(Default)]
pub(crate) struct PageViewport {
    primary_interaction: PrimaryInteraction,
    context_page: Option<usize>,
    context_target: Option<AnnotationContextTarget>,
}

#[derive(Default)]
pub(crate) struct PageInteraction {
    pub(crate) completed_drag: Option<(usize, PagePoint, PagePoint)>,
    pub(crate) clicked_link: Option<PageLinkTarget>,
    pub(crate) annotation_action: Option<AnnotationUiAction>,
    pub(crate) pan_delta: Option<Vec2>,
    pub(crate) clear_selection: bool,
    pub(crate) cursor_target: Option<PageCursorTarget>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PageCursorTarget {
    Text,
    Link,
    Annotation,
    OtherInteractive,
    Blank,
    Background,
}

#[derive(Default)]
enum PrimaryInteraction {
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

enum PagePrimaryPress {
    TextSelection(TextSelectionDrag),
    BlankPan(BlankPanState),
    Link { link: PageLink, origin: Pos2 },
    Other,
}

#[derive(Clone, Copy)]
enum TextSelectionDrag {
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
    fn suppresses_page_hover(&self) -> bool {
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
struct BlankPanState {
    origin: Pos2,
    last_position: Pos2,
    active: bool,
}

impl BlankPanState {
    fn new(origin: Pos2) -> Self {
        Self {
            origin,
            last_position: origin,
            active: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum PagePressKind {
    Text(PagePoint),
    Blank,
    Selection,
    Link,
    Annotation,
    OtherInteractive,
    Unavailable,
}

impl PagePressKind {
    fn cursor_target(self) -> PageCursorTarget {
        match self {
            Self::Text(_) | Self::Selection => PageCursorTarget::Text,
            Self::Link => PageCursorTarget::Link,
            Self::Annotation => PageCursorTarget::Annotation,
            Self::OtherInteractive | Self::Unavailable => PageCursorTarget::OtherInteractive,
            Self::Blank => PageCursorTarget::Blank,
        }
    }
}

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

pub(crate) struct PageInteractionInput<'a> {
    pub(crate) screen_rect: Rect,
    pub(crate) page_index: usize,
    pub(crate) bounds: PageRect,
    pub(crate) text_snapshot: Option<&'a TextPageSnapshot>,
    pub(crate) selection: Option<&'a SelectionSnapshot>,
    pub(crate) annotation_page: Option<&'a AnnotationPageSnapshot>,
    pub(crate) can_create_highlight: bool,
    pub(crate) suppress_annotation_hover: bool,
    pub(crate) input_excluded_rect: Option<Rect>,
}

impl PageViewport {
    // =================================================================
    // ページタイルと検索結果の描画
    // =================================================================
    /// ページ相対のラスタ位置に1つのタイルを描画する。
    pub(crate) fn paint_tile(
        ui: &Ui,
        page_screen_rect: Rect,
        texture: &TextureHandle,
        tile: &RenderedTile,
    ) {
        let tile_rect = screen_rect_for_tile(page_screen_rect, tile);
        ui.painter().image(
            texture.id(),
            tile_rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
    }

    /// 論理的なテキスト選択を変更せず、検索ジオメトリを描画する。
    pub(crate) fn paint_search_matches(
        ui: &Ui,
        screen_rect: Rect,
        bounds: PageRect,
        matches: &[SearchMatch],
        selected_match: Option<usize>,
    ) {
        for (match_index, search_match) in matches.iter().enumerate() {
            // 別の色で Enter 選択中の結果を見えるようにしつつ、他のヒットは
            // 文書全体の検索コンテキストとして残す。
            let selected = selected_match == Some(match_index);
            let (fill, stroke) = if selected {
                (
                    Color32::from_rgba_unmultiplied(255, 185, 30, 96),
                    Color32::from_rgb(220, 120, 0),
                )
            } else {
                (
                    Color32::from_rgba_unmultiplied(80, 170, 255, 72),
                    Color32::from_rgb(35, 110, 210),
                )
            };
            for quad in &search_match.quads {
                paint_quad(
                    ui,
                    screen_rect,
                    bounds,
                    *quad,
                    fill,
                    Stroke::new(1.5, stroke),
                );
            }
        }
    }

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

    // =================================================================
    // ドラッグ選択範囲の描画
    // =================================================================
    fn paint_drag_preview(
        ui: &Ui,
        screen_rect: Rect,
        bounds: PageRect,
        text_snapshot: &TextPageSnapshot,
        start: PagePoint,
        current: PagePoint,
    ) {
        let Some(selected) = selected_glyphs(&text_snapshot.glyphs, start, current) else {
            return;
        };
        for_each_selection_quad(selected, |quad| {
            paint_quad(
                ui,
                screen_rect,
                bounds,
                quad,
                Color32::from_rgba_unmultiplied(255, 210, 0, 56),
                Stroke::NONE,
            );
        });
    }
}

// =================================================================
// ポインター位置のヒット判定
// =================================================================
fn page_hover_is_allowed(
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
fn classify_page_press(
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

fn glyph_hit_tolerance_in_page_points(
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

fn selection_drag_exceeds_threshold(origin: Pos2, current: Pos2, threshold: f32) -> bool {
    // このしきい値は egui の論理ポイントによるクリック許容値なので、ネイティブ DPI と
    // アプリケーションのズーム設定をまたいでも判定が一貫する。
    origin.distance_sq(current) > threshold * threshold
}

fn update_blank_pan(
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
// ページ座標から画面への描画と座標変換
// =================================================================
/// ラスタタイルのデバイスピクセル範囲を正規化されたページ画面座標へ対応付ける。
pub(crate) fn screen_rect_for_tile(page_screen_rect: Rect, tile: &RenderedTile) -> Rect {
    let page_pixel_width = tile.page_pixel_width as f32;
    let page_pixel_height = tile.page_pixel_height as f32;
    let x0 = tile.spec.pixel_x as f32 / page_pixel_width;
    let y0 = tile.spec.pixel_y as f32 / page_pixel_height;
    let x1 = (tile.spec.pixel_x + tile.spec.pixel_width) as f32 / page_pixel_width;
    let y1 = (tile.spec.pixel_y + tile.spec.pixel_height) as f32 / page_pixel_height;
    Rect::from_min_max(
        Pos2::new(
            page_screen_rect.left() + page_screen_rect.width() * x0,
            page_screen_rect.top() + page_screen_rect.height() * y0,
        ),
        Pos2::new(
            page_screen_rect.left() + page_screen_rect.width() * x1,
            page_screen_rect.top() + page_screen_rect.height() * y1,
        ),
    )
}

fn paint_quad(
    ui: &Ui,
    screen_rect: Rect,
    bounds: PageRect,
    quad: PageQuad,
    fill: Color32,
    stroke: Stroke,
) {
    let points = [
        screen_point_from_page(quad.upper_left, screen_rect, bounds),
        screen_point_from_page(quad.upper_right, screen_rect, bounds),
        screen_point_from_page(quad.lower_right, screen_rect, bounds),
        screen_point_from_page(quad.lower_left, screen_rect, bounds),
    ];
    let quad_rect = Rect::from_points(&points);
    // 線幅とアンチエイリアスで境界付近に残る画素も描画する。
    if ui
        .clip_rect()
        .intersects(quad_rect.expand(stroke.width / 2.0 + 1.0))
    {
        ui.painter()
            .add(Shape::convex_polygon(points.to_vec(), fill, stroke));
    }
}

fn page_point_from_screen(position: Pos2, screen_rect: Rect, bounds: PageRect) -> PagePoint {
    // ポインタ位置を描画済みページの端でクランプし、ウィジェットのすぐ外で終わるドラッグも
    // 有効な PDF 選択点に対応付けられるようにする。
    let x = position.x.clamp(screen_rect.left(), screen_rect.right());
    let y = position.y.clamp(screen_rect.top(), screen_rect.bottom());
    let normalized_x = (x - screen_rect.left()) / screen_rect.width();
    let normalized_y = (y - screen_rect.top()) / screen_rect.height();
    PagePoint::new(
        bounds.x0 + normalized_x * bounds.width(),
        bounds.y0 + normalized_y * bounds.height(),
    )
}

fn screen_point_from_page(point: PagePoint, screen_rect: Rect, bounds: PageRect) -> Pos2 {
    let normalized_x = (point.x - bounds.x0) / bounds.width();
    let normalized_y = (point.y - bounds.y0) / bounds.height();
    Pos2::new(
        screen_rect.left() + normalized_x * screen_rect.width(),
        screen_rect.top() + normalized_y * screen_rect.height(),
    )
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use eframe::egui;

    use super::*;
    use crate::domain::annotation::{
        AnnotationId, AnnotationKind, AnnotationPageSnapshot, AnnotationSnapshot,
    };
    use crate::domain::document::TileSpec;
    use crate::domain::selection::GlyphSnapshot;

    const TEST_POINTER_CLICK_THRESHOLD: f32 = 6.0;

    fn bounds() -> PageRect {
        PageRect {
            x0: 10.0,
            y0: 20.0,
            x1: 110.0,
            y1: 220.0,
        }
    }

    fn tile(spec: TileSpec) -> RenderedTile {
        RenderedTile {
            page_index: 0,
            zoom: 1.0,
            pixels_per_point: 1.0,
            #[cfg(debug_assertions)]
            scale: 1.0,
            generation: 0,
            revision: 0,
            spec,
            page_pixel_width: 1_024,
            page_pixel_height: 512,
            pixels_rgba: Vec::new(),
            bounds: bounds(),
            #[cfg(debug_assertions)]
            render_time: Duration::ZERO,
            #[cfg(debug_assertions)]
            physical_memory_bytes: None,
        }
    }

    #[test]
    fn search_highlight_paints_only_quads_intersecting_the_clip() {
        let context = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::splat(200.0))),
            ..Default::default()
        };
        let bounds = PageRect {
            x0: 0.0,
            y0: 0.0,
            x1: 100.0,
            y1: 100.0,
        };
        let quad = text_snapshot().glyphs[0].quad;
        let offscreen = PageQuad {
            upper_left: PagePoint::new(70.0, 70.0),
            upper_right: PagePoint::new(80.0, 70.0),
            lower_left: PagePoint::new(70.0, 80.0),
            lower_right: PagePoint::new(80.0, 80.0),
        };
        let output = context.run_ui(input, |ui| {
            let page = Rect::from_min_size(ui.clip_rect().min, Vec2::splat(100.0));
            ui.set_clip_rect(Rect::from_min_size(page.min, Vec2::splat(10.0)));
            PageViewport::paint_search_matches(
                ui,
                page,
                bounds,
                &[SearchMatch {
                    quads: vec![quad, offscreen],
                }],
                Some(0),
            );
        });
        let selected_color = Color32::from_rgba_unmultiplied(255, 185, 30, 96);
        assert_eq!(
            output
                .shapes
                .iter()
                .filter(|shape| {
                    matches!(&shape.shape, Shape::Path(path) if path.fill == selected_color)
                })
                .count(),
            1,
        );
    }

    fn text_snapshot() -> TextPageSnapshot {
        TextPageSnapshot {
            page_index: 0,
            revision: 0,
            glyphs: vec![GlyphSnapshot {
                character: 'A',
                quad: PageQuad {
                    upper_left: PagePoint::new(0.0, 0.0),
                    upper_right: PagePoint::new(20.0, 0.0),
                    lower_left: PagePoint::new(0.0, 20.0),
                    lower_right: PagePoint::new(20.0, 20.0),
                },
                line_index: 0,
            }],
            links: Vec::new(),
            non_text_targets: Vec::new(),
        }
    }

    fn selection_frame(
        context: &egui::Context,
        viewport: &mut PageViewport,
        events: Vec<egui::Event>,
    ) -> Option<(usize, PagePoint, PagePoint)> {
        selection_frame_at(context, viewport, events, None)
    }

    fn selection_frame_at(
        context: &egui::Context,
        viewport: &mut PageViewport,
        events: Vec<egui::Event>,
        time: Option<f64>,
    ) -> Option<(usize, PagePoint, PagePoint)> {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, [200.0, 200.0].into())),
            events,
            time,
            ..Default::default()
        };
        let mut completed = None;
        let snapshot = text_snapshot();
        let _output = context.run_ui(input, |ui| {
            completed = viewport
                .interact_at(
                    ui,
                    PageInteractionInput {
                        screen_rect: Rect::from_min_size(
                            Pos2::new(20.0, 20.0),
                            [100.0, 100.0].into(),
                        ),
                        page_index: 0,
                        bounds: PageRect {
                            x0: 0.0,
                            y0: 0.0,
                            x1: 100.0,
                            y1: 100.0,
                        },
                        text_snapshot: Some(&snapshot),
                        selection: None,
                        annotation_page: None,
                        can_create_highlight: false,
                        suppress_annotation_hover: false,
                        input_excluded_rect: None,
                    },
                )
                .completed_drag;
        });
        completed
    }

    fn primary_button_event(position: Pos2, pressed: bool) -> egui::Event {
        pointer_button_event(position, PointerButton::Primary, pressed)
    }

    fn pointer_button_event(position: Pos2, button: PointerButton, pressed: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos: position,
            button,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }
    }

    fn link_frame(
        context: &egui::Context,
        viewport: &mut PageViewport,
        target: PageLinkTarget,
        events: Vec<egui::Event>,
        suppress_hover: bool,
    ) -> (PageInteraction, egui::FullOutput) {
        let mut snapshot = text_snapshot();
        snapshot.links.push(PageLink {
            quad: snapshot.glyphs[0].quad,
            target,
        });
        let mut annotations = annotation_page(&[1]);
        annotations.annotations[0].contents = "注釈コメント".to_owned();
        let mut interaction = PageInteraction::default();
        let output = context.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::splat(200.0))),
                events,
                ..Default::default()
            },
            |ui| {
                interaction = viewport.interact_at(
                    ui,
                    PageInteractionInput {
                        screen_rect: Rect::from_min_size(Pos2::new(20.0, 20.0), Vec2::splat(100.0)),
                        page_index: 0,
                        bounds: PageRect {
                            x0: 0.0,
                            y0: 0.0,
                            x1: 100.0,
                            y1: 100.0,
                        },
                        text_snapshot: Some(&snapshot),
                        selection: None,
                        annotation_page: Some(&annotations),
                        can_create_highlight: false,
                        suppress_annotation_hover: suppress_hover,
                        input_excluded_rect: None,
                    },
                );
            },
        );
        (interaction, output)
    }

    #[test]
    fn pdf_link_hover_highlights_the_quad_and_prioritizes_the_destination_tooltip() {
        for target in [
            PageLinkTarget::ExternalUrl("https://example.com".to_owned()),
            PageLinkTarget::InternalPage { page_index: 2 },
        ] {
            let context = egui::Context::default();
            context.all_styles_mut(|style| {
                style.interaction.tooltip_delay = 0.0;
                style.interaction.show_tooltips_only_when_still = false;
            });
            let mut viewport = PageViewport::default();
            link_frame(&context, &mut viewport, target.clone(), vec![], false);
            link_frame(
                &context,
                &mut viewport,
                target.clone(),
                vec![Event::PointerMoved(Pos2::new(30.0, 30.0))],
                false,
            );
            let (interaction, output) =
                link_frame(&context, &mut viewport, target.clone(), vec![], false);

            assert_eq!(
                pdf_cursor_icon(interaction.cursor_target, false, false),
                CursorIcon::PointingHand
            );
            let link_rect = Rect::from_min_max(Pos2::new(20.0, 20.0), Pos2::new(40.0, 40.0));
            let highlights_link = |shape: &egui::epaint::ClippedShape| {
                matches!(&shape.shape, Shape::Path(path) if Rect::from_points(&path.points) == link_rect
                    && path.fill.a() > 0)
            };
            assert!(output.shapes.iter().any(highlights_link));
            let shows_destination = |text: &str| match &target {
                PageLinkTarget::ExternalUrl(url) => text.contains(url),
                PageLinkTarget::InternalPage { page_index } => {
                    let page_number = (page_index + 1).to_string();
                    text.split(|character: char| !character.is_ascii_digit())
                        .any(|number| number == page_number)
                }
            };
            let labels = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    Shape::Text(text) => Some(text.galley.text()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert!(
                labels.iter().any(|text| shows_destination(text)),
                "expected the destination {target:?}, got {labels:?}"
            );
            assert!(!labels.iter().any(|text| text.contains("注釈コメント")));

            let (interaction, output) =
                link_frame(&context, &mut viewport, target.clone(), vec![], true);
            assert_eq!(
                pdf_cursor_icon(interaction.cursor_target, false, false),
                CursorIcon::Default
            );
            assert!(!output.shapes.iter().any(highlights_link));
            assert!(!output.shapes.iter().any(|shape| {
                matches!(&shape.shape, Shape::Text(text)
                    if shows_destination(text.galley.text()))
            }));
        }
    }

    #[test]
    fn pdf_link_activates_only_on_an_undragged_click_released_on_the_same_link() {
        let on_link = Pos2::new(39.0, 30.0);
        let just_outside = Pos2::new(41.0, 30.0);
        let far_away = Pos2::new(80.0, 30.0);
        let target = PageLinkTarget::InternalPage { page_index: 2 };

        for (pressed_at, intermediate, released_at, clicked) in [
            (on_link, None, on_link, true),
            (on_link, None, just_outside, false),
            (just_outside, None, on_link, false),
            (on_link, None, Pos2::new(21.0, 30.0), false),
            (on_link, Some(far_away), on_link, false),
            (on_link, Some(far_away), far_away, false),
        ] {
            let context = egui::Context::default();
            context.options_mut(|options| {
                options.input_options.max_click_dist = TEST_POINTER_CLICK_THRESHOLD;
            });
            let mut viewport = PageViewport::default();
            link_frame(&context, &mut viewport, target.clone(), vec![], false);
            let (press, _) = link_frame(
                &context,
                &mut viewport,
                target.clone(),
                vec![primary_button_event(pressed_at, true)],
                false,
            );
            assert!(press.clicked_link.is_none());
            let mut events = Vec::new();
            if let Some(position) = intermediate {
                events.push(Event::PointerMoved(position));
            }
            events.push(primary_button_event(released_at, false));
            let (release, _) = link_frame(&context, &mut viewport, target.clone(), events, false);
            assert_eq!(release.clicked_link, clicked.then(|| target.clone()));
        }
    }

    #[test]
    fn page_input_is_limited_to_the_visible_clip_rect_on_every_edge() {
        let page_rect = Rect::from_min_size(Pos2::new(20.0, 20.0), Vec2::splat(100.0));
        let visible_clip = Rect::from_min_max(Pos2::new(50.0, 50.0), Pos2::new(100.0, 100.0));
        for position in [
            Pos2::new(30.0, 70.0),
            Pos2::new(70.0, 30.0),
            Pos2::new(110.0, 70.0),
            Pos2::new(70.0, 110.0),
        ] {
            let context = egui::Context::default();
            let mut viewport = PageViewport::default();
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::splat(160.0))),
                events: vec![
                    egui::Event::PointerMoved(position),
                    primary_button_event(position, true),
                ],
                ..Default::default()
            };
            let snapshot = text_snapshot();
            let annotations = annotation_page(&[]);
            let mut interaction = PageInteraction::default();
            let _output = context.run_ui(input, |ui| {
                // 実アプリと同じlayer上に別UIがあり、ページだけがclipされる状態を再現する。
                ui.interact(page_rect, ui.id().with("surrounding-ui"), Sense::hover());
                ui.set_clip_rect(visible_clip);
                interaction = viewport.interact_at(
                    ui,
                    PageInteractionInput {
                        screen_rect: page_rect,
                        page_index: 0,
                        bounds: PageRect {
                            x0: 0.0,
                            y0: 0.0,
                            x1: 100.0,
                            y1: 100.0,
                        },
                        text_snapshot: Some(&snapshot),
                        selection: None,
                        annotation_page: Some(&annotations),
                        can_create_highlight: false,
                        suppress_annotation_hover: false,
                        input_excluded_rect: None,
                    },
                );
            });

            assert!(!viewport.primary_interaction_in_progress());
            assert!(interaction.cursor_target.is_none());
        }
    }

    fn annotation_page(xrefs: &[i32]) -> AnnotationPageSnapshot {
        AnnotationPageSnapshot {
            page_index: 0,
            revision: 0,
            annotations: xrefs
                .iter()
                .map(|xref| AnnotationSnapshot {
                    id: AnnotationId {
                        page_index: 0,
                        xref: *xref,
                    },
                    kind: AnnotationKind::Highlight,
                    quads: vec![PageQuad {
                        upper_left: PagePoint::new(0.0, 0.0),
                        upper_right: PagePoint::new(20.0, 0.0),
                        lower_left: PagePoint::new(0.0, 20.0),
                        lower_right: PagePoint::new(20.0, 20.0),
                    }],
                    contents: String::new(),
                    color: None,
                    opacity: 1.0,
                    can_edit_contents: true,
                    can_edit_color: true,
                    can_delete: true,
                })
                .collect(),
        }
    }

    fn annotation_frame(
        context: &egui::Context,
        viewport: &mut PageViewport,
        events: Vec<egui::Event>,
        time: f64,
        page: &AnnotationPageSnapshot,
    ) -> PageInteraction {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, [200.0, 200.0].into())),
            events,
            time: Some(time),
            ..Default::default()
        };
        let mut interaction = PageInteraction::default();
        let text = text_snapshot();
        let _output = context.run_ui(input, |ui| {
            interaction = viewport.interact_at(
                ui,
                PageInteractionInput {
                    screen_rect: Rect::from_min_size(Pos2::new(20.0, 20.0), [100.0, 100.0].into()),
                    page_index: 0,
                    bounds: PageRect {
                        x0: 0.0,
                        y0: 0.0,
                        x1: 100.0,
                        y1: 100.0,
                    },
                    text_snapshot: Some(&text),
                    selection: None,
                    annotation_page: Some(page),
                    can_create_highlight: true,
                    suppress_annotation_hover: false,
                    input_excluded_rect: None,
                },
            );
        });
        interaction
    }

    fn selected_glyph() -> SelectionSnapshot {
        SelectionSnapshot {
            page_index: 0,
            generation: 1,
            text: "A".to_owned(),
            display_quads: vec![PageQuad {
                upper_left: PagePoint::new(0.0, 0.0),
                upper_right: PagePoint::new(20.0, 0.0),
                lower_left: PagePoint::new(0.0, 20.0),
                lower_right: PagePoint::new(20.0, 20.0),
            }],
            quads: Vec::new(),
            extraction_time: Duration::ZERO,
        }
    }

    fn page_frame_with_selection(
        context: &egui::Context,
        viewport: &mut PageViewport,
        events: Vec<egui::Event>,
        selection: &SelectionSnapshot,
    ) -> PageInteraction {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::splat(200.0))),
            events,
            ..Default::default()
        };
        let text = text_snapshot();
        let annotations = annotation_page(&[]);
        let mut interaction = PageInteraction::default();
        let _output = context.run_ui(input, |ui| {
            interaction = viewport.interact_at(
                ui,
                PageInteractionInput {
                    screen_rect: Rect::from_min_size(Pos2::new(20.0, 20.0), Vec2::splat(100.0)),
                    page_index: 0,
                    bounds: PageRect {
                        x0: 0.0,
                        y0: 0.0,
                        x1: 100.0,
                        y1: 100.0,
                    },
                    text_snapshot: Some(&text),
                    selection: Some(selection),
                    annotation_page: Some(&annotations),
                    can_create_highlight: true,
                    suppress_annotation_hover: false,
                    input_excluded_rect: None,
                },
            );
        });
        interaction
    }

    fn background_frame(
        context: &egui::Context,
        viewport: &mut PageViewport,
        events: Vec<egui::Event>,
        selection_present: bool,
    ) -> PageInteraction {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::splat(240.0))),
            events,
            ..Default::default()
        };
        let mut interaction = PageInteraction::default();
        let _output = context.run_ui(input, |ui| {
            interaction = viewport.interact_background(
                ui,
                Rect::from_min_size(Pos2::ZERO, Vec2::splat(220.0)),
                &[Rect::from_min_size(
                    Pos2::new(20.0, 20.0),
                    Vec2::splat(100.0),
                )],
                &[],
                selection_present,
            );
        });
        interaction
    }

    #[test]
    fn screen_and_pdf_coordinates_roundtrip_with_nonzero_origin() {
        let screen_rect = Rect::from_min_size(Pos2::new(50.0, 80.0), [200.0, 400.0].into());
        let expected = PagePoint::new(35.0, 170.0);

        let screen = screen_point_from_page(expected, screen_rect, bounds());
        let actual = page_point_from_screen(screen, screen_rect, bounds());

        assert!((actual.x - expected.x).abs() < 0.001);
        assert!((actual.y - expected.y).abs() < 0.001);
    }

    #[test]
    fn page_hover_is_suppressed_by_every_competing_interaction() {
        assert!(page_hover_is_allowed(false, false, false));
        assert!(!page_hover_is_allowed(true, false, false));
        assert!(!page_hover_is_allowed(false, true, false));
        assert!(!page_hover_is_allowed(false, false, true));
    }

    #[test]
    fn glyph_hit_tolerance_tracks_logical_points_across_zoom() {
        let page = PageRect {
            x0: 0.0,
            y0: 0.0,
            x1: 100.0,
            y1: 100.0,
        };
        let at_one_to_one = glyph_hit_tolerance_in_page_points(
            Rect::from_min_size(Pos2::ZERO, Vec2::splat(100.0)),
            page,
            6.0,
        );
        let at_two_times_zoom = glyph_hit_tolerance_in_page_points(
            Rect::from_min_size(Pos2::ZERO, Vec2::splat(200.0)),
            page,
            6.0,
        );

        assert_eq!(at_one_to_one, 6.0);
        assert_eq!(at_two_times_zoom, 3.0);
    }

    #[test]
    fn page_press_distinguishes_text_blank_and_non_text_targets() {
        let mut text = text_snapshot();
        let annotations = annotation_page(&[]);
        assert!(matches!(
            classify_page_press(
                0,
                PagePoint::new(10.0, 10.0),
                6.0,
                Some(&text),
                None,
                Some(&annotations),
            ),
            PagePressKind::Text(_)
        ));
        assert_eq!(
            classify_page_press(
                0,
                PagePoint::new(80.0, 80.0),
                6.0,
                Some(&text),
                None,
                Some(&annotations),
            ),
            PagePressKind::Blank
        );

        text.non_text_targets.push(PageQuad {
            upper_left: PagePoint::new(60.0, 60.0),
            upper_right: PagePoint::new(90.0, 60.0),
            lower_left: PagePoint::new(60.0, 90.0),
            lower_right: PagePoint::new(90.0, 90.0),
        });
        assert_eq!(
            classify_page_press(
                0,
                PagePoint::new(80.0, 80.0),
                6.0,
                Some(&text),
                None,
                Some(&annotations),
            ),
            PagePressKind::OtherInteractive
        );

        let mut no_glyphs = text.clone();
        no_glyphs.glyphs.clear();
        no_glyphs.non_text_targets.clear();
        no_glyphs.links.push(PageLink {
            quad: PageQuad {
                upper_left: PagePoint::new(60.0, 60.0),
                upper_right: PagePoint::new(90.0, 60.0),
                lower_left: PagePoint::new(60.0, 90.0),
                lower_right: PagePoint::new(90.0, 90.0),
            },
            target: PageLinkTarget::InternalPage { page_index: 1 },
        });
        assert_eq!(
            classify_page_press(
                0,
                PagePoint::new(80.0, 80.0),
                6.0,
                Some(&no_glyphs),
                None,
                Some(&annotations),
            ),
            PagePressKind::Link
        );
        no_glyphs.links.clear();
        let highlight = annotation_page(&[17]);
        assert_eq!(
            classify_page_press(
                0,
                PagePoint::new(10.0, 10.0),
                6.0,
                Some(&no_glyphs),
                None,
                Some(&highlight),
            ),
            PagePressKind::Annotation
        );

        let selection = SelectionSnapshot {
            page_index: 0,
            generation: 1,
            text: "selected".to_owned(),
            display_quads: vec![PageQuad {
                upper_left: PagePoint::new(70.0, 70.0),
                upper_right: PagePoint::new(90.0, 70.0),
                lower_left: PagePoint::new(70.0, 90.0),
                lower_right: PagePoint::new(90.0, 90.0),
            }],
            quads: Vec::new(),
            extraction_time: Duration::ZERO,
        };
        assert_eq!(
            classify_page_press(
                0,
                PagePoint::new(80.0, 80.0),
                6.0,
                Some(&no_glyphs),
                Some(&selection),
                Some(&annotations),
            ),
            PagePressKind::Selection
        );
    }

    #[test]
    fn idle_cursor_distinguishes_selectable_text_links_and_other_targets() {
        assert_eq!(
            pdf_cursor_icon(Some(PageCursorTarget::Text), false, false),
            CursorIcon::Text
        );
        assert_eq!(
            pdf_cursor_icon(Some(PageCursorTarget::Link), false, false),
            CursorIcon::PointingHand
        );
        assert_eq!(
            pdf_cursor_icon(Some(PageCursorTarget::Annotation), false, false),
            CursorIcon::Default
        );
        assert_eq!(
            pdf_cursor_icon(Some(PageCursorTarget::OtherInteractive), false, false),
            CursorIcon::Default
        );
        assert_eq!(
            pdf_cursor_icon(Some(PageCursorTarget::Blank), false, false),
            CursorIcon::Default
        );
        assert_eq!(
            pdf_cursor_icon(Some(PageCursorTarget::Background), false, false),
            CursorIcon::Default
        );
        assert_eq!(pdf_cursor_icon(None, false, false), CursorIcon::Default);
    }

    #[test]
    fn cursor_transitions_cover_all_scroll_pan_and_unchanged_autoscroll() {
        for (target, normal_cursor) in [
            (PageCursorTarget::Blank, CursorIcon::Default),
            (PageCursorTarget::Background, CursorIcon::Default),
            (PageCursorTarget::Text, CursorIcon::Text),
            (PageCursorTarget::Link, CursorIcon::PointingHand),
        ] {
            assert_eq!(
                pdf_cursor_icon(Some(target), false, true),
                CursorIcon::AllScroll
            );
            assert_eq!(pdf_cursor_icon(Some(target), true, false), normal_cursor);
        }
    }

    #[test]
    fn selection_target_is_classified_as_text() {
        let selection = selected_glyph();
        let target = classify_page_press(
            0,
            PagePoint::new(10.0, 10.0),
            6.0,
            Some(&text_snapshot()),
            Some(&selection),
            Some(&annotation_page(&[])),
        )
        .cursor_target();

        assert_eq!(target, PageCursorTarget::Text);
    }

    #[test]
    fn cancelling_primary_interaction_removes_pan_and_selection_drag_state() {
        let presses = [
            PagePrimaryPress::TextSelection(TextSelectionDrag::Active {
                start: PagePoint::new(1.0, 2.0),
                current: Some(PagePoint::new(3.0, 4.0)),
            }),
            PagePrimaryPress::BlankPan(BlankPanState {
                origin: Pos2::new(10.0, 20.0),
                last_position: Pos2::new(30.0, 40.0),
                active: true,
            }),
        ];
        for press in presses {
            let mut viewport = PageViewport {
                primary_interaction: PrimaryInteraction::Page {
                    page_index: 0,
                    press,
                    clear_selection_on_click: true,
                },
                ..Default::default()
            };

            viewport.cancel_primary_interaction();

            assert!(!viewport.primary_interaction_in_progress());
            assert!(!viewport.blank_pan_in_progress());
            assert!(!viewport.primary_interaction.suppresses_page_hover());
        }
    }

    #[test]
    fn blank_pan_waits_for_threshold_then_reports_two_axis_pointer_delta() {
        let mut pan = BlankPanState::new(Pos2::new(100.0, 100.0));

        assert_eq!(
            update_blank_pan(&mut pan, Pos2::new(104.0, 103.0), 6.0),
            None
        );
        assert_eq!(
            pdf_cursor_icon(Some(PageCursorTarget::Blank), false, pan.active),
            CursorIcon::Default
        );
        assert_eq!(
            update_blank_pan(&mut pan, Pos2::new(110.0, 108.0), 6.0),
            Some(Vec2::new(10.0, 8.0))
        );
        assert_eq!(
            pdf_cursor_icon(Some(PageCursorTarget::Blank), false, pan.active),
            CursorIcon::AllScroll
        );
        assert_eq!(
            update_blank_pan(&mut pan, Pos2::new(106.0, 115.0), 6.0),
            Some(Vec2::new(-4.0, 7.0))
        );
    }

    #[test]
    fn blank_click_clears_selection_but_blank_pan_keeps_it() {
        let selection = selected_glyph();
        let click_context = egui::Context::default();
        let mut click_viewport = PageViewport::default();
        let blank = Pos2::new(100.0, 100.0);
        page_frame_with_selection(
            &click_context,
            &mut click_viewport,
            vec![primary_button_event(blank, true)],
            &selection,
        );
        let click = page_frame_with_selection(
            &click_context,
            &mut click_viewport,
            vec![primary_button_event(blank, false)],
            &selection,
        );
        assert!(click.clear_selection);
        assert_eq!(click.cursor_target, Some(PageCursorTarget::Blank));
        assert_eq!(
            pdf_cursor_icon(
                click.cursor_target,
                false,
                click_viewport.blank_pan_in_progress()
            ),
            CursorIcon::Default
        );

        let pan_context = egui::Context::default();
        let mut pan_viewport = PageViewport::default();
        page_frame_with_selection(
            &pan_context,
            &mut pan_viewport,
            vec![primary_button_event(blank, true)],
            &selection,
        );
        let moved = page_frame_with_selection(
            &pan_context,
            &mut pan_viewport,
            vec![egui::Event::PointerMoved(Pos2::new(85.0, 90.0))],
            &selection,
        );
        assert_eq!(moved.pan_delta, Some(Vec2::new(-15.0, -10.0)));
        let release = page_frame_with_selection(
            &pan_context,
            &mut pan_viewport,
            vec![primary_button_event(Pos2::new(85.0, 90.0), false)],
            &selection,
        );
        assert!(!release.clear_selection);
    }

    #[test]
    fn gray_background_click_clears_and_drag_pans_in_two_axes() {
        let background = Pos2::new(180.0, 180.0);
        let context = egui::Context::default();
        let mut viewport = PageViewport::default();
        background_frame(
            &context,
            &mut viewport,
            vec![primary_button_event(background, true)],
            true,
        );
        let click = background_frame(
            &context,
            &mut viewport,
            vec![primary_button_event(background, false)],
            true,
        );
        assert!(click.clear_selection);

        let context = egui::Context::default();
        let mut viewport = PageViewport::default();
        let pressed = background_frame(
            &context,
            &mut viewport,
            vec![primary_button_event(background, true)],
            true,
        );
        assert_eq!(pressed.cursor_target, Some(PageCursorTarget::Background));
        assert_eq!(
            pdf_cursor_icon(
                pressed.cursor_target,
                false,
                viewport.blank_pan_in_progress()
            ),
            CursorIcon::Default
        );
        let drag = background_frame(
            &context,
            &mut viewport,
            vec![egui::Event::PointerMoved(Pos2::new(160.0, 150.0))],
            true,
        );
        assert_eq!(drag.pan_delta, Some(Vec2::new(-20.0, -30.0)));
        assert_eq!(
            pdf_cursor_icon(drag.cursor_target, false, viewport.blank_pan_in_progress()),
            CursorIcon::AllScroll
        );
    }

    #[test]
    fn adjacent_tile_rectangles_share_an_exact_screen_edge() {
        let page_rect = Rect::from_min_size(Pos2::new(10.0, 20.0), [800.0, 400.0].into());
        let left = tile(TileSpec {
            pixel_x: 0,
            pixel_y: 0,
            pixel_width: 512,
            pixel_height: 512,
        });
        let right = tile(TileSpec {
            pixel_x: 512,
            pixel_y: 0,
            pixel_width: 512,
            pixel_height: 512,
        });

        let left_rect = screen_rect_for_tile(page_rect, &left);
        let right_rect = screen_rect_for_tile(page_rect, &right);

        assert_eq!(left_rect.right(), right_rect.left());
        assert_eq!(left_rect.left(), page_rect.left());
        assert_eq!(right_rect.right(), page_rect.right());
    }

    #[test]
    fn primary_click_does_not_complete_a_text_selection() {
        let context = egui::Context::default();
        let mut viewport = PageViewport::default();
        let position = Pos2::new(25.0, 25.0);

        assert!(
            selection_frame(
                &context,
                &mut viewport,
                vec![
                    egui::Event::PointerMoved(position),
                    primary_button_event(position, true),
                ],
            )
            .is_none()
        );
        assert!(matches!(
            viewport.primary_interaction,
            PrimaryInteraction::Page {
                page_index: 0,
                press: PagePrimaryPress::TextSelection(_),
                ..
            }
        ));
        assert!(
            selection_frame(
                &context,
                &mut viewport,
                vec![primary_button_event(position, false)],
            )
            .is_none()
        );
    }

    #[test]
    fn subthreshold_pointer_jitter_does_not_complete_a_text_selection() {
        let context = egui::Context::default();
        context.options_mut(|options| {
            options.input_options.max_click_dist = TEST_POINTER_CLICK_THRESHOLD;
        });
        let mut viewport = PageViewport::default();
        let pressed = Pos2::new(25.0, 25.0);
        let jittered = pressed + Vec2::splat(TEST_POINTER_CLICK_THRESHOLD / 3.0);

        assert!(
            selection_frame(
                &context,
                &mut viewport,
                vec![
                    egui::Event::PointerMoved(pressed),
                    primary_button_event(pressed, true),
                ],
            )
            .is_none()
        );
        assert!(matches!(
            viewport.primary_interaction,
            PrimaryInteraction::Page {
                page_index: 0,
                press: PagePrimaryPress::TextSelection(TextSelectionDrag::Pending { origin, .. }),
                ..
            } if origin == pressed
        ));
        assert!(jittered.distance(pressed) < TEST_POINTER_CLICK_THRESHOLD);
        assert!(
            selection_frame(
                &context,
                &mut viewport,
                vec![egui::Event::PointerMoved(jittered)],
            )
            .is_none()
        );
        assert!(
            selection_frame(
                &context,
                &mut viewport,
                vec![primary_button_event(jittered, false)],
            )
            .is_none()
        );
    }

    #[test]
    fn stationary_long_press_does_not_complete_a_text_selection() {
        let context = egui::Context::default();
        let mut viewport = PageViewport::default();
        let position = Pos2::new(25.0, 25.0);

        assert!(
            selection_frame_at(
                &context,
                &mut viewport,
                vec![
                    egui::Event::PointerMoved(position),
                    primary_button_event(position, true),
                ],
                Some(0.0),
            )
            .is_none()
        );
        assert!(selection_frame_at(&context, &mut viewport, Vec::new(), Some(1.0)).is_none());
        assert!(
            selection_frame_at(
                &context,
                &mut viewport,
                vec![primary_button_event(position, false)],
                Some(1.01),
            )
            .is_none()
        );
    }

    #[test]
    fn intentional_short_drag_can_select_one_glyph() {
        let context = egui::Context::default();
        context.options_mut(|options| {
            options.input_options.max_click_dist = TEST_POINTER_CLICK_THRESHOLD;
        });
        let mut viewport = PageViewport::default();
        let pressed = Pos2::new(25.0, 25.0);
        let dragged = pressed + Vec2::X * (TEST_POINTER_CLICK_THRESHOLD + 2.0);

        assert!(
            selection_frame(
                &context,
                &mut viewport,
                vec![
                    egui::Event::PointerMoved(pressed),
                    primary_button_event(pressed, true),
                ],
            )
            .is_none()
        );
        assert!(matches!(
            viewport.primary_interaction,
            PrimaryInteraction::Page {
                page_index: 0,
                press: PagePrimaryPress::TextSelection(TextSelectionDrag::Pending { origin, .. }),
                ..
            } if origin == pressed
        ));
        assert!(dragged.distance(pressed) > TEST_POINTER_CLICK_THRESHOLD);
        assert!(
            selection_frame(
                &context,
                &mut viewport,
                vec![egui::Event::PointerMoved(dragged)],
            )
            .is_none()
        );
        assert!(matches!(
            viewport.primary_interaction,
            PrimaryInteraction::Page {
                press: PagePrimaryPress::TextSelection(TextSelectionDrag::Active { .. }),
                ..
            }
        ));
        let completed = selection_frame(
            &context,
            &mut viewport,
            vec![
                egui::Event::PointerMoved(dragged),
                primary_button_event(dragged, false),
            ],
        )
        .expect("a drag beyond egui's click tolerance should complete");

        assert_eq!(completed.0, 0);
        assert_eq!(completed.1, PagePoint::new(10.0, 10.0));
        assert_eq!(completed.2, PagePoint::new(10.0, 10.0));
    }

    #[test]
    fn drag_threshold_requires_distance_beyond_egui_click_tolerance() {
        let origin = Pos2::new(10.0, 10.0);

        assert!(!selection_drag_exceeds_threshold(
            origin,
            Pos2::new(16.0, 10.0),
            6.0,
        ));
        assert!(selection_drag_exceeds_threshold(
            origin,
            Pos2::new(16.01, 10.0),
            6.0,
        ));
    }

    #[test]
    fn annotation_double_click_opens_one_stable_id_without_selecting_text() {
        let context = egui::Context::default();
        let mut viewport = PageViewport::default();
        let page = annotation_page(&[41]);
        let position = Pos2::new(25.0, 25.0);

        for (time, pressed) in [(0.0, true), (0.01, false), (0.1, true)] {
            let interaction = annotation_frame(
                &context,
                &mut viewport,
                vec![pointer_button_event(
                    position,
                    PointerButton::Primary,
                    pressed,
                )],
                time,
                &page,
            );
            assert!(interaction.completed_drag.is_none());
        }
        let interaction = annotation_frame(
            &context,
            &mut viewport,
            vec![pointer_button_event(
                position,
                PointerButton::Primary,
                false,
            )],
            0.11,
            &page,
        );

        assert_eq!(
            interaction.annotation_action,
            Some(AnnotationUiAction::EditAnnotation(AnnotationId {
                page_index: 0,
                xref: 41,
            }))
        );
        assert!(interaction.completed_drag.is_none());
    }

    #[test]
    fn overlapping_annotation_double_click_requests_candidate_choice() {
        let context = egui::Context::default();
        let mut viewport = PageViewport::default();
        let page = annotation_page(&[41, 52]);
        let position = Pos2::new(25.0, 25.0);

        for (time, pressed) in [(0.0, true), (0.01, false), (0.1, true)] {
            let _interaction = annotation_frame(
                &context,
                &mut viewport,
                vec![pointer_button_event(
                    position,
                    PointerButton::Primary,
                    pressed,
                )],
                time,
                &page,
            );
        }
        let interaction = annotation_frame(
            &context,
            &mut viewport,
            vec![pointer_button_event(
                position,
                PointerButton::Primary,
                false,
            )],
            0.11,
            &page,
        );

        let Some(AnnotationUiAction::ChooseAnnotation(candidates)) = interaction.annotation_action
        else {
            panic!("overlapping annotations should preserve a candidate choice");
        };
        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[0].id.xref, 41);
        assert_eq!(candidates[1].id.xref, 52);
    }

    #[test]
    fn secondary_click_targets_annotation_without_starting_selection() {
        let context = egui::Context::default();
        let mut viewport = PageViewport::default();
        let page = annotation_page(&[41]);
        let position = Pos2::new(25.0, 25.0);

        let _pressed = annotation_frame(
            &context,
            &mut viewport,
            vec![pointer_button_event(
                position,
                PointerButton::Secondary,
                true,
            )],
            0.0,
            &page,
        );
        let released = annotation_frame(
            &context,
            &mut viewport,
            vec![pointer_button_event(
                position,
                PointerButton::Secondary,
                false,
            )],
            0.01,
            &page,
        );

        assert!(released.completed_drag.is_none());
        assert!(!matches!(
            viewport.primary_interaction,
            PrimaryInteraction::Page {
                press: PagePrimaryPress::TextSelection(_),
                ..
            }
        ));
        assert_eq!(viewport.context_page, Some(0));
        assert_eq!(
            viewport
                .context_target
                .as_ref()
                .map(|target| target.candidates[0].id.xref),
            Some(41)
        );
    }

    #[test]
    fn secondary_click_on_current_selection_enables_selection_actions_only() {
        let context = egui::Context::default();
        let mut viewport = PageViewport::default();
        let position = Pos2::new(25.0, 25.0);
        let selected_quad = PageQuad {
            upper_left: PagePoint::new(0.0, 0.0),
            upper_right: PagePoint::new(20.0, 0.0),
            lower_left: PagePoint::new(0.0, 20.0),
            lower_right: PagePoint::new(20.0, 20.0),
        };
        let selection = SelectionSnapshot {
            page_index: 0,
            generation: 1,
            text: "A".to_owned(),
            display_quads: vec![selected_quad],
            quads: vec![selected_quad],
            extraction_time: Duration::ZERO,
        };
        let text = text_snapshot();
        for (time, pressed) in [(0.0, true), (0.01, false)] {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, [200.0, 200.0].into())),
                events: vec![pointer_button_event(
                    position,
                    PointerButton::Secondary,
                    pressed,
                )],
                time: Some(time),
                ..Default::default()
            };
            let _output = context.run_ui(input, |ui| {
                let interaction = viewport.interact_at(
                    ui,
                    PageInteractionInput {
                        screen_rect: Rect::from_min_size(
                            Pos2::new(20.0, 20.0),
                            [100.0, 100.0].into(),
                        ),
                        page_index: 0,
                        bounds: PageRect {
                            x0: 0.0,
                            y0: 0.0,
                            x1: 100.0,
                            y1: 100.0,
                        },
                        text_snapshot: Some(&text),
                        selection: Some(&selection),
                        annotation_page: None,
                        can_create_highlight: true,
                        suppress_annotation_hover: false,
                        input_excluded_rect: None,
                    },
                );
                assert!(interaction.completed_drag.is_none());
            });
        }

        let target = viewport
            .context_target
            .as_ref()
            .expect("selection context target");
        assert!(target.selection_available);
        assert!(target.candidates.is_empty());
    }
}
