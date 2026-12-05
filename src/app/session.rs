use super::*;
use crate::domain::session::{
    SessionEntry, SessionLayout, SessionState, SessionTab, SidebarTab as SessionSidebarTab,
    SplitDirection as SessionSplitDirection,
};
use crate::domain::tabs::{RestoredTabEntry, TabEntry};
#[cfg(windows)]
use crate::platform::windows::default_apps::query_default_app_state;

impl PrototypeApp {
    // =================================================================
    // セッションの復元と保存内容
    // =================================================================
    pub(super) fn restore_session(&mut self, session: SessionState) {
        self.sidebar_open = session.sidebar_open;
        self.sidebar_tab = match session.sidebar_tab {
            SessionSidebarTab::Outline => SidebarTab::Outline,
            SessionSidebarTab::Thumbnails => SidebarTab::Thumbnails,
            SessionSidebarTab::Highlights => SidebarTab::Highlights,
        };

        let saved_tab_count = session.tabs.len();
        let mut runtime_tab_ids = vec![None; saved_tab_count];
        let mut pending_count = 0;
        let mut restored_count = 0;
        let mut skipped_count = 0;
        for (saved_index, tab) in session.tabs.into_iter().enumerate() {
            let opened =
                self.open_document_with_intent(tab.path, OpenIntent::Restored { view: tab.view });
            match opened {
                Some(OpenDocumentResult::Pending(index)) => {
                    runtime_tab_ids[saved_index] = self.tabs.tabs().get(index).map(|tab| tab.id());
                    pending_count += 1;
                }
                Some(OpenDocumentResult::Existing(index)) => {
                    runtime_tab_ids[saved_index] = self.tabs.tabs().get(index).map(|tab| tab.id());
                    restored_count += 1;
                }
                None => skipped_count += 1,
            }
        }

        let (entries, active) = restored_runtime_layout(&session.layout, &runtime_tab_ids);
        // 保存パスが同じ実体へ正規化される場合や消失した場合も、開けたタブだけで
        // 一度に配置を確定し、非同期 Opened の到着順にフォーカスを揺らさない。
        let restored = self.tabs.restore_layout(entries, active);
        debug_assert!(
            restored,
            "validated session must produce a valid runtime layout"
        );
        self.sync_pane_viewports();
        let progress = SessionRestoreProgress {
            requested: saved_tab_count,
            pending: pending_count,
            restored: restored_count,
            skipped: skipped_count,
        };
        self.status = progress.status();
        if progress.pending > 0 {
            self.session_restore_progress = Some(progress);
        } else {
            #[cfg(debug_assertions)]
            self.diagnostics.restore_complete(Instant::now());
        }
    }

    pub(super) fn finish_session_restore(&mut self, opened: bool) {
        let progress = self
            .session_restore_progress
            .as_mut()
            .expect("only pending restored tabs emit completion events");
        progress.finish_one(opened);
        let finished = progress.pending == 0;
        self.status = progress.status();
        if finished {
            self.session_restore_progress = None;
            #[cfg(debug_assertions)]
            self.diagnostics.restore_complete(Instant::now());
        }
    }

    pub(super) fn current_session(&self) -> SessionState {
        let mut session = SessionState {
            restore_enabled: self.restore_enabled,
            sidebar_open: self.sidebar_open,
            sidebar_tab: match self.sidebar_tab {
                SidebarTab::Outline => SessionSidebarTab::Outline,
                SidebarTab::Thumbnails => SessionSidebarTab::Thumbnails,
                SidebarTab::Highlights => SessionSidebarTab::Highlights,
            },
            recent_annotation_colors: self.recent_annotation_colors.clone(),
            ..SessionState::default()
        };
        session.tabs = self
            .tabs
            .tabs()
            .iter()
            .zip(&self.documents)
            .map(|(tab, document)| SessionTab {
                path: tab.path().to_path_buf(),
                view: document.view.to_session(),
            })
            .collect();
        session.layout.entries = self
            .tabs
            .entries()
            .iter()
            .map(|entry| match entry {
                TabEntry::Single(tab_id) => SessionEntry::Single {
                    tab_index: self
                        .tabs
                        .tab_registry_index(*tab_id)
                        .expect("displayed tab must exist in registry"),
                },
                TabEntry::Split(group) => {
                    let tab_indices = group.tabs().map(|tab_id| {
                        self.tabs
                            .tab_registry_index(tab_id)
                            .expect("split member must exist in registry")
                    });
                    SessionEntry::Split {
                        tab_indices,
                        direction: match group.direction() {
                            SplitDirection::Horizontal => SessionSplitDirection::Horizontal,
                            SplitDirection::Vertical => SessionSplitDirection::Vertical,
                        },
                        ratio: group.ratio(),
                        focused_tab: tab_indices[group.focused().index()],
                    }
                }
            })
            .collect();
        session.layout.active_tab = self
            .tabs
            .active_tab_id()
            .and_then(|tab_id| self.tabs.tab_registry_index(tab_id));
        session
    }

    // =================================================================
    // 表示・入力の設定と既定のアプリ
    // =================================================================
    pub(super) fn set_default_display_mode(&mut self, mode: DefaultDisplayMode) {
        if self.settings.default_display_mode == mode {
            return;
        }
        self.settings.default_display_mode = mode;
        if let Err(error) = self.settings_store.save(&self.settings) {
            self.error = Some(format!(
                "表示の既定設定を保存できませんでした。詳細: {error}"
            ));
        }
    }

