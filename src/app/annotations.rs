use super::*;
use crate::domain::annotation::{AnnotationDeleteRequest, AnnotationId, AnnotationSummary};
use crate::domain::document::HighlightRequest;
use crate::ui::annotation_editor::{
    AnnotationEditorAction, AnnotationUiAction, show_annotation_candidate_button,
    show_annotation_editor,
};
use crate::ui::sidebar::HighlightSidebarAction;

impl PrototypeApp {
    // =================================================================
    // テキストのコピーとハイライトの作成
    // =================================================================
    pub(super) fn can_copy_selection(&self) -> bool {
        self.active_index()
            .and_then(|index| self.documents[index].selection.as_ref())
            .is_some()
    }

    pub(super) fn copy_selection(&mut self, context: &egui::Context) {
        let Some(selection) = self.active_tab_mut().and_then(|tab| tab.selection.as_ref()) else {
            return;
        };
        context.copy_text(selection.text.clone());
        self.status = "Selected text copied".to_owned();
    }

    pub(super) fn can_create_highlight(&self) -> bool {
        self.active_index()
            .is_some_and(|index| self.documents[index].can_create_highlight())
    }

    pub(super) fn create_highlight(&mut self) {
        if self.close_flow.is_active() {
            return;
        }
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        if tab.is_reloading_or_saving_as() {
            self.status = "外部PDFの再読み込みが完了するまで注釈を作成できません".to_owned();
            return;
        }
        if tab.is_printing() {
            return;
        }
        let highlight_capability = tab.info.as_ref().map(|info| info.highlight_capability);
        let Some(highlight_capability) = highlight_capability else {
            return;
        };
        if let Some(restriction) = highlight_capability.restriction() {
            // アダプターが具体的な制限を報告するため、UI が保存不能な `dirty` タブを残す
            // 独自の保存代替経路を作らない。
            self.error = Some(format!(
                "Highlightを作成できません。PDFの編集制限を確認してください。詳細: {restriction}"
            ));
            return;
        }
        let Some(selection) = &tab.selection else {
            self.error =
                Some("Highlightを作成できません。先に本文テキストを選択してください。".to_owned());
            return;
        };
        if selection.quads.is_empty() {
            self.error =
                Some("Highlightを作成できません。テキストを選択し直してください。".to_owned());
            return;
        }

        let request = HighlightRequest {
            page_index: selection.page_index,
            quads: selection.quads.clone(),
        };
        if tab.send(DocumentCommand::CreateHighlight(request)) {
            // このローカル保留数で、MuPDF が文書ワーカーから `dirty` フラグを返す前の
            // 競合を塞ぐ。
            tab.pending_edits += 1;
            tab.state = DocumentState::ReadyDirty;
            self.status = "Creating PDF Highlight annotation…".to_owned();
        } else {
            self.error = Some(
                "Highlightを作成できません。文書処理が停止しているため、タブを開き直してください。"
                    .to_owned(),
            );
        }
    }

    // =================================================================
    // 注釈エディター・候補選択・サイドバー操作
    // =================================================================
    pub(super) fn handle_annotation_ui_action(
        &mut self,
        index: usize,
        revision: u64,
        action: AnnotationUiAction,
        context: &egui::Context,
    ) {
        if self.active_index() != Some(index)
            || self.documents[index]
                .info
                .as_ref()
                .is_none_or(|info| info.revision != revision)
        {
            return;
        }
        match action {
            AnnotationUiAction::CopySelection => self.copy_selection(context),
            AnnotationUiAction::CreateHighlight => self.create_highlight(),
            AnnotationUiAction::EditAnnotation(annotation_id) => {
                self.open_annotation_editor(index, revision, annotation_id);
            }
            AnnotationUiAction::DeleteAnnotation(annotation_id) => {
                self.request_annotation_delete(index, revision, annotation_id);
            }
            AnnotationUiAction::ChooseAnnotation(candidates) => {
                self.annotation_picker = Some(AnnotationPickerState {
                    document_id: self.documents[index].document_id,
                    revision,
                    candidates,
                });
            }
        }
    }

    fn open_annotation_editor(&mut self, index: usize, revision: u64, annotation_id: AnnotationId) {
        let request = AnnotationPageRequest {
            page_index: annotation_id.page_index,
            expected_revision: revision,
        };
        let annotation = self.documents[index]
            .annotation_pages
            .get(&request)
            .and_then(|page| {
                page.annotations
                    .iter()
                    .find(|annotation| annotation.id == annotation_id)
            })
            .cloned();
        let Some(annotation) = annotation else {
            self.error = Some(
                "注釈を開けませんでした。ページを再表示してから選択し直してください。".to_owned(),
            );
            return;
        };
        self.open_annotation_editor_from_summary(index, revision, &annotation.summary());
    }

