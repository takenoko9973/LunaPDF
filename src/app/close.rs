use super::*;
use crate::ui::tabs::tab_reveal_after_close;
use std::path::Path;

impl PrototypeApp {
    // =================================================================
    // タブのクローズと復元
    // =================================================================
    pub(super) fn close_tab(&mut self, index: usize) {
        if let Some(document) = self.documents.get_mut(index) {
            document.view.stop_autoscroll();
        }
        if self.is_visible_index(index)
            && let Some(side) = self.side_for_index(index)
            && let Some(viewport) = self.viewports.get_mut(&side)
        {
            viewport.cancel_primary_interaction();
        }
        let Some(document) = self.documents.get(index) else {
            return;
        };
        // キューでは保存が Shutdown より前に置かれるため、Discard で正直に取り消せない。
        // 完了を待つ。
        if document.is_saving() {
            self.status = "Waiting for the current save before closing…".to_owned();
            return;
        }
        if document.is_printing() {
            self.status = "印刷処理の完了を待ってからタブを閉じます…".to_owned();
            return;
        }
        if self.focus_blocking_annotation_editor(Some(index)) {
            return;
        }
        let Some(document) = self.documents.get(index) else {
            return;
        };
        if document.has_unsaved_changes() {
            self.close_flow.close_confirmation = Some(CloseConfirmation {
                scope: CloseScope::Tab,
                path: self.tabs.tabs()[index].path().to_path_buf(),
                save_in_flight: false,
            });
            return;
        }
        self.close_tab_now(index);
    }

    pub(super) fn close_tab_by_path(&mut self, path: &Path) {
        let index = self.tabs.tabs().iter().position(|tab| tab.path() == path);
        if let Some(index) = index {
            self.close_tab_now(index);
        }
    }

    pub(super) fn request_close_all(&mut self) {
        if self.close_flow.window_close_pending || self.close_flow.close_confirmation.is_some() {
            return;
        }
        if self.focus_blocking_annotation_editor(None) {
            return;
        }
        self.close_flow.close_all_pending = true;
        self.prompt_next_close_all_document();
    }

    fn prompt_next_close_all_document(&mut self) {
        if self.close_waits_for_document_operations() {
            self.status = "保存または印刷の完了を待ってからすべて閉じます…".to_owned();
            return;
        }
        let next_path = self
            .documents
            .iter()
            .enumerate()
            .find(|(index, document)| {
                let path = self.tabs.tabs()[*index].path();
                document.has_unsaved_changes()
                    && !self.close_flow.approved_window_documents.contains(path)
            })
            .map(|(index, _)| self.tabs.tabs()[index].path().to_path_buf());

        if let Some(path) = next_path {
            self.close_flow.close_confirmation = Some(CloseConfirmation {
                scope: CloseScope::AllTabs,
                path,
                save_in_flight: false,
            });
            return;
        }

        while !self.documents.is_empty() {
            self.close_tab_now(self.documents.len() - 1);
        }
        self.close_flow.approved_window_documents.clear();
        self.close_flow.close_all_pending = false;
        self.status = "すべてのタブを閉じました".to_owned();
    }

    fn close_tab_now(&mut self, index: usize) {
        let closed_tab = self
            .tabs
            .tabs()
            .get(index)
            .zip(self.documents.get(index))
            .map(|(tab, document)| ClosedTab {
                path: tab.path().to_path_buf(),
                view: document.view.to_session(),
            });
        let Some(closed_tab) = closed_tab else {
            return;
        };
        if self.remove_tab_now(index) {
            self.closed_tabs.push(closed_tab);
            self.status = "Tab closed".to_owned();
        }
    }

