#[cfg(debug_assertions)]
use super::diagnostics::{debug_duration, debug_yes_no, format_memory, milliseconds};
use super::*;
use crate::domain::settings::{
    DEFAULT_WHEEL_SCROLL_SPEED_PERCENT, MAX_WHEEL_SCROLL_SPEED_PERCENT,
    MIN_WHEEL_SCROLL_SPEED_PERCENT,
};
#[cfg(windows)]
use crate::platform::windows::default_apps::{default_app_menu_item, open_default_apps_settings};
use crate::ui::icons::{TOOLBAR_CONTROL_HEIGHT, ToolbarIcon, close_icon_segments, icon_button};
use crate::ui::sidebar::{show_highlights, show_outline};
use crate::ui::tabs::{
    SplitMenuAction, TabPresentation, paint_tab_insertion_feedback, show_tab_bar,
};
use crate::ui::workspace::{split_drop_highlight, split_drop_placement, tab_insertion_index};

// 最初の 3 桁分を確保してツールバーの列幅を安定させる。長い文書では必要な
// 桁数をすべて測定し、ページ入力を切り詰めたり拒否したりしない。
pub(super) const PAGE_INPUT_MINIMUM_COLUMNS: usize = 3;

pub(super) const THUMBNAIL_MAX_WIDTH: u32 = 160;
pub(super) const THUMBNAIL_MAX_HEIGHT: u32 = 220;
const THUMBNAIL_ROW_HEIGHT: f32 = 248.0;