    fn open_annotation_editor_from_summary(
        &mut self,
        index: usize,
        revision: u64,
        annotation: &AnnotationSummary,
    ) {
        let document_id = self.documents[index].document_id;
        if let Some(editor) = &mut self.annotation_editor {
            let same_target = editor.document_id == document_id
                && editor.revision == revision
                && editor.annotation_id == annotation.id;
            if same_target {
                editor.notice = None;
                return;
            }
            if editor.is_dirty() || editor.mutation_in_flight {
                // 対象を切り替えるとき、長いコメントを黙って破棄したり別の注釈へ暗黙に
                // 保存したりしてはならない。
                editor.notice =
                    Some("別の注釈を開く前に、現在の変更を保存または破棄してください。".to_owned());
                return;
            }
        }

        self.annotation_editor = Some(AnnotationEditorState::from_summary(
            document_id,
            revision,
            annotation,
        ));
        self.annotation_picker = None;
    }

    pub(super) fn handle_highlight_sidebar_action(
        &mut self,
        index: usize,
        revision: u64,
        action: HighlightSidebarAction,
    ) {
        match action {
            HighlightSidebarAction::Jump(page_index) => {
                self.documents[index].jump_to_page(page_index);
            }
            HighlightSidebarAction::Edit(annotation) => {
                self.documents[index].jump_to_page(annotation.id.page_index);
                self.open_annotation_editor_from_summary(index, revision, &annotation);
            }
            HighlightSidebarAction::Delete(annotation) => {
                self.request_annotation_delete_known(
                    index,
                    revision,
                    annotation.id,
                    annotation.can_delete,
                );
            }
        }
    }

    pub(super) fn annotation_candidate_picker(&mut self, context: &egui::Context) {
        let Some(index) = self.active_index() else {
            return;
        };
        let document_id = self.documents[index].document_id;
        let revision = self.documents[index]
            .info
            .as_ref()
            .map(|info| info.revision);
        let Some(picker) = self.annotation_picker.as_ref().filter(|picker| {
            picker.document_id == document_id && revision == Some(picker.revision)
        }) else {
            return;
        };
        let picker_revision = picker.revision;
        let candidates = picker.candidates.clone();
        let mut open = true;
        let mut selected = None;
        egui::Window::new("注釈を選択")
            .id(Id::new(("annotation-picker", document_id)))
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .show(context, |ui| {
                ui.label("同じ位置に複数の注釈があります。");
                for candidate in &candidates {
                    if show_annotation_candidate_button(ui, candidate, candidate.can_edit).clicked()
                    {
                        selected = Some(candidate.id);
                    }
                }
            });
        if let Some(annotation_id) = selected {
            self.annotation_picker = None;
            self.open_annotation_editor(index, picker_revision, annotation_id);
        } else if !open {
            self.annotation_picker = None;
        }
    }

    pub(super) fn annotation_editor_overlay(&mut self, context: &egui::Context, bounds: Rect) {
        let Some(index) = self.active_index() else {
            return;
        };
        let document_id = self.documents[index].document_id;
        let revision = self.documents[index]
            .info
            .as_ref()
            .map(|info| info.revision);
        let Some(editor) = self
            .annotation_editor
            .as_mut()
            .filter(|editor| editor.document_id == document_id)
        else {
            return;
        };
        editor.stale = revision != Some(editor.revision);
        if editor.stale {
            // revision に束縛された xref は、別の編集や保存/再オープン後に更新してはならない。
            // 表示中のバッファは明示的に破棄できる。
            editor.notice = Some(
                "PDFが変更されたため、この編集内容は保存できません。変更を破棄してください。"
                    .to_owned(),
            );
        }
        let editing_enabled = !self.documents[index].reload_in_flight;
        let action = show_annotation_editor(
            context,
            bounds,
            editor,
            &mut self.recent_annotation_colors,
            editing_enabled,
        );
        match action {
            Some(AnnotationEditorAction::Close | AnnotationEditorAction::Discard) => {
                self.annotation_editor = None;
            }
            Some(AnnotationEditorAction::Save) => {
                self.request_annotation_update(index);
            }
            Some(AnnotationEditorAction::Delete) => {
                let editor = self
                    .annotation_editor
                    .as_ref()
                    .expect("delete action requires an open editor");
                self.request_annotation_delete(index, editor.revision, editor.annotation_id);
            }
            None => {}
        }
    }