    pub(super) fn set_default_zoom_mode(&mut self, mode: DefaultZoomMode) {
        if self.settings.default_zoom_mode == mode {
            return;
        }
        self.settings.default_zoom_mode = mode;
        if let Err(error) = self.settings_store.save(&self.settings) {
            self.error = Some(format!(
                "表示の既定設定を保存できませんでした。詳細: {error}"
            ));
        }
    }

    pub(super) fn apply_wheel_scroll_speed(&self, context: &egui::Context) {
        let line_scroll_speed =
            crate::platform::line_scroll_speed(self.settings.wheel_scroll_speed);
        context.memory_mut(|memory| {
            memory.options.input_options.line_scroll_speed = line_scroll_speed;
        });
    }

    pub(super) fn set_wheel_scroll_speed(&mut self, context: &egui::Context, percent: u16) {
        let settings = AppSettings {
            wheel_scroll_speed: percent,
            ..self.settings.clone()
        };
        if let Err(error) = settings.validate() {
            self.error = Some(format!("マウスホイール設定が不正です。詳細: {error}"));
            return;
        }

        self.settings = settings;
        self.ctrl_line_zoom_correction_active = false;
        self.apply_wheel_scroll_speed(context);
        if let Err(error) = self.settings_store.save(&self.settings) {
            self.error = Some(format!(
                "マウスホイール設定を保存できませんでした。詳細: {error}"
            ));
        }
    }

    #[cfg(windows)]
    pub(super) fn refresh_default_apps_state(&mut self) {
        self.default_apps_state = match query_default_app_state() {
            Ok(state) => state,
            Err(error) => DefaultAppState::Unavailable(error.to_string()),
        };
    }
}

impl SessionRestoreProgress {
    fn finish_one(&mut self, opened: bool) {
        self.pending = self
            .pending
            .checked_sub(1)
            .expect("a restore result must correspond to one pending tab");
        if opened {
            self.restored += 1;
        } else {
            self.skipped += 1;
        }
    }

    fn status(&self) -> String {
        if self.pending > 0 {
            let completed = self.restored + self.skipped;
            format!("Restoring session: {completed}/{} checked", self.requested)
        } else {
            format!(
                "Restored {} tabs; skipped {} unavailable files",
                self.restored, self.skipped
            )
        }
    }
}

// =================================================================
// 保存済みレイアウトから実行時のタブ構成への変換
// =================================================================
pub(super) fn restored_runtime_layout(
    saved: &SessionLayout,
    runtime_tab_ids: &[Option<TabId>],
) -> (Vec<RestoredTabEntry>, Option<TabId>) {
    let mut seen = HashSet::new();
    let saved_active_entry = saved.active_tab.and_then(|active_tab| {
        saved.entries.iter().position(|entry| match entry {
            SessionEntry::Single { tab_index } => *tab_index == active_tab,
            SessionEntry::Split { tab_indices, .. } => tab_indices.contains(&active_tab),
        })
    });
    let mut restored = Vec::new();
    let mut source_positions = Vec::new();
    for (source_position, entry) in saved.entries.iter().enumerate() {
        let restored_entry = match entry {
            SessionEntry::Single { tab_index } => runtime_tab_ids
                .get(*tab_index)
                .copied()
                .flatten()
                .filter(|tab_id| seen.insert(*tab_id))
                .map(RestoredTabEntry::Single),
            SessionEntry::Split {
                tab_indices,
                direction,
                ratio,
                focused_tab,
            } => {
                let members = tab_indices.map(|tab_index| {
                    runtime_tab_ids
                        .get(tab_index)
                        .copied()
                        .flatten()
                        .filter(|tab_id| seen.insert(*tab_id))
                });
                match members {
                    [Some(first), Some(second)] => Some(RestoredTabEntry::Split {
                        tabs: [first, second],
                        direction: match direction {
                            SessionSplitDirection::Horizontal => SplitDirection::Horizontal,
                            SessionSplitDirection::Vertical => SplitDirection::Vertical,
                        },
                        ratio: *ratio,
                        focused: if *focused_tab == tab_indices[0] {
                            SplitSide::First
                        } else {
                            SplitSide::Second
                        },
                    }),
                    [Some(tab_id), None] | [None, Some(tab_id)] => {
                        Some(RestoredTabEntry::Single(tab_id))
                    }
                    [None, None] => None,
                }
            }
        };
        if let Some(entry) = restored_entry {
            restored.push(entry);
            source_positions.push(source_position);
        }
    }

    let saved_active = saved
        .active_tab
        .and_then(|index| runtime_tab_ids.get(index).copied().flatten())
        .filter(|tab_id| seen.contains(tab_id));
    let active = saved_active.or_else(|| {
        let target_position = saved_active_entry.unwrap_or(0);
        let restored_index = source_positions
            .iter()
            .position(|position| *position >= target_position)
            .or_else(|| source_positions.len().checked_sub(1))?;
        restored_entry_focus(&restored[restored_index])
    });
    (restored, active)
}

fn restored_entry_focus(entry: &RestoredTabEntry) -> Option<TabId> {
    match entry {
        RestoredTabEntry::Single(tab_id) => Some(*tab_id),
        RestoredTabEntry::Split { tabs, focused, .. } => Some(tabs[focused.index()]),
    }
}
