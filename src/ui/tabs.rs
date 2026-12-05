use eframe::egui::{
    self, Id, LayerId, PointerButton, Pos2, Rect, Sense, Stroke, StrokeKind, UiBuilder, Vec2, pos2,
};

use crate::domain::tabs::{SplitDirection, SplitGroupId, SplitSide, TabEntry, TabId, TabState};

use super::icons::close_icon_segments;
use super::workspace::{foreground_layer_blocks_pane_input, tab_insertion_index};

// egui の操作領域の最小高さ 18 ポイントを保ち、24 ポイントの閉じる操作領域と
// 最小幅でも読めるタイトル領域を確保し、従来無制限だったファイル名を
// 一般的なデスクトップのタブ幅に収める。
const TAB_MIN_WIDTH: f32 = 96.0;
const TAB_MAX_WIDTH: f32 = 240.0;
const TAB_HEIGHT: f32 = 24.0;
const TAB_HORIZONTAL_PADDING: f32 = 8.0;
const TAB_CLOSE_WIDTH: f32 = 24.0;
const TAB_CONTENT_GAP: f32 = 4.0;
const TAB_ITEM_SPACING: f32 = 1.0;

const TAB_CLOSE_ICON_STROKE_WIDTH: f32 = 1.5;

// ドラッグ中のタブ影がポインターとdrop境界を隠さず、通常タブと同程度の
// 情報量を保つための論理ポイント値。
const TAB_DRAG_PREVIEW_OFFSET: f32 = 12.0;
const TAB_DRAG_PREVIEW_PADDING: f32 = 8.0;