    pub(super) fn request_annotation_update(&mut self, index: usize) {
        if self.documents[index].blocks_annotation_update() {
            if let Some(editor) = self
                .annotation_editor
                .as_mut()
                .filter(|editor| editor.document_id == self.documents[index].document_id)
            {
                editor.notice =
                    Some("外部PDFの再読み込みが完了するまで変更できません。".to_owned());
            }
            return;
        }
        let document_id = self.documents[index].document_id;
        let Some(editor) = self
            .annotation_editor
            .as_ref()
            .filter(|editor| editor.document_id == document_id && editor.can_save())
        else {
            return;
        };
        let request = editor
            .update_request()
            .expect("the filtered editor has a valid update request");
        if self.documents[index].send(DocumentCommand::UpdateAnnotation(request)) {
            let tab = &mut self.documents[index];
            tab.pending_edits += 1;
            tab.state = DocumentState::ReadyDirty;
            let editor = self
                .annotation_editor
                .as_mut()
                .expect("the update request was built from this editor");
            editor.mutation_in_flight = true;
            editor.notice = Some("注釈の変更を反映しています…".to_owned());
            self.status = "注釈の変更を反映しています…".to_owned();
        } else {
            if matches!(
                self.documents[index].save_as,
                SaveAsState::WaitingEditorCommit(_)
            ) {
                self.documents[index].save_as = SaveAsState::Idle;
            }
            self.error = Some(
                "注釈を更新できません。文書処理が停止しているため、タブを開き直してください。"
                    .to_owned(),
            );
        }
    }

    fn request_annotation_delete(
        &mut self,
        index: usize,
        revision: u64,
        annotation_id: AnnotationId,
    ) {
        let request_key = AnnotationPageRequest {
            page_index: annotation_id.page_index,
            expected_revision: revision,
        };
        let can_delete = self.documents[index]
            .annotation_pages
            .get(&request_key)
            .and_then(|page| {
                page.annotations
                    .iter()
                    .find(|annotation| annotation.id == annotation_id)
            })
            .is_some_and(|annotation| annotation.can_delete);
        self.request_annotation_delete_known(index, revision, annotation_id, can_delete);
    }

    fn request_annotation_delete_known(
        &mut self,
        index: usize,
        revision: u64,
        annotation_id: AnnotationId,
        can_delete: bool,
    ) {
        let document_id = self.documents[index].document_id;
        if self.documents[index].is_reloading_or_saving_as() {
            self.error = Some("外部PDFの再読み込みが完了するまで注釈を変更できません。".to_owned());
            return;
        }
        if let Some(editor) = &mut self.annotation_editor {
            let same_target = editor.document_id == document_id
                && editor.revision == revision
                && editor.annotation_id == annotation_id;
            if !same_target && (editor.is_dirty() || editor.mutation_in_flight) {
                // 別の注釈をコンテキストメニューから削除しても、無関係な編集バッファを
                // 消したり新しい対象へ付け替えたりしてはならない。
                editor.notice = Some(
                    "別の注釈を削除する前に、現在の変更を保存または破棄してください。".to_owned(),
                );
                return;
            }
        }
        if !can_delete {
            self.error = Some(
                "注釈を削除できません。PDFの編集制限または注釈ロックを確認してください。"
                    .to_owned(),
            );
            return;
        }
        let request = AnnotationDeleteRequest {
            id: annotation_id,
            expected_revision: revision,
        };
        if self.documents[index].send(DocumentCommand::DeleteAnnotation(request)) {
            let tab = &mut self.documents[index];
            tab.pending_edits += 1;
            tab.state = DocumentState::ReadyDirty;
            if let Some(editor) = self.annotation_editor.as_mut().filter(|editor| {
                editor.document_id == document_id && editor.annotation_id == annotation_id
            }) {
                editor.mutation_in_flight = true;
                editor.notice = Some("注釈を削除しています…".to_owned());
            }
            self.status = "注釈を削除しています…".to_owned();
        } else {
            self.error = Some(
                "注釈を削除できません。文書処理が停止しているため、タブを開き直してください。"
                    .to_owned(),
            );
        }
    }

    // =================================================================
    // 編集の取り消し
    // =================================================================
    pub(super) fn can_undo(&self) -> bool {
        if self.close_flow.is_active() {
            return false;
        }
        let Some(index) = self.active_index() else {
            return false;
        };
        let tab = &self.documents[index];
        let editor_blocks_undo = self.annotation_editor.as_ref().is_some_and(|editor| {
            editor.document_id == tab.document_id
                && (editor.is_dirty() || editor.mutation_in_flight)
        });
        !editor_blocks_undo && tab.can_undo()
    }

    pub(super) fn undo(&mut self) {
        if !self.can_undo() {
            return;
        }
        let tab = self
            .active_tab_mut()
            .expect("can_undo requires an active tab");
        let action = tab
            .edit_history
            .last()
            .expect("can_undo requires a history entry")
            .clone();
        if tab.send(DocumentCommand::Undo(action)) {
            // バックエンドが正確な安定 ID の削除を確認するまで履歴の操作を保持し、
            // 失敗時に再試行できるようにする。
            tab.undo_in_flight = true;
            self.status = "編集を元に戻しています…".to_owned();
        } else {
            self.error = Some(
                "編集を元に戻せません。文書処理が停止しているため、タブを開き直してください。"
                    .to_owned(),
            );
        }
    }
}