    pub(super) fn remove_tab_now(&mut self, index: usize) -> bool {
        let previous_selection = self.active_index();
        let closing_side = self.side_for_index(index);
        let split_sibling_transition = self.tabs.tabs().get(index).and_then(|tab| {
            let group = self.tabs.split_for_tab(tab.id())?;
            // 第1面を閉じたときだけ、残る第2面のScrollArea IDが単独表示の
            // 第1面へ変わる。非表示セットでも次回選択に備えてアンカーを残す。
            (group.tab(SplitSide::First) == tab.id()).then_some(group.tab(SplitSide::Second))
        });
        if self.is_visible_index(index)
            && let Some(viewport) = closing_side.and_then(|side| self.viewports.get_mut(&side))
        {
            viewport.cancel_primary_interaction();
        }
        let document_id = self
            .documents
            .get(index)
            .map(|document| document.document_id);
        if self.tabs.close(index).is_none() {
            return false;
        }
        let was_restoring = self.documents[index].restoring_from_session;
        for key in self.documents[index].tile_state.cache.keys() {
            self.gpu_lru.remove(&key);
        }
        for key in self.documents[index].thumbnails.keys() {
            self.thumbnail_lru.remove(key);
        }
        self.documents.remove(index);
        self.sync_pane_viewports();
        if let Some(sibling) = split_sibling_transition
            && let Some(sibling_index) = self.tabs.tab_registry_index(sibling)
        {
            self.documents[sibling_index].prepare_for_pane_transition();
        }
        if document_id.is_some_and(|document_id| {
            self.annotation_editor
                .as_ref()
                .is_some_and(|editor| editor.document_id == document_id)
        }) {
            self.annotation_editor = None;
        }
        if document_id.is_some_and(|document_id| {
            self.annotation_picker
                .as_ref()
                .is_some_and(|picker| picker.document_id == document_id)
        }) {
            self.annotation_picker = None;
        }
        self.tab_to_reveal = tab_reveal_after_close(previous_selection, index, self.active_index());
        for visible_index in self.visible_indices() {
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
                }
            }
        }
        if let Some(active_index) = self.active_index() {
            let sequence = self.next_activity_sequence();
            self.documents[active_index].last_selected_sequence = sequence;
            let page_count = self.documents[active_index]
                .info
                .as_ref()
                .map_or(0, |info| info.page_bounds.len());
            if self.documents[active_index]
                .search
                .needs_restart(page_count)
            {
                self.begin_search(active_index);
            }
        }
        if was_restoring {
            // 開く途中の復元タブを閉じると保留結果を消費する。ワーカーもタブとともに
            // 破棄されるため、後からイベントが完了させることはない。
            self.finish_session_restore(false);
        }
        true
    }

    pub(super) fn restore_closed_tab(&mut self) {
        if !self.can_restore_closed_tab() {
            return;
        }
        let Some(closed_tab) = self.closed_tabs.pop() else {
            return;
        };
        let _ = self.open_document_with_intent(
            closed_tab.path,
            OpenIntent::Reopened {
                view: closed_tab.view,
            },
        );
    }

    pub(super) fn can_restore_closed_tab(&self) -> bool {
        !self.closed_tabs.is_empty() && !self.close_flow.is_active()
    }

    // =================================================================
    // ウィンドウのクローズとセッションの保存
    // =================================================================
    pub(super) fn has_document_modal(&self) -> bool {
        self.close_flow.close_confirmation.is_some()
            || self.discard_reload_confirmation.is_some()
            || self.close_flow.session_close_failure.is_some()
    }

    fn close_waits_for_document_operations(&self) -> bool {
        self.documents.iter().any(DocumentTab::blocks_close)
    }

    pub(super) fn resume_pending_closes(&mut self, context: &egui::Context) {
        if !self.close_flow.window_close_pending && !self.close_flow.close_all_pending {
            return;
        }
        if self.close_flow.close_confirmation.is_some()
            || self.close_flow.session_close_failure.is_some()
            || self.close_waits_for_document_operations()
        {
            return;
        }
        if self.close_flow.window_close_pending {
            self.prompt_next_window_document(context);
        } else if self.close_flow.close_all_pending {
            self.prompt_next_close_all_document();
        }
    }

    pub(super) fn handle_window_close(&mut self, context: &egui::Context, suppress_close: bool) {
        let close_requested = context.input(|input| input.viewport().close_requested());
        if close_requested {
            self.stop_visible_autoscroll();
            self.cancel_all_viewport_interactions();
        }
        if !close_requested {
            return;
        }

        // OS のクローズ要求を検知した同じフレーム中にキャンセルを送らない限り、
        // eframe はネイティブウィンドウを閉じる。
        if suppress_close {
            context.send_viewport_cmd(ViewportCommand::CancelClose);
            return;
        }
        if self.close_flow.allow_window_close {
            return;
        }
        context.send_viewport_cmd(ViewportCommand::CancelClose);
        if self.focus_blocking_annotation_editor(None) {
            self.close_flow.window_close_pending = false;
            return;
        }
        self.close_flow.window_close_pending = true;
        self.close_flow.close_all_pending = false;
        if let Some(confirmation) = &mut self.close_flow.close_confirmation
            && confirmation.scope == CloseScope::AllTabs
        {
            confirmation.scope = CloseScope::Window;
        }
        if self.close_flow.close_confirmation.is_none() {
            self.prompt_next_window_document(context);
        }
    }

    pub(super) fn prompt_next_window_document(&mut self, context: &egui::Context) {
        if self.close_flow.session_close_failure.is_some() {
            return;
        }
        if self.close_waits_for_document_operations() {
            self.status = "保存または印刷の完了を待ってから終了します…".to_owned();
            return;
        }
        if self.session_restore_progress.is_some() {
            // 復元した全オープンが成功または失敗を報告するまでセッション状態を取得しては
            // ならない。最後の保留結果を消費したとき receive_document_events がクローズ処理を再試行する。
            self.status = "Waiting for session restore before closing…".to_owned();
            return;
        }

        let next_path = self
            .documents
            .iter()
            .enumerate()
            .find(|(index, document)| {
                let path = self.tabs.tabs()[*index].path();
                document.has_unsaved_changes()
                    && !self.close_flow.approved_window_documents.contains(path)
            })
            .map(|(index, _)| self.tabs.tabs()[index].path().to_path_buf());

        if let Some(path) = next_path {
            self.close_flow.close_confirmation = Some(CloseConfirmation {
                scope: CloseScope::Window,
                path,
                save_in_flight: false,
            });
            return;
        }

        self.finalize_session_and_close(context);
    }

    pub(super) fn finalize_session_and_close(&mut self, context: &egui::Context) {
        let mut save_failures = Vec::new();
        if let Err(error) = self.settings_store.save(&self.settings) {
            save_failures.push(format!(
                "設定を保存できませんでした。保存先の書き込み権限を確認してください。詳細: {error}"
            ));
        }

        let session = self.current_session();
        if let Err(error) = self.session_store.save(&session) {
            save_failures.push(format!(
                "セッションを保存できませんでした。保存先の書き込み権限を確認してください。詳細: {error}"
            ));
        }
        if !save_failures.is_empty() {
            self.close_flow.session_close_failure = Some(save_failures.join("\n"));
            self.status = "終了時の保存に失敗しました。終了方法を選択してください".to_owned();
            return;
        }

        self.close_flow.allow_window_close = true;
        self.close_flow.window_close_pending = false;
        self.close_flow.close_confirmation = None;
        context.send_viewport_cmd(ViewportCommand::Close);
    }

    pub(super) fn session_close_failure_dialog(&mut self, context: &egui::Context) {
        let Some(message) = self.close_flow.session_close_failure.clone() else {
            return;
        };
        let modal = egui::Modal::new(Id::new("session-save-close-failure")).show(context, |ui| {
            ui.heading("終了時の保存に失敗しました");
            ui.label(&message);
            ui.label("このエラーによってPDF文書は変更されていません。");
            ui.horizontal(|ui| {
                let retry = ui
                    .button("再試行")
                    .clicked()
                    .then_some(SessionCloseDecision::Retry);
                let exit = ui
                    .button("保存せず終了")
                    .clicked()
                    .then_some(SessionCloseDecision::ExitWithoutSession);
                let cancel = ui
                    .button("キャンセル")
                    .clicked()
                    .then_some(SessionCloseDecision::Cancel);
                retry.or(exit).or(cancel)
            })
            .inner
        });

        let decision = modal
            .inner
            .or_else(|| modal.should_close().then_some(SessionCloseDecision::Cancel));
        if let Some(decision) = decision {
            self.apply_session_close_decision(decision, message, context);
        }
    }

    pub(super) fn apply_session_close_decision(
        &mut self,
        decision: SessionCloseDecision,
        message: String,
        context: &egui::Context,
    ) {
        self.close_flow.session_close_failure = None;
        match decision {
            SessionCloseDecision::Retry => self.prompt_next_window_document(context),
            SessionCloseDecision::ExitWithoutSession => {
                // この明示的な選択だけが、通常のクローズで必要なアトミックな保存なしに終了
                // できる経路である。
                self.close_flow.allow_window_close = true;
                self.close_flow.window_close_pending = false;
                self.close_flow.close_confirmation = None;
                context.send_viewport_cmd(ViewportCommand::Close);
            }
            SessionCloseDecision::Cancel => {
                self.close_flow.approved_window_documents.clear();
                self.close_flow.allow_window_close = false;
                self.close_flow.window_close_pending = false;
                self.error = Some(message);
                self.status = "Close canceled".to_owned();
            }
        }
    }

    // =================================================================
    // 変更のある文書を閉じる際の確認
    // =================================================================
    fn focus_blocking_annotation_editor(&mut self, only_index: Option<usize>) -> bool {
        let Some(editor) = self
            .annotation_editor
            .as_ref()
            .filter(|editor| editor.is_dirty() || editor.mutation_in_flight)
        else {
            return false;
        };
        let Some(index) = self
            .documents
            .iter()
            .position(|document| document.document_id == editor.document_id)
        else {
            return false;
        };
        if only_index.is_some_and(|only_index| only_index != index) {
            return false;
        }
        self.select_tab(index);
        let editor = self
            .annotation_editor
            .as_mut()
            .expect("the blocking editor was found above");
        editor.notice = Some(if editor.mutation_in_flight {
            "注釈処理の完了後にタブを閉じてください。".to_owned()
        } else {
            "タブを閉じる前に、注釈の変更を保存または破棄してください。".to_owned()
        });
        self.status = "注釈編集オーバーレイで変更を確定してください".to_owned();
        true
    }

    pub(super) fn close_confirmation_dialog(&mut self, context: &egui::Context) {
        let Some(confirmation) = &self.close_flow.close_confirmation else {
            return;
        };
        let file_name = confirmation
            .path
            .file_name()
            .unwrap_or(confirmation.path.as_os_str())
            .to_string_lossy()
            .into_owned();
        let save_in_flight = confirmation.save_in_flight;

        let modal = egui::Modal::new(Id::new("unsaved-document-close")).show(context, |ui| {
            ui.heading("未保存のPDF編集があります");
            ui.label(format!("{file_name} の変更を保存しますか？"));
            ui.horizontal(|ui| {
                let save = ui
                    .add_enabled(!save_in_flight, egui::Button::new("保存"))
                    .clicked()
                    .then_some(CloseDecision::Save);
                let discard = ui
                    .add_enabled(!save_in_flight, egui::Button::new("破棄"))
                    .clicked()
                    .then_some(CloseDecision::Discard);
                let cancel = ui
                    .button(if save_in_flight {
                        "開いたままにする"
                    } else {
                        "キャンセル"
                    })
                    .clicked()
                    .then_some(CloseDecision::Cancel);
                save.or(discard).or(cancel)
            })
            .inner
        });

        if let Some(decision) = modal.inner {
            self.apply_close_decision(decision, context);
        } else if modal.should_close() && !save_in_flight {
            self.apply_close_decision(CloseDecision::Cancel, context);
        }
    }

    fn apply_close_decision(&mut self, decision: CloseDecision, context: &egui::Context) {
        let Some(confirmation) = &self.close_flow.close_confirmation else {
            return;
        };
        let scope = confirmation.scope;
        let path = confirmation.path.clone();

        match decision {
            CloseDecision::Save => {
                let Some(index) = self
                    .tabs
                    .tabs()
                    .iter()
                    .position(|tab| tab.path() == path.as_path())
                else {
                    self.close_flow.close_confirmation = None;
                    return;
                };
                if self.documents[index].is_saving() {
                    self.status = "Waiting for the current save before closing…".to_owned();
                    return;
                }
                if self.documents[index].reload_in_flight {
                    self.status = "外部PDFの再読み込みが完了するまで保存できません".to_owned();
                    return;
                }
                let queued = self.documents[index].send(DocumentCommand::Save);
                if queued {
                    self.documents[index].save_in_flight = true;
                    self.documents[index].state = DocumentState::Saving;
                    if let Some(confirmation) = &mut self.close_flow.close_confirmation {
                        confirmation.save_in_flight = true;
                    }
                    self.status = "Saving PDF before close…".to_owned();
                } else {
                    self.error = Some(
                        "PDFを保存できませんでした。文書処理が停止しているため、タブを開き直してください。"
                            .to_owned(),
                    );
                }
            }
            CloseDecision::Discard => {
                self.close_flow.close_confirmation = None;
                match scope {
                    CloseScope::Tab => self.close_tab_by_path(&path),
                    CloseScope::AllTabs => {
                        self.close_flow.approved_window_documents.insert(path);
                        self.prompt_next_close_all_document();
                    }
                    CloseScope::Window => {
                        self.close_flow.approved_window_documents.insert(path);
                        self.prompt_next_window_document(context);
                    }
                }
            }
            CloseDecision::Cancel => {
                self.close_flow.close_confirmation = None;
                self.close_flow.approved_window_documents.clear();
                self.close_flow.allow_window_close = false;
                self.close_flow.window_close_pending = false;
                self.close_flow.close_all_pending = false;
                self.status = "閉じる操作をキャンセルしました".to_owned();
            }
        }
    }

    pub(super) fn finish_save_for_close(&mut self, path: &Path, context: &egui::Context) {
        let Some(confirmation) = &self.close_flow.close_confirmation else {
            return;
        };
        let save_matches = confirmation.save_in_flight && confirmation.path == path;
        if !save_matches {
            return;
        }

        let scope = confirmation.scope;
        self.close_flow.close_confirmation = None;
        match scope {
            CloseScope::Tab => self.close_flow.saved_tab_to_close = Some(path.to_path_buf()),
            CloseScope::AllTabs => {
                self.close_flow
                    .approved_window_documents
                    .insert(path.to_path_buf());
                self.prompt_next_close_all_document();
            }
            CloseScope::Window => {
                self.close_flow
                    .approved_window_documents
                    .insert(path.to_path_buf());
                self.prompt_next_window_document(context);
            }
        }
    }
}

impl CloseFlowState {
    pub(super) fn is_active(&self) -> bool {
        self.window_close_pending || self.close_all_pending || self.close_confirmation.is_some()
    }

    pub(super) fn cancel_bulk_for_external_open(&mut self) {
        let bulk_confirmation = self
            .close_confirmation
            .as_ref()
            .is_some_and(|confirmation| confirmation.scope != CloseScope::Tab);
        let bulk_close_in_progress = [
            self.window_close_pending,
            self.close_all_pending,
            bulk_confirmation,
            self.allow_window_close,
            self.session_close_failure.is_some(),
        ]
        .into_iter()
        .any(|active| active);
        if !bulk_close_in_progress {
            return;
        }

        // 追加の起動要求は「アプリを使い続ける」意図である。保存中の処理自体は
        // 完了させるが、その結果から終了シーケンスを再開させない。
        if bulk_confirmation {
            self.close_confirmation = None;
        }
        self.approved_window_documents.clear();
        self.allow_window_close = false;
        self.window_close_pending = false;
        self.close_all_pending = false;
        self.session_close_failure = None;
    }
}