#[derive(Clone, Copy, Debug)]
pub(crate) struct TabContentRects {
    pub(crate) selection: Rect,
    pub(crate) title: Rect,
    pub(crate) close: Rect,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum TabDragSource {
    Tab(TabId),
    Group(SplitGroupId),
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum SplitMenuAction {
    SetDirection(SplitGroupId, SplitDirection),
    Swap(SplitGroupId),
    Unsplit(SplitGroupId),
}

#[derive(Debug)]
pub(crate) struct TabBarOutput {
    pub(crate) bar_rect: Rect,
    pub(crate) entry_rects: Vec<Rect>,
    pub(crate) tab_rects: Vec<Rect>,
    pub(crate) tab_ids: Vec<TabId>,
    pub(crate) group_rects: Vec<(SplitGroupId, Rect)>,
    pub(crate) select: Option<TabId>,
    pub(crate) close: Option<TabId>,
    pub(crate) drag_started: Option<TabDragSource>,
    pub(crate) drag_released: bool,
    pub(crate) menu_action: Option<SplitMenuAction>,
}

pub(crate) struct TabPresentation {
    pub(crate) dirty: bool,
    pub(crate) can_close: bool,
}

struct TabPaintState<'a> {
    selected: bool,
    can_close: bool,
    select_response: &'a egui::Response,
    close_response: &'a egui::Response,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TabPointerAction {
    Select,
    Close,
}

// =================================================================
// タブバーとタブの描画
// =================================================================
pub(crate) fn show_tab_bar(
    ui: &mut egui::Ui,
    tabs: &TabState,
    tab_to_reveal: Option<usize>,
    presentation: impl Fn(usize) -> TabPresentation,
) -> TabBarOutput {
    let entries = tabs.entries();
    let active_tab = tabs.active_tab_id();
    let bar_size = Vec2::new(ui.available_width(), TAB_HEIGHT);
    let (bar_rect, _) = ui.allocate_exact_size(bar_size, Sense::hover());
    let member_count = tabs.tabs().len();
    let tab_width = tab_width_for_count(
        ui.available_width(),
        entries.len(),
        TAB_ITEM_SPACING,
        TAB_MIN_WIDTH,
        TAB_MAX_WIDTH,
    );
    let mut result = TabBarOutput {
        bar_rect,
        entry_rects: Vec::with_capacity(entries.len()),
        tab_rects: Vec::with_capacity(member_count),
        tab_ids: Vec::with_capacity(member_count),
        group_rects: Vec::new(),
        select: None,
        close: None,
        drag_started: None,
        drag_released: false,
        menu_action: None,
    };
    ui.scope_builder(
        UiBuilder::new()
            .id_salt("shared-tab-bar")
            .max_rect(bar_rect),
        |ui| {
            egui::ScrollArea::horizontal()
                .id_salt("shared-tabs-scroll")
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = TAB_ITEM_SPACING;
                        for entry in entries {
                            match entry {
                                TabEntry::Single(tab_id) => {
                                    let (rect, response) = ui.allocate_exact_size(
                                        Vec2::new(tab_width, TAB_HEIGHT),
                                        Sense::hover(),
                                    );
                                    result.entry_rects.push(rect);
                                    result.tab_rects.push(rect);
                                    result.tab_ids.push(*tab_id);
                                    let selected = active_tab == Some(*tab_id);
                                    let (select, close, can_close) = paint_tab_member(
                                        ui,
                                        tabs,
                                        *tab_id,
                                        rect,
                                        selected,
                                        &presentation,
                                    );
                                    if selected && tab_to_reveal == tabs.tab_registry_index(*tab_id)
                                    {
                                        response.scroll_to_me(None);
                                    }
                                    collect_tab_pointer_actions(
                                        *tab_id,
                                        &select,
                                        &close,
                                        can_close,
                                        &mut result,
                                    );
                                }
                                TabEntry::Split(group) => {
                                    const GROUP_HANDLE_HIT_WIDTH: f32 = 18.0;
                                    // 分割セットは通常タブと同じ外幅を二等分する。中央の見た目は
                                    // 境界線だけにしつつ、セット移動用の当たり判定は広く保つ。
                                    let member_width = tab_width / 2.0;
                                    let (group_rect, response) = ui.allocate_exact_size(
                                        Vec2::new(tab_width, TAB_HEIGHT),
                                        Sense::hover(),
                                    );
                                    let first_rect = Rect::from_min_max(
                                        group_rect.min,
                                        pos2(group_rect.left() + member_width, group_rect.bottom()),
                                    );
                                    let handle_rect = Rect::from_center_size(
                                        group_rect.center(),
                                        Vec2::new(GROUP_HANDLE_HIT_WIDTH, TAB_HEIGHT),
                                    );
                                    let second_rect = Rect::from_min_max(
                                        pos2(first_rect.right(), group_rect.top()),
                                        group_rect.max,
                                    );
                                    result.entry_rects.push(group_rect);
                                    result.group_rects.push((group.id(), group_rect));
                                    let active_group = group
                                        .tabs()
                                        .contains(&active_tab.unwrap_or(group.tabs()[0]));
                                    for (side, tab_rect) in [
                                        (SplitSide::First, first_rect),
                                        (SplitSide::Second, second_rect),
                                    ] {
                                        let tab_id = group.tab(side);
                                        result.tab_rects.push(tab_rect);
                                        result.tab_ids.push(tab_id);
                                        let focused = active_tab == Some(tab_id);
                                        let (select, close, can_close) = paint_tab_member(
                                            ui,
                                            tabs,
                                            tab_id,
                                            tab_rect,
                                            focused,
                                            &presentation,
                                        );
                                        split_context_menu(
                                            &select,
                                            group.id(),
                                            &mut result.menu_action,
                                        );
                                        collect_tab_pointer_actions(
                                            tab_id,
                                            &select,
                                            &close,
                                            can_close,
                                            &mut result,
                                        );
                                    }
                                    let group_stroke = if active_group {
                                        ui.visuals().selection.stroke
                                    } else {
                                        ui.visuals().widgets.inactive.bg_stroke
                                    };
                                    ui.painter().rect_stroke(
                                        group_rect,
                                        4.0,
                                        group_stroke,
                                        StrokeKind::Inside,
                                    );
                                    ui.painter().line_segment(
                                        [
                                            pos2(group_rect.center().x, group_rect.top()),
                                            pos2(group_rect.center().x, group_rect.bottom()),
                                        ],
                                        group_stroke,
                                    );
                                    let handle = ui
                                        .interact(
                                            handle_rect,
                                            ui.id().with(("split-group-handle", group.id())),
                                            Sense::click_and_drag(),
                                        )
                                        .on_hover_text("分割セットを移動");
                                    split_context_menu(
                                        &handle,
                                        group.id(),
                                        &mut result.menu_action,
                                    );
                                    if handle.drag_started_by(PointerButton::Primary) {
                                        result.drag_started =
                                            Some(TabDragSource::Group(group.id()));
                                    }
                                    result.drag_released |=
                                        handle.drag_stopped_by(PointerButton::Primary);
                                    if active_group && tab_to_reveal.is_some() {
                                        response.scroll_to_me(None);
                                    }
                                }
                            }
                        }
                    });
                });
        },
    );
    result
}