impl PrototypeApp {
    // =================================================================
    // メニューとツールバー
    // =================================================================
    pub(super) fn menu_bar(&mut self, root_ui: &mut egui::Ui) {
        let mut open_requested = false;
        let mut print_requested = false;
        let mut close_current_requested = false;
        let mut close_all_requested = false;
        let mut restore_closed_requested = false;
        let mut exit_requested = false;
        let mut about_requested = false;
        let mut copy_requested = false;
        let mut highlight_requested = false;
        let mut undo_requested = false;
        let mut default_zoom_mode_change = self.settings.default_zoom_mode;
        let mut default_display_mode_change = self.settings.default_display_mode;
        let mut wheel_speed_change = None;
        #[cfg(windows)]
        let mut default_apps_requested = false;
        egui::Panel::top("menu-bar").show(root_ui, |ui| {
            egui::MenuBar::new().ui(ui, |ui| {
                ui.menu_button("ファイル", |ui| {
                    if ui.button("PDFを開く…").clicked() {
                        open_requested = true;
                        ui.close();
                    }
                    let print_label = if cfg!(windows) {
                        "印刷…    Ctrl+P"
                    } else {
                        "印刷…（このOSでは非対応）"
                    };
                    if ui
                        .add_enabled(
                            cfg!(windows) && self.can_print(),
                            egui::Button::new(print_label),
                        )
                        .clicked()
                    {
                        print_requested = true;
                        ui.close();
                    }
                    ui.separator();
                    if ui
                        .add_enabled(
                            self.active_index()
                                .is_some_and(|index| !self.documents[index].is_printing()),
                            egui::Button::new("現在のタブを閉じる"),
                        )
                        .clicked()
                    {
                        close_current_requested = true;
                        ui.close();
                    }
                    if ui
                        .add_enabled(
                            !self.documents.is_empty(),
                            egui::Button::new("すべてのタブを閉じる"),
                        )
                        .clicked()
                    {
                        close_all_requested = true;
                        ui.close();
                    }
                    ui.separator();
                    if ui
                        .add_enabled(
                            self.can_restore_closed_tab(),
                            egui::Button::new("閉じたタブを開く    Ctrl+Shift+T"),
                        )
                        .clicked()
                    {
                        restore_closed_requested = true;
                        ui.close();
                    }
                    ui.separator();
                    if ui.button("終了").clicked() {
                        exit_requested = true;
                        ui.close();
                    }
                });
                ui.menu_button("編集", |ui| {
                    if ui
                        .add_enabled(self.can_undo(), egui::Button::new("元に戻す    Ctrl+Z"))
                        .clicked()
                    {
                        undo_requested = true;
                        ui.close();
                    }
                    ui.separator();
                    if ui
                        .add_enabled(
                            self.can_copy_selection(),
                            egui::Button::new("コピー    Ctrl+C"),
                        )
                        .clicked()
                    {
                        copy_requested = true;
                        ui.close();
                    }
                    if ui
                        .add_enabled(
                            self.can_create_highlight(),
                            egui::Button::new("ハイライト    H"),
                        )
                        .clicked()
                    {
                        highlight_requested = true;
                        ui.close();
                    }
                });
                ui.menu_button("表示", |ui| {
                    ui.checkbox(&mut self.sidebar_open, "サイドバー");
                    ui.separator();
                    if let Some(index) = self.active_index() {
                        if ui.button("目次").clicked() {
                            self.sidebar_open = true;
                            self.sidebar_tab = SidebarTab::Outline;
                            ui.close();
                        }
                        if ui.button("サムネイル").clicked() {
                            self.sidebar_open = true;
                            self.sidebar_tab = SidebarTab::Thumbnails;
                            ui.close();
                        }
                        if ui.button("ハイライト一覧").clicked() {
                            self.sidebar_open = true;
                            self.sidebar_tab = SidebarTab::Highlights;
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("幅に合わせる").clicked() {
                            self.documents[index].view.zoom_mode = ZoomMode::FitWidth;
                            ui.close();
                        }
                        if ui.button("ページ全体").clicked() {
                            self.documents[index].view.zoom_mode = ZoomMode::FitPage;
                            ui.close();
                        }
                        ui.separator();
                        if ui.button("連続表示").clicked() {
                            self.cancel_active_viewport_interaction();
                            self.documents[index].set_display_mode(DisplayMode::Continuous);
                            ui.close();
                        }
                        if ui.button("単一ページ表示").clicked() {
                            self.cancel_active_viewport_interaction();
                            self.documents[index].set_display_mode(DisplayMode::SinglePage);
                            ui.close();
                        }
                    }
                });
                let settings_menu = ui.menu_button("設定", |ui| {
                    #[cfg(windows)]
                    if !self.default_apps_menu_open {
                        self.refresh_default_apps_state();
                    }
                    ui.label("新規PDFの既定表示");
                    ui.horizontal(|ui| {
                        ui.label("倍率");
                        ui.radio_value(
                            &mut default_zoom_mode_change,
                            DefaultZoomMode::FitWidth,
                            "幅に合わせる",
                        );
                        ui.radio_value(
                            &mut default_zoom_mode_change,
                            DefaultZoomMode::FitPage,
                            "ページ全体",
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.label("表示方式");
                        ui.radio_value(
                            &mut default_display_mode_change,
                            DefaultDisplayMode::Continuous,
                            "連続表示",
                        );
                        ui.radio_value(
                            &mut default_display_mode_change,
                            DefaultDisplayMode::SinglePage,
                            "単一ページ表示",
                        );
                    });
                    ui.separator();
                    let mut wheel_scroll_speed = self.settings.wheel_scroll_speed;
                    if ui
                        .add(
                            egui::Slider::new(
                                &mut wheel_scroll_speed,
                                MIN_WHEEL_SCROLL_SPEED_PERCENT..=MAX_WHEEL_SCROLL_SPEED_PERCENT,
                            )
                            .text("マウスホイールのスクロール速度")
                            .suffix("%"),
                        )
                        .changed()
                    {
                        wheel_speed_change = Some(wheel_scroll_speed);
                    }
                    if self.settings.wheel_scroll_speed != DEFAULT_WHEEL_SCROLL_SPEED_PERCENT
                        && ui.button("既定値に戻す").clicked()
                    {
                        wheel_speed_change = Some(DEFAULT_WHEEL_SCROLL_SPEED_PERCENT);
                        ui.close();
                    }
                    ui.separator();
                    ui.checkbox(&mut self.restore_enabled, "前回のセッションを復元");
                    #[cfg(windows)]
                    {
                        ui.separator();
                        ui.checkbox(&mut self.auto_rotate_print, "印刷時に用紙の向きを自動回転");
                        if let DefaultAppState::Unavailable(error) = &self.default_apps_state {
                            ui.label("既定のPDFアプリ状態を確認できませんでした。");
                            ui.label(error);
                        }
                        let (label, enabled) = default_app_menu_item(&self.default_apps_state);
                        if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
                            default_apps_requested = true;
                            ui.close();
                        }
                    }
                });
                #[cfg(windows)]
                {
                    self.default_apps_menu_open = settings_menu.inner.is_some();
                }
                #[cfg(not(windows))]
                let _ = settings_menu;
                ui.menu_button("ヘルプ", |ui| {
                    if ui.button("LunaPDFについて").clicked() {
                        about_requested = true;
                        ui.close();
                    }
                });
            });
        });

        if open_requested {
            self.pick_pdf_and_open();
        }
        if print_requested {
            self.print();
        }
        if restore_closed_requested {
            self.restore_closed_tab();
        }
        if close_current_requested && let Some(index) = self.active_index() {
            self.close_tab(index);
        }
        if close_all_requested {
            self.request_close_all();
        }
        if exit_requested {
            root_ui.ctx().send_viewport_cmd(ViewportCommand::Close);
        }
        if about_requested {
            self.about_open = true;
        }
        if self.about_open {
            egui::Window::new("LunaPDFについて")
                .open(&mut self.about_open)
                .collapsible(false)
                .resizable(false)
                .show(root_ui.ctx(), |ui| {
                    ui.heading("LunaPDF");
                    ui.label(format!("Version {}", env!("CARGO_PKG_VERSION")));
                });
        }
        if copy_requested {
            self.copy_selection(root_ui.ctx());
        }
        if highlight_requested {
            self.create_highlight();
        }
        if undo_requested {
            self.undo();
        }
        self.set_default_zoom_mode(default_zoom_mode_change);
        self.set_default_display_mode(default_display_mode_change);
        if let Some(percent) = wheel_speed_change {
            self.set_wheel_scroll_speed(root_ui.ctx(), percent);
        }
        #[cfg(windows)]
        if default_apps_requested && let Err(error) = open_default_apps_settings() {
            self.error = Some(format!(
                "Windowsの既定のアプリ設定を開けませんでした。詳細: {error}"
            ));
        }
    }

    pub(super) fn toolbar(&mut self, root_ui: &mut egui::Ui) {
        let mut search_changed = false;
        let mut search_cleared = false;
        let mut search_navigation = None;
        let mut submitted_page = None;
        let mut page_delta_requested = None;
        let mut open_requested = false;
        let mut print_requested = false;

        let toolbar_frame = egui::Frame::side_top_panel(root_ui.style()).stroke(egui::Stroke::new(
            1.0,
            root_ui.visuals().widgets.noninteractive.bg_stroke.color,
        ));
        let toolbar_panel = egui::Panel::top("toolbar").frame(toolbar_frame);
        toolbar_panel.show(root_ui, |ui| {
            // ウィンドウが狭くてもスクロールで 1 行を保つ。折り返すと機能上のグループ内の
            // コントロールが分離される。
            egui::ScrollArea::horizontal()
                .id_salt("toolbar-scroll")
                .show(ui, |ui| {
                    // 中央揃えの前にスクロール内容を制約する。そうしないと上部パネルが
                    // ここで残りのウィンドウ高さを提供してしまう。
                    ui.set_height(TOOLBAR_CONTROL_HEIGHT);
                    // 固定行の中で中央揃えにし、ラベル、TextEdit、区切り、アイコンの対象を
                    // 1 本の視覚軸にそろえる。
                    ui.horizontal_centered(|ui| {
                        // PDF を開いていない間もサイドバーの枠を安定させ、最初の文書を読み込んだ
                        // ときに残りのツールバー群が移動しないようにする。
                        let sidebar_enabled = self
                            .active_index()
                            .is_some_and(|index| self.documents[index].info.is_some());
                        if icon_button(
                            ui,
                            ToolbarIcon::Sidebar,
                            sidebar_enabled,
                            sidebar_enabled && self.sidebar_open,
                            "サイドバーを表示/非表示",
                        )
                        .clicked()
                        {
                            self.sidebar_open = !self.sidebar_open;
                        }
                        open_requested =
                            icon_button(ui, ToolbarIcon::Open, true, false, "PDFを開く (Ctrl+O)")
                                .clicked();
                        let print_enabled = cfg!(windows) && self.can_print();
                        let print_tooltip = if cfg!(windows) {
                            "印刷 (Ctrl+P)"
                        } else {
                            "このOSでは印刷に対応していません"
                        };
                        print_requested = icon_button(
                            ui,
                            ToolbarIcon::Print,
                            print_enabled,
                            false,
                            print_tooltip,
                        )
                        .clicked();
                        ui.separator();

                        let Some(index) = self.active_index() else {
                            ui.label("PDFをドロップするか、開くボタンから選択してください");
                            return;
                        };
                        let document_id = self.documents[index].document_id;
                        let page_count = self.documents[index]
                            .info
                            .as_ref()
                            .map(|info| info.page_bounds.len())
                            .unwrap_or(0);
                        let current_page = self.documents[index].view.current_page;

                        ui.label("ページ:");
                        let page_id = page_number_id(document_id);
                        if !ui.memory(|memory| memory.has_focus(page_id)) {
                            self.documents[index].page_input = (current_page + 1).to_string();
                        }
                        let page_input_width = page_number_input_width(ui, page_count);
                        let page_response = ui.add_sized(
                            [page_input_width, TOOLBAR_CONTROL_HEIGHT],
                            toolbar_singleline_text_edit(&mut self.documents[index].page_input)
                                .id(page_id)
                                .desired_width(page_input_width)
                                .horizontal_align(egui::Align::Center),
                        );
                        let enter_pressed = page_response.has_focus()
                            && ui.input(|input| input.key_pressed(Key::Enter));
                        if enter_pressed || page_response.lost_focus() {
                            submitted_page = Some(self.documents[index].page_input.clone());
                        }
                        ui.label(format!("/ {page_count}"));
                        if icon_button(
                            ui,
                            ToolbarIcon::Previous,
                            current_page > 0,
                            false,
                            "前のページ (PageUp)",
                        )
                        .clicked()
                        {
                            page_delta_requested = Some(-1);
                        }
                        if icon_button(
                            ui,
                            ToolbarIcon::Next,
                            current_page + 1 < page_count,
                            false,
                            "次のページ (PageDown)",
                        )
                        .clicked()
                        {
                            page_delta_requested = Some(1);
                        }
                        ui.separator();
                        if icon_button(ui, ToolbarIcon::ZoomOut, true, false, "縮小").clicked() {
                            self.zoom_by(1.0 / 1.1);
                        }
                        ui.label(format!("{:.0}%", self.documents[index].view.zoom * 100.0));
                        if icon_button(ui, ToolbarIcon::ZoomIn, true, false, "拡大").clicked() {
                            self.zoom_by(1.1);
                        }
                        if icon_button(
                            ui,
                            ToolbarIcon::FitWidth,
                            true,
                            self.documents[index].view.zoom_mode == ZoomMode::FitWidth,
                            "幅に合わせる",
                        )
                        .clicked()
                        {
                            self.documents[index].view.zoom_mode = ZoomMode::FitWidth;
                        }
                        if icon_button(
                            ui,
                            ToolbarIcon::FitPage,
                            true,
                            self.documents[index].view.zoom_mode == ZoomMode::FitPage,
                            "ページ全体を表示",
                        )
                        .clicked()
                        {
                            self.documents[index].view.zoom_mode = ZoomMode::FitPage;
                        }
                        ui.separator();
                        let continuous =
                            self.documents[index].view.display_mode == DisplayMode::Continuous;
                        if icon_button(ui, ToolbarIcon::Continuous, true, continuous, "連続表示")
                            .clicked()
                        {
                            self.cancel_active_viewport_interaction();
                            self.documents[index].set_display_mode(DisplayMode::Continuous);
                        }
                        if icon_button(
                            ui,
                            ToolbarIcon::SinglePage,
                            true,
                            !continuous,
                            "単一ページ表示",
                        )
                        .clicked()
                        {
                            self.cancel_active_viewport_interaction();
                            self.documents[index].set_display_mode(DisplayMode::SinglePage);
                        }
                        let highlight_tooltip = self.documents[index]
                            .info
                            .as_ref()
                            .and_then(|info| info.highlight_capability.restriction())
                            .unwrap_or("選択範囲をハイライト (H)");
                        if icon_button(
                            ui,
                            ToolbarIcon::Highlight,
                            self.can_create_highlight(),
                            false,
                            highlight_tooltip,
                        )
                        .clicked()
                        {
                            self.create_highlight();
                        }
                        ui.separator();

                        let tab = &mut self.documents[index];
                        let search = &mut tab.search;
                        let ime_composing = &mut tab.search_ime_composing;
                        let response = ui.add_sized(
                            [180.0, TOOLBAR_CONTROL_HEIGHT],
                            toolbar_singleline_text_edit(&mut search.query)
                                .id(search_query_id(document_id))
                                .desired_width(180.0)
                                // egui の単行入力は既定で Enter 時にフォーカスを手放す。
                                .return_key(None)
                                .margin(egui::Margin {
                                    left: 4,
                                    right: 24,
                                    top: 2,
                                    bottom: 2,
                                })
                                .hint_text("PDF内を検索"),
                        );
                        search_changed = response.changed();
                        let ime_was_composing = *ime_composing;
                        // 合成外の空 Preedit/Commit は egui も無視するため、通常の Enter を妨げない。
                        let ime_event = if response.has_focus() {
                            ui.input(|input| {
                                let mut ime_event = false;
                                for event in &input.events {
                                    match event {
                                        Event::Ime(egui::ImeEvent::Preedit { text, .. }) => {
                                            ime_event |= !text.is_empty() || *ime_composing;
                                            *ime_composing = !text.is_empty();
                                        }
                                        Event::Ime(egui::ImeEvent::Commit(text)) => {
                                            ime_event |= !text.is_empty() || *ime_composing;
                                            *ime_composing = false;
                                        }
                                        _ => {}
                                    }
                                }
                                ime_event
                            })
                        } else {
                            *ime_composing = false;
                            false
                        };
                        let enter = ui.input(|input| input.key_pressed(Key::Enter));
                        if response.has_focus()
                            && enter
                            && !search_changed
                            && !ime_was_composing
                            && !ime_event
                        {
                            search_navigation = Some(!ui.input(|input| input.modifiers.shift));
                        }
                        if !search.query.is_empty() {
                            let close_rect = Rect::from_center_size(
                                Pos2::new(response.rect.right() - 13.0, response.rect.center().y),
                                Vec2::splat(18.0),
                            );
                            let close_response = ui.interact(
                                close_rect,
                                Id::new(("search-clear", document_id)),
                                Sense::click(),
                            );
                            if close_response.clicked() {
                                search.query.clear();
                                search_cleared = true;
                            }
                            let color = ui.visuals().widgets.inactive.fg_stroke.color;
                            for segment in close_icon_segments(close_rect) {
                                ui.painter().line_segment(segment, Stroke::new(1.5, color));
                            }
                        }
                        let match_count = search.match_count();
                        let selected = search.selected.and_then(|cursor| search.ordinal(cursor));
                        let count = format!("{} / {match_count}", selected.unwrap_or(0));
                        let progress = if search.in_progress {
                            format!("{count} · {}/{}", search.completed_pages, page_count)
                        } else {
                            count
                        };
                        ui.label(progress);
                        if search.truncated {
                            ui.label("上限に到達");
                        }
                        if icon_button(
                            ui,
                            ToolbarIcon::Previous,
                            match_count > 0,
                            false,
                            "前の検索結果 (Shift+Enter)",
                        )
                        .clicked()
                        {
                            search_navigation = Some(false);
                        }
                        if icon_button(
                            ui,
                            ToolbarIcon::Next,
                            match_count > 0,
                            false,
                            "次の検索結果 (Enter)",
                        )
                        .clicked()
                        {
                            search_navigation = Some(true);
                        }
                    });
                });
        });

        if open_requested {
            self.pick_pdf_and_open();
        }
        if print_requested {
            self.print();
        }
        if let Some(index) = self.active_index() {
            if let Some(page) = submitted_page {
                self.submit_page_number(index, &page);
            }
            if let Some(delta) = page_delta_requested {
                self.move_page(delta);
            }
            if search_cleared {
                self.cancel_search(index);
            } else if search_changed {
                self.begin_search(index);
            } else if let Some(forward) = search_navigation {
                self.navigate_search(index, forward);
            }
        }
    }

    // =================================================================
    // 診断表示とエラーバナー
    // =================================================================
    pub(super) fn status_panel(&self, _root_ui: &mut egui::Ui) {
        #[cfg(debug_assertions)]
        egui::Panel::bottom("debug-status").show(_root_ui, |ui| {
            egui::CollapsingHeader::new("デバッグ情報")
                .default_open(false)
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(&self.status);
                        if let Some(index) = self.active_index() {
                            let tab = &self.documents[index];
                            if let Some(info) = &tab.info {
                                ui.separator();
                                ui.label(format!("open {:.1} ms", milliseconds(info.open_time)));
                                ui.label(format!("Highlights: {}", info.highlight_count));
                                // 明示した方式により、開発時の診断で遅い全体書き換えと停止した保存を
                                // 区別できる。
                                if info.can_save_incrementally {
                                    ui.label("incremental save");
                                } else {
                                    ui.label("full-file rewrite");
                                }
                                if let Some(memory) = info.physical_memory_bytes {
                                    ui.label(format_memory(memory));
                                }
                            }
                            let current_tile = tab
                                .tile_state.cache
                                .values()
                                .find(|cached| cached.tile.page_index == tab.view.current_page);
                            if let Some(cached) = current_tile {
                                ui.label(format!(
                                    "render {:.1} ms @ {:.2}x",
                                    milliseconds(cached.tile.render_time),
                                    cached.tile.scale
                                ));
                                if let Some(memory) = cached.tile.physical_memory_bytes {
                                    ui.label(format_memory(memory));
                                }
                            }
                            if let Some(selection) = &tab.selection {
                                ui.label(format!(
                                    "text {:.1} ms",
                                    milliseconds(selection.extraction_time)
                                ));
                            }
                            if let Some(measurement) = &tab.render_performance.page_transition {
                                ui.separator();
                                ui.label(format!(
                                    "page {}: first {}, full {}, cache {}, prefetch {}",
                                    measurement.target_page + 1,
                                    debug_duration(measurement.first_exact_tile),
                                    debug_duration(measurement.full_exact_viewport),
                                    debug_yes_no(measurement.cache_hit),
                                    debug_yes_no(measurement.prefetch_used),
                                ));
                            }
                            if let Some(measurement) = &tab.render_performance.zoom {
                                ui.separator();
                                ui.label(format!(
                                    "zoom {:.0}%: provisional {}, final-input→first {}, full {}, discarded {}",
                                    measurement.target_zoom * 100.0,
                                    debug_duration(measurement.provisional_display),
                                    debug_duration(measurement.first_exact_tile),
                                    debug_duration(measurement.full_exact_viewport),
                                    measurement.discarded_intermediate_requests,
                                ));
                            }
                        }
                        ui.separator();
                        if self.gpu_lru.is_empty() {
                            ui.label("GPU tiles: empty");
                        } else {
                            ui.label(format!(
                                "GPU tiles: {} ({:.1}/{:.0} MiB)",
                                self.gpu_lru.len(),
                                self.gpu_lru.current_bytes() as f64 / 1_048_576.0,
                                self.gpu_lru.budget() as f64 / 1_048_576.0,
                            ));
                        }
                    });
                });
        });
    }

    pub(super) fn error_banner(&mut self, root_ui: &mut egui::Ui) {
        let active_index = self.active_index();
        let app_error = self.error.clone();
        let document_error = active_index.and_then(|index| self.documents[index].error.clone());
        let page_input_error =
            active_index.and_then(|index| self.documents[index].page_input_error.clone());
        let conflict_index =
            active_index.filter(|index| self.documents[*index].external_conflict.is_some());
        if app_error.is_none()
            && document_error.is_none()
            && page_input_error.is_none()
            && conflict_index.is_none()
        {
            return;
        }
        egui::Panel::top("persistent-error-banner").show(root_ui, |ui| {
            if let Some(error) = app_error.as_deref() {
                ui.horizontal(|ui| {
                    ui.colored_label(Color32::LIGHT_RED, error);
                    let dismiss = ui.scope_builder(
                        UiBuilder::new().id(Id::new("dismiss-app-error")),
                        |ui| ui.small_button("×").on_hover_text("エラーを閉じる"),
                    );
                    if dismiss.inner.clicked() {
                        self.error = None;
                    }
                });
            }
            if let (Some(index), Some(error)) = (active_index, document_error.as_deref()) {
                ui.horizontal(|ui| {
                    ui.colored_label(Color32::LIGHT_RED, error);
                    let dismiss = ui.scope_builder(
                        UiBuilder::new().id(Id::new("dismiss-document-error")),
                        |ui| ui.small_button("×").on_hover_text("エラーを閉じる"),
                    );
                    if dismiss.inner.clicked() {
                        self.documents[index].error = None;
                    }
                });
            }
            if let Some(error) = page_input_error.as_deref() {
                ui.colored_label(Color32::LIGHT_RED, error);
            }
            if let Some(index) = conflict_index {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    "外部でPDFが更新されました。未保存の編集を保護するため自動再読み込みを停止しています。",
                );
                if ui.button("編集版を別名保存して外部版を読み込む").clicked() {
                    self.save_conflicted_document_as(index);
                }
                let document_id = self.documents[index].document_id;
                let reload = ui.scope_builder(
                    UiBuilder::new().id(Id::new("discard-and-reload")),
                    |ui| ui.button("保存しないで更新"),
                );
                if reload.inner.clicked() {
                    self.request_conflicted_document_reload_confirmation(document_id);
                }
            }
        });
    }

    // =================================================================
    // タブバーとドラッグ＆ドロップ
    // =================================================================
    pub(super) fn tab_bar(&mut self, root_ui: &mut egui::Ui) -> Option<TabBarOutput> {
        if self.documents.is_empty() {
            return None;
        }

        let tab_to_reveal = self.tab_to_reveal.take();
        let editor_dirty_document = self
            .annotation_editor
            .as_ref()
            .filter(|editor| editor.is_dirty() || editor.mutation_in_flight)
            .map(|editor| editor.document_id);
        let mut output = None;
        egui::Panel::top("tabs").show(root_ui, |ui| {
            let result = show_tab_bar(ui, &self.tabs, tab_to_reveal, |index| {
                let document = &self.documents[index];
                TabPresentation {
                    dirty: document.has_unsaved_changes()
                        || editor_dirty_document == Some(document.document_id),
                    can_close: !document.is_printing(),
                }
            });
            self.apply_tab_bar_actions(&result);
            if self.tab_drag.is_some() {
                paint_tab_insertion_feedback(ui, &result);
            }
            output = Some(result);
        });
        output
    }

    fn apply_tab_bar_actions(&mut self, output: &TabBarOutput) {
        if let Some(source) = output.drag_started {
            self.tab_drag = Some(TabDragState { source });
        }
        if let Some(tab_id) = output.select
            && let Some(index) = self.tabs.tab_registry_index(tab_id)
        {
            self.select_tab(index);
        }
        if let Some(tab_id) = output.close
            && let Some(index) = self.tabs.tab_registry_index(tab_id)
        {
            self.close_tab(index);
        }
        let Some(action) = output.menu_action else {
            return;
        };
        let previous = self.active_index();
        let previously_visible = self.visible_indices();
        let transition_tabs = match action {
            SplitMenuAction::Swap(group_id) => self
                .tabs
                .split_group(group_id)
                .map(|group| group.tabs().to_vec())
                .unwrap_or_default(),
            SplitMenuAction::Unsplit(group_id) => self
                .tabs
                .split_group(group_id)
                .map(|group| vec![group.tab(SplitSide::Second)])
                .unwrap_or_default(),
            SplitMenuAction::SetDirection(_, _) => Vec::new(),
        };
        let changed = match action {
            SplitMenuAction::SetDirection(group_id, direction) => {
                self.tabs.set_split_direction(group_id, direction)
            }
            SplitMenuAction::Swap(group_id) => self.tabs.swap_split_members(group_id),
            SplitMenuAction::Unsplit(group_id) => self.tabs.unsplit(group_id),
        };
        if changed {
            for tab_id in transition_tabs {
                if let Some(index) = self.tabs.tab_registry_index(tab_id) {
                    self.documents[index].prepare_for_pane_transition();
                }
            }
            self.cancel_all_viewport_interactions();
            self.sync_pane_viewports();
            if let Some(index) = self.active_index() {
                self.activate_document(index, previous, &previously_visible);
            }
        }
    }

    pub(super) fn paint_pdf_drop_feedback(
        &self,
        ui: &egui::Ui,
        tab_bar: Option<&TabBarOutput>,
        outputs: &[PaneUiOutput],
    ) {
        let Some(drag) = self.tab_drag else {
            return;
        };
        let TabDragSource::Tab(dragged_tab) = drag.source else {
            return;
        };
        let Some(pointer) = ui.input(|input| input.pointer.hover_pos()) else {
            return;
        };
        if foreground_layer_blocks_pane_input(ui.ctx().layer_id_at(pointer))
            || tab_bar.is_some_and(|bar| bar.bar_rect.contains(pointer))
        {
            return;
        }
        if outputs.len() == 1
            && outputs[0].tab_id != dragged_tab
            && let Some(placement) = split_drop_placement(outputs[0].pdf_rect, pointer)
        {
            let highlight = split_drop_highlight(outputs[0].pdf_rect, placement);
            ui.painter().rect_filled(
                highlight,
                4.0,
                ui.visuals().selection.bg_fill.gamma_multiply(0.35),
            );
        } else if outputs.len() == 2
            && let Some(target) = outputs
                .iter()
                .find(|output| output.tab_id != dragged_tab && output.pdf_rect.contains(pointer))
        {
            ui.painter().rect_filled(
                target.pdf_rect,
                4.0,
                ui.visuals().selection.bg_fill.gamma_multiply(0.25),
            );
        }
    }

    pub(super) fn finish_tab_drag(
        &mut self,
        ui: &egui::Ui,
        tab_bar: Option<&TabBarOutput>,
        outputs: &[PaneUiOutput],
    ) {
        let Some(tab_bar) = tab_bar else {
            return;
        };
        if !tab_bar.drag_released {
            return;
        }
        let Some(drag) = self.tab_drag.take() else {
            return;
        };
        let Some(pointer) = ui.input(|input| input.pointer.hover_pos()) else {
            return;
        };
        if foreground_layer_blocks_pane_input(ui.ctx().layer_id_at(pointer)) {
            return;
        }
        let previous = self.active_index();
        let previously_visible = self.visible_indices();
        let mut changed = false;
        let mut transitioned_tabs = Vec::new();
        if tab_bar.bar_rect.contains(pointer) {
            let insertion = tab_insertion_index(&tab_bar.entry_rects, pointer.x);
            changed = match drag.source {
                TabDragSource::Group(group_id) => self.tabs.reorder_split(group_id, insertion),
                TabDragSource::Tab(tab_id) => {
                    let same_group = self.tabs.split_for_tab(tab_id).map(|group| group.id());
                    let pointer_member =
                        tab_bar.tab_ids.iter().zip(&tab_bar.tab_rects).find_map(
                            |(candidate, rect)| rect.contains(pointer).then_some(*candidate),
                        );
                    let pointer_group = tab_bar
                        .group_rects
                        .iter()
                        .find_map(|(group_id, rect)| rect.contains(pointer).then_some(*group_id));
                    match same_group {
                        Some(group_id) if pointer_group == Some(group_id) => {
                            let swap_requested = pointer_member.is_some_and(|candidate| {
                                candidate != tab_id
                                    && self.tabs.split_for_tab(candidate).map(|group| group.id())
                                        == Some(group_id)
                            });
                            if swap_requested {
                                if let Some(group) = self.tabs.split_group(group_id) {
                                    transitioned_tabs.extend(group.tabs());
                                }
                                self.tabs.swap_split_members(group_id)
                            } else {
                                false
                            }
                        }
                        Some(_) => {
                            let second_tab = self
                                .tabs
                                .split_for_tab(tab_id)
                                .map(|group| group.tab(SplitSide::Second));
                            let extracted = self.tabs.extract_split_member(tab_id, insertion);
                            if extracted {
                                // 解除後は両方とも単独表示の第1面になるため、元の第2面だけ
                                // 新しいScrollArea IDへ中央アンカーを引き継ぐ。
                                transitioned_tabs.extend(second_tab);
                            }
                            extracted
                        }
                        None => self.tabs.reorder_single(tab_id, insertion),
                    }
                }
            };
        } else if let TabDragSource::Tab(tab_id) = drag.source {
            if outputs.len() == 1 {
                if let Some(placement) = split_drop_placement(outputs[0].pdf_rect, pointer) {
                    let collapsed_second_tab = self
                        .tabs
                        .split_for_tab(tab_id)
                        .map(|group| group.tab(SplitSide::Second));
                    changed = self.tabs.create_split(tab_id, outputs[0].tab_id, placement);
                    if changed {
                        // 別セットから第1面を持ち出す場合、残る第2面も単独表示の
                        // 第1面へ移るためアンカー引継ぎが必要になる。
                        transitioned_tabs.extend(collapsed_second_tab);
                        transitioned_tabs.extend([tab_id, outputs[0].tab_id]);
                    }
                }
            } else if let Some(target) = outputs
                .iter()
                .find(|output| output.pdf_rect.contains(pointer))
            {
                let group_id = self
                    .tabs
                    .active_split()
                    .expect("two visible tabs require an active split")
                    .id();
                if let Some(displaced) =
                    self.tabs
                        .replace_split_member(group_id, target.side, tab_id)
                {
                    changed = true;
                    transitioned_tabs.extend([tab_id, displaced]);
                }
            }
        }
        if !changed {
            return;
        }

        for tab_id in transitioned_tabs {
            if let Some(index) = self.tabs.tab_registry_index(tab_id) {
                self.documents[index].prepare_for_pane_transition();
            }
        }
        self.cancel_all_viewport_interactions();
        self.sync_pane_viewports();
        if let Some(index) = self.active_index() {
            self.activate_document(index, previous, &previously_visible);
        }
    }

    // =================================================================
    // サイドバーとサムネイル表示
    // =================================================================
    pub(super) fn sidebar_panel(&mut self, root_ui: &mut egui::Ui) {
        if !self.sidebar_open {
            return;
        }
        let mut selected_page = None;
        let mut highlight_action = None;
        egui::Panel::left("document-sidebar")
            .default_size(220.0)
            .size_range(180.0..=360.0)
            .resizable(true)
            .show(root_ui, |ui| {
                ui.horizontal(|ui| {
                    if icon_button(
                        ui,
                        ToolbarIcon::Outline,
                        true,
                        self.sidebar_tab == SidebarTab::Outline,
                        "目次",
                    )
                    .clicked()
                    {
                        self.sidebar_tab = SidebarTab::Outline;
                    }
                    if icon_button(
                        ui,
                        ToolbarIcon::Thumbnails,
                        true,
                        self.sidebar_tab == SidebarTab::Thumbnails,
                        "サムネイル",
                    )
                    .clicked()
                    {
                        self.sidebar_tab = SidebarTab::Thumbnails;
                    }
                    if icon_button(
                        ui,
                        ToolbarIcon::Highlight,
                        true,
                        self.sidebar_tab == SidebarTab::Highlights,
                        "ハイライト一覧",
                    )
                    .clicked()
                    {
                        self.sidebar_tab = SidebarTab::Highlights;
                    }
                });
                ui.separator();
                let Some(index) = self.active_index() else {
                    return;
                };
                match self.sidebar_tab {
                    SidebarTab::Outline => {
                        if let Some(outline) = &self.documents[index].outline {
                            if outline.is_empty() {
                                ui.label("目次はありません");
                            } else {
                                selected_page = show_outline(ui, outline);
                            }
                        } else {
                            ui.spinner();
                            ui.label("目次を読み込み中…");
                        }
                    }
                    SidebarTab::Thumbnails => {
                        selected_page = self.thumbnail_sidebar(ui, index);
                    }
                    SidebarTab::Highlights => {
                        self.documents[index].start_highlight_index();
                        let index_state = &self.documents[index].highlight_index;
                        let action = show_highlights(
                            ui,
                            &index_state.pages,
                            index_state.total_pages,
                            index_state.in_flight.is_some(),
                            index_state.error.as_deref(),
                        );
                        if let (Some(revision), Some(action)) = (index_state.revision, action) {
                            highlight_action = Some((revision, action));
                        }
                    }
                }
            });
        if let Some(index) = self.active_index()
            && let Some(page) = selected_page
        {
            self.documents[index].jump_to_page(page);
        }
        if let Some(index) = self.active_index()
            && let Some((revision, action)) = highlight_action
        {
            self.handle_highlight_sidebar_action(index, revision, action);
        }
    }

    fn thumbnail_sidebar(&mut self, ui: &mut egui::Ui, index: usize) -> Option<usize> {
        let (page_count, revision) = self.documents[index]
            .info
            .as_ref()
            .map(|info| (info.page_bounds.len(), info.revision))?;
        let tab = &mut self.documents[index];
        let thumbnail_lru = &mut self.thumbnail_lru;
        let mut selected_page = None;
        egui::ScrollArea::vertical().show_rows(
            ui,
            THUMBNAIL_ROW_HEIGHT,
            page_count,
            |ui, visible_rows| {
                for page_index in visible_rows {
                    let key = ThumbnailCacheKey::for_page(tab.document_id, page_index, revision);
                    tab.request_thumbnail(page_index, key);
                    ui.allocate_ui_with_layout(
                        Vec2::new(ui.available_width(), THUMBNAIL_ROW_HEIGHT),
                        egui::Layout::top_down(egui::Align::Center),
                        |ui| {
                            if thumbnail_lru.get(&key).is_some()
                                && let Some(cached) = tab.thumbnails.get(&key)
                            {
                                let available_width = ui.available_width().max(1.0);
                                let scale = (available_width / cached.thumbnail.pixel_width as f32)
                                    .min(1.0);
                                let size = Vec2::new(
                                    cached.thumbnail.pixel_width as f32 * scale,
                                    cached.thumbnail.pixel_height as f32 * scale,
                                );
                                let image = egui::Image::new((cached.texture.id(), size))
                                    .sense(egui::Sense::click());
                                if ui.add(image).clicked() {
                                    selected_page = Some(page_index);
                                }
                            } else if tab.failed_thumbnails.contains(&key) {
                                ui.add_space(THUMBNAIL_MAX_HEIGHT as f32 / 2.0);
                                ui.label("サムネイルを読み込めませんでした");
                                if ui.button("再試行").clicked() {
                                    // 永続的な PDF エラーで毎フレーム再試行してはならない。
                                    // 明示的なユーザー操作だけが再キューする。
                                    tab.failed_thumbnails.remove(&key);
                                    tab.request_thumbnail(page_index, key);
                                }
                            } else {
                                ui.add_space(THUMBNAIL_MAX_HEIGHT as f32 / 2.0);
                                ui.spinner();
                            }
                            if ui
                                .selectable_label(
                                    tab.view.current_page == page_index,
                                    format!("{}ページ", page_index + 1),
                                )
                                .clicked()
                            {
                                selected_page = Some(page_index);
                            }
                        },
                    );
                }
            },
        );
        selected_page
    }
}

// =================================================================
// ページ番号欄とツールバーの入力部品
// =================================================================
pub(super) fn page_number_input_columns(page_count: usize) -> usize {
    page_count
        .max(1)
        .to_string()
        .len()
        .max(PAGE_INPUT_MINIMUM_COLUMNS)
}

/// 固定高さのクリップ矩形内で `Galley` を中央揃えにするツールバー用 1 行エディターを構築する。
///
/// フォント調整は `Galley` 内の字形を移動する。この整列は TextEdit 内の `Galley` の位置だけを
/// 決めるため、固定字形オフセットを別途加えない。
pub(super) fn toolbar_singleline_text_edit(text: &mut dyn egui::TextBuffer) -> egui::TextEdit<'_> {
    egui::TextEdit::singleline(text).vertical_align(egui::Align::Center)
}

pub(super) fn page_number_input_width(ui: &egui::Ui, page_count: usize) -> f32 {
    let sample = "9".repeat(page_number_input_columns(page_count));
    let font_id = egui::TextStyle::Body.resolve(ui.style());
    let text_width = ui.fonts_mut(|fonts| {
        fonts
            .layout_no_wrap(sample, font_id, Color32::WHITE)
            .size()
            .x
    });
    let frame_padding = ui.spacing().button_padding.x * 2.0;
    (text_width + frame_padding).max(ui.spacing().interact_size.x + frame_padding)
}

pub(super) fn page_number_id(document_id: u64) -> Id {
    Id::new(("pdf-page-number", document_id))
}