fn paint_tab_member(
    ui: &mut egui::Ui,
    tabs: &TabState,
    tab_id: TabId,
    tab_rect: Rect,
    selected: bool,
    presentation: &impl Fn(usize) -> TabPresentation,
) -> (egui::Response, egui::Response, bool) {
    let index = tabs
        .tab_registry_index(tab_id)
        .expect("displayed tab must exist in document registry");
    let tab = &tabs.tabs()[index];
    let TabPresentation { dirty, can_close } = presentation(index);
    let marker = if dirty { "● " } else { "" };
    let title = tab
        .path()
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_else(|| tab.path().as_os_str().to_string_lossy());
    let content = tab_content_rects(
        tab_rect,
        TAB_HORIZONTAL_PADDING,
        TAB_CLOSE_WIDTH,
        TAB_CONTENT_GAP,
    );
    let widget_id = ui.id().with(("document-tab", tab_id));
    let select_response = ui
        .interact(
            content.selection,
            widget_id.with("select"),
            Sense::click_and_drag(),
        )
        .on_hover_text(tab.path().display().to_string());
    let close_response = ui.interact(
        content.close,
        widget_id.with("close"),
        if can_close {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    paint_document_tab(
        ui,
        tab_rect,
        content,
        &format!("{marker}{title}"),
        TabPaintState {
            selected,
            can_close,
            select_response: &select_response,
            close_response: &close_response,
        },
    );
    (select_response, close_response, can_close)
}

fn paint_document_tab(
    ui: &egui::Ui,
    tab_rect: Rect,
    content: TabContentRects,
    title: &str,
    state: TabPaintState<'_>,
) {
    let pointer_over_tab = state.select_response.hovered() || state.close_response.hovered();
    let (background, outline) = if state.selected {
        (
            ui.visuals().selection.bg_fill,
            ui.visuals().selection.stroke,
        )
    } else if pointer_over_tab {
        let hovered = &ui.visuals().widgets.hovered;
        (hovered.weak_bg_fill, hovered.bg_stroke)
    } else {
        let inactive = &ui.visuals().widgets.inactive;
        (inactive.weak_bg_fill, inactive.bg_stroke)
    };
    ui.painter()
        .rect(tab_rect, 4.0, background, outline, StrokeKind::Inside);
    if state.selected {
        // 両ペインにはそれぞれ選択タブがあるため、共通UIの対象だけを下線で区別する。
        ui.painter().line_segment(
            [tab_rect.left_bottom(), tab_rect.right_bottom()],
            Stroke::new(2.0, ui.visuals().selection.stroke.color),
        );
    }

    let text_color = if state.selected {
        ui.visuals().strong_text_color()
    } else {
        ui.visuals().text_color()
    };
    let mut title_job = egui::text::LayoutJob::single_section(
        title.to_owned(),
        egui::TextFormat {
            font_id: egui::TextStyle::Button.resolve(ui.style()),
            color: text_color,
            ..Default::default()
        },
    );
    title_job.wrap = egui::epaint::text::TextWrapping::truncate_at_width(content.title.width());
    let title_galley = ui.fonts_mut(|fonts| fonts.layout_job(title_job));
    let title_position = Pos2::new(
        content.title.left(),
        content.title.center().y - title_galley.size().y / 2.0,
    );
    ui.painter()
        .with_clip_rect(content.title)
        .galley(title_position, title_galley, text_color);

    // 閉じる領域はタブ背景を共有し、ホバー時だけ局所的に塗る。旧来の枠付きボタンを
    // 再現せずに、操作箇所を見つけられるようにする。
    if state.can_close && state.close_response.hovered() {
        ui.painter().rect_filled(
            content.close.shrink(2.0),
            3.0,
            ui.visuals().widgets.hovered.weak_bg_fill,
        );
    }
    let close_color = if state.can_close {
        text_color
    } else {
        ui.visuals().weak_text_color()
    };
    let close_stroke = Stroke::new(TAB_CLOSE_ICON_STROKE_WIDTH, close_color);
    for segment in close_icon_segments(content.close) {
        ui.painter().line_segment(segment, close_stroke);
    }
}

/// 水平スクロールへ移行する場合も含め、均等なタブ幅を返す。
pub(crate) fn tab_width_for_count(
    available_width: f32,
    tab_count: usize,
    item_spacing: f32,
    minimum_width: f32,
    maximum_width: f32,
) -> f32 {
    if tab_count == 0 {
        return 0.0;
    }
    let spacing_total = item_spacing * tab_count.saturating_sub(1) as f32;
    let width_for_tabs = (available_width - spacing_total).max(0.0);
    let equal_width = width_for_tabs / tab_count as f32;
    equal_width.clamp(minimum_width, maximum_width)
}

/// 残りのタブ幅をテキストへ割り当てる前に閉じる操作領域を確保する。
pub(crate) fn tab_content_rects(
    tab_rect: Rect,
    horizontal_padding: f32,
    close_width: f32,
    content_gap: f32,
) -> TabContentRects {
    let close = Rect::from_min_max(
        Pos2::new(tab_rect.right() - close_width, tab_rect.top()),
        tab_rect.right_bottom(),
    );
    let title = Rect::from_min_max(
        Pos2::new(tab_rect.left() + horizontal_padding, tab_rect.top()),
        Pos2::new(close.left() - content_gap, tab_rect.bottom()),
    );
    let selection = Rect::from_min_max(tab_rect.min, Pos2::new(close.left(), tab_rect.bottom()));
    TabContentRects {
        selection,
        title,
        close,
    }
}

// =================================================================
// ポインター操作と分割メニュー
// =================================================================
fn collect_tab_pointer_actions(
    tab_id: TabId,
    select: &egui::Response,
    close: &egui::Response,
    can_close: bool,
    output: &mut TabBarOutput,
) {
    if select.drag_started_by(PointerButton::Primary) {
        output.drag_started = Some(TabDragSource::Tab(tab_id));
    }
    output.drag_released |= select.drag_stopped_by(PointerButton::Primary);
    match tab_pointer_action(select.clicked(), select.clicked_by(PointerButton::Middle)) {
        Some(TabPointerAction::Select) => output.select = Some(tab_id),
        Some(TabPointerAction::Close) if can_close => output.close = Some(tab_id),
        Some(TabPointerAction::Close) | None => {}
    }
    if can_close && close.clicked() {
        output.close = Some(tab_id);
    }
}

pub(crate) fn tab_pointer_action(
    primary_clicked: bool,
    middle_clicked: bool,
) -> Option<TabPointerAction> {
    if middle_clicked {
        Some(TabPointerAction::Close)
    } else if primary_clicked {
        Some(TabPointerAction::Select)
    } else {
        None
    }
}

fn split_context_menu(
    response: &egui::Response,
    group_id: SplitGroupId,
    action: &mut Option<SplitMenuAction>,
) {
    response.context_menu(|ui| {
        if ui.button("左右に並べる").clicked() {
            *action = Some(SplitMenuAction::SetDirection(
                group_id,
                SplitDirection::Horizontal,
            ));
            ui.close();
        }
        if ui.button("上下に並べる").clicked() {
            *action = Some(SplitMenuAction::SetDirection(
                group_id,
                SplitDirection::Vertical,
            ));
            ui.close();
        }
        if ui.button("配置を入れ替える").clicked() {
            *action = Some(SplitMenuAction::Swap(group_id));
            ui.close();
        }
        ui.separator();
        if ui.button("分割を解除").clicked() {
            *action = Some(SplitMenuAction::Unsplit(group_id));
            ui.close();
        }
    });
}

// =================================================================
// ドラッグプレビューと挿入位置の表示
// =================================================================
pub(crate) fn paint_tab_insertion_feedback(ui: &egui::Ui, output: &TabBarOutput) {
    let Some(pointer) = ui.input(|input| input.pointer.hover_pos()) else {
        return;
    };
    if foreground_layer_blocks_pane_input(ui.ctx().layer_id_at(pointer)) {
        return;
    }
    if output.bar_rect.contains(pointer) {
        let insertion = tab_insertion_index(&output.entry_rects, pointer.x);
        let line_x = match insertion {
            0 => output
                .entry_rects
                .first()
                .map_or(output.bar_rect.left(), Rect::left),
            index if index == output.entry_rects.len() => output
                .entry_rects
                .last()
                .map_or(output.bar_rect.left(), Rect::right),
            index => {
                let previous = output.entry_rects[index - 1].right();
                let next = output.entry_rects[index].left();
                (previous + next) / 2.0
            }
        };
        ui.painter().line_segment(
            [
                pos2(line_x, output.bar_rect.top()),
                pos2(line_x, output.bar_rect.bottom()),
            ],
            Stroke::new(2.0, ui.visuals().selection.stroke.color),
        );
    }
}

pub(crate) fn paint_tab_drag_preview(ui: &egui::Ui, tabs: &TabState, source: TabDragSource) {
    let Some(pointer) = ui.input(|input| input.pointer.hover_pos()) else {
        return;
    };
    let Some(label) = tab_drag_preview_label(tabs, source) else {
        return;
    };

    let font_id = egui::TextStyle::Button.resolve(ui.style());
    let text_color = ui.visuals().strong_text_color();
    let mut title_job = egui::text::LayoutJob::single_section(
        label,
        egui::TextFormat {
            font_id,
            color: text_color,
            ..Default::default()
        },
    );
    title_job.wrap = egui::epaint::text::TextWrapping::truncate_at_width(
        TAB_MAX_WIDTH - TAB_DRAG_PREVIEW_PADDING * 2.0,
    );
    let galley = ui.fonts_mut(|fonts| fonts.layout_job(title_job));
    let preview_size = Vec2::new(galley.size().x + TAB_DRAG_PREVIEW_PADDING * 2.0, TAB_HEIGHT);
    let bounds = ui.ctx().content_rect();
    let desired = pointer + Vec2::splat(TAB_DRAG_PREVIEW_OFFSET);
    // 画面端でも保持中のタイトルが見えるように、ポインターからずらした矩形だけを
    // content rect内へ制限する。drop判定に使うポインター座標は変更しない。
    let preview_min = pos2(
        desired.x.clamp(
            bounds.left(),
            (bounds.right() - preview_size.x).max(bounds.left()),
        ),
        desired.y.clamp(
            bounds.top(),
            (bounds.bottom() - preview_size.y).max(bounds.top()),
        ),
    );
    let preview_rect = Rect::from_min_size(preview_min, preview_size);
    let painter = ui.ctx().layer_painter(LayerId::new(
        egui::Order::Tooltip,
        Id::new("tab-drag-preview"),
    ));
    painter.rect(
        preview_rect,
        4.0,
        ui.visuals().selection.bg_fill.gamma_multiply(0.92),
        ui.visuals().selection.stroke,
        StrokeKind::Inside,
    );
    painter.galley(
        pos2(
            preview_rect.left() + TAB_DRAG_PREVIEW_PADDING,
            preview_rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        text_color,
    );
}

pub(crate) fn tab_drag_preview_label(tabs: &TabState, source: TabDragSource) -> Option<String> {
    let title = |tab_id| {
        let index = tabs.tab_registry_index(tab_id)?;
        let path = tabs.tabs()[index].path();
        Some(
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.as_os_str().to_string_lossy().into_owned()),
        )
    };
    match source {
        TabDragSource::Tab(tab_id) => title(tab_id),
        TabDragSource::Group(group_id) => {
            let group = tabs.split_group(group_id)?;
            Some(format!(
                "{} ｜ {}",
                title(group.tab(SplitSide::First))?,
                title(group.tab(SplitSide::Second))?
            ))
        }
    }
}

// =================================================================
// 選択・閉じる操作後のスクロール
// =================================================================
pub(crate) fn tab_reveal_for_selection_change(
    previous: Option<usize>,
    selected: usize,
) -> Option<usize> {
    (previous != Some(selected)).then_some(selected)
}

pub(crate) fn tab_reveal_after_close(
    previous: Option<usize>,
    closed: usize,
    current: Option<usize>,
) -> Option<usize> {
    let selected_document_changed = previous == Some(closed);
    selected_document_changed.then_some(current).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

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
        let tab_rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(TAB_MIN_WIDTH, TAB_HEIGHT));
        let content = tab_content_rects(
            tab_rect,
            TAB_HORIZONTAL_PADDING,
            TAB_CLOSE_WIDTH,
            TAB_CONTENT_GAP,
        );

        assert!(content.title.is_positive());
        assert!(content.selection.contains_rect(content.title));
        assert!(content.selection.right() <= content.close.left());
    }

    #[test]
    fn tab_close_region_reaches_tab_right_edge() {
        let tab_rect =
            Rect::from_min_size(Pos2::new(10.0, 5.0), Vec2::new(TAB_MIN_WIDTH, TAB_HEIGHT));
        let content = tab_content_rects(
            tab_rect,
            TAB_HORIZONTAL_PADDING,
            TAB_CLOSE_WIDTH,
            TAB_CONTENT_GAP,
        );

        assert!(content.close.is_positive());
        assert!(tab_rect.contains_rect(content.close));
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
    fn tab_drag_preview_identifies_a_single_tab_and_both_split_members() {
        let mut tabs = TabState::new();
        let first_name = "first.pdf";
        let second_name = "second.pdf";
        tabs.open(PathBuf::from(first_name));
        tabs.open(PathBuf::from(second_name));
        let first = tabs.tabs()[0].id();
        let second = tabs.tabs()[1].id();

        assert_eq!(
            tab_drag_preview_label(&tabs, TabDragSource::Tab(first)).as_deref(),
            Some(first_name)
        );

        assert!(tabs.create_split(first, second, crate::domain::tabs::SplitPlacement::Right));
        let group = tabs.active_split().unwrap();
        let label = tab_drag_preview_label(&tabs, TabDragSource::Group(group.id())).unwrap();

        assert!(label.find(second_name).unwrap() < label.find(first_name).unwrap());
    }
}
