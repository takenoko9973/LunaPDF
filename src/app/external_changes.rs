use super::events::document_failure_message;
use super::*;
use crate::domain::lifecycle::{
    ExternalPollAction, ExternalPollInput, external_poll_action, external_replacement_action,
    same_file_identity,
};
use crate::pdf::{read_document_version, read_optional_document_version};
use std::path::Path;

impl PrototypeApp {
    // =================================================================
    // 外部変更の検出とファイル名の追跡
    // =================================================================
    /// 短いポーリングで安定した外部版だけを採用する。通知 API の一回限りのイベントでは
    /// 0 byte・delete/recreate・atomic replace の途中状態を区別できないためである。
    pub(super) fn check_external_changes(&mut self) {
        let accepted_scan_documents = self.receive_rename_scan_results();
        if self.last_external_check.elapsed() < Duration::from_millis(300) {
            return;
        }
        self.last_external_check = Instant::now();
        for index in 0..self.documents.len() {
            let Some(info) = self.documents[index].info.as_ref() else {
                continue;
            };
            if self.documents[index].state == DocumentState::Opening {
                continue;
            }
            let path = self.tabs.tabs()[index].path().to_path_buf();
            let expected = info.version;
            let current = read_document_version(&path).ok();
            let document_id = self.documents[index].document_id;
            if accepted_scan_documents.contains(&document_id) {
                continue;
            }
            let editor_dirty = self.annotation_editor.as_ref().is_some_and(|editor| {
                editor.document_id == document_id
                    && (editor.is_dirty() || editor.mutation_in_flight)
            });
            let action = external_poll_action(ExternalPollInput {
                expected,
                current,
                previous_candidate: self.documents[index].external_candidate,
                failed_version: self.documents[index].failed_external_version,
                reload_in_flight: self.documents[index].reload_in_flight,
                suspended: self.documents[index].state == DocumentState::Suspended,
                has_unsaved_changes: self.documents[index].has_unsaved_changes(),
                editor_dirty,
                conflict_pending: self.documents[index].external_conflict.is_some(),
            });
            self.apply_external_poll_action(index, path, action);
        }
    }

    pub(super) fn receive_rename_scan_results(&mut self) -> HashSet<u64> {
        let mut accepted_documents = HashSet::new();
        while let Ok(result) = self.rename_scan_results.try_recv() {
            let Some(index) = self
                .documents
                .iter()
                .position(|document| document.document_id == result.document_id)
            else {
                continue;
            };
            let tab = &mut self.documents[index];
            tab.rename_scan_in_flight = false;
            let path_is_current = self.tabs.tabs()[index].path() == result.path;
            let version_is_current = tab
                .info
                .as_ref()
                .is_some_and(|info| info.version == result.expected);
            let observed_current = read_document_version(&result.path).ok();
            if !path_is_current
                || !version_is_current
                || observed_current != result.observed_current
            {
                continue;
            }
            accepted_documents.insert(result.document_id);
            if let Some((candidate, version)) = result.candidate {
                self.handle_rename_candidate(index, candidate, version);
                continue;
            }
            let Some(action) = self.external_replacement_action(index, result.observed_current)
            else {
                continue;
            };
            self.apply_external_poll_action(index, result.path, action);
        }
        accepted_documents
    }

    fn external_replacement_action(
        &self,
        index: usize,
        current: Option<DocumentVersion>,
    ) -> Option<ExternalPollAction> {
        let tab = &self.documents[index];
        let expected = tab.info.as_ref()?.version;
        let document_id = tab.document_id;
        let editor_dirty = self.annotation_editor.as_ref().is_some_and(|editor| {
            editor.document_id == document_id && (editor.is_dirty() || editor.mutation_in_flight)
        });
        external_replacement_action(ExternalPollInput {
            expected,
            current,
            previous_candidate: tab.external_candidate,
            failed_version: tab.failed_external_version,
            reload_in_flight: tab.reload_in_flight,
            suspended: tab.state == DocumentState::Suspended,
            has_unsaved_changes: tab.has_unsaved_changes(),
            editor_dirty,
            conflict_pending: tab.external_conflict.is_some(),
        })
    }

    pub(super) fn apply_external_poll_action(
        &mut self,
        index: usize,
        path: PathBuf,
        action: ExternalPollAction,
    ) {
        match action {
            ExternalPollAction::Synchronized => {
                self.documents[index].external_candidate = None;
                self.documents[index].resume_expected_version = None;
                self.documents[index].failed_external_version = None;
            }
            ExternalPollAction::ScanRename => {
                self.documents[index].resume_expected_version = None;
                let expected = self.documents[index]
                    .info
                    .as_ref()
                    .expect("rename scans belong to opened documents")
                    .version;
                self.start_rename_scan(index, path, expected);
            }
            ExternalPollAction::Wait(candidate) => {
                self.documents[index].external_candidate = Some(candidate);
            }
            ExternalPollAction::Conflict(candidate) => {
                self.documents[index].external_candidate = Some(candidate);
                self.documents[index].external_conflict = Some(ExternalConflict {
                    version: candidate.0,
                });
            }
            ExternalPollAction::Resume(candidate) => {
                self.documents[index].external_candidate = Some(candidate);
                // 休止中はメタデータだけでinfo.versionを更新しない。次回activate時に
                // MuPDFで完全open検証できた版だけを採用する。
                self.documents[index].resume_expected_version = Some(candidate.0);
                self.documents[index].external_resume_in_flight = true;
                if self.is_visible_index(index)
                    && self.documents[index].state == DocumentState::Suspended
                {
                    self.documents[index].resume(path, candidate.0);
                    self.status = "Reopening suspended PDF after external-change check…".to_owned();
                }
            }
            ExternalPollAction::Reload(candidate) => {
                self.documents[index].external_candidate = Some(candidate);
                self.documents[index].reload_in_flight =
                    self.documents[index].send(DocumentCommand::Reload(path));
                if self.documents[index].reload_in_flight {
                    self.status = "外部更新されたPDFを再読み込みしています…".to_owned();
                }
            }
        }
    }

    fn start_rename_scan(&mut self, index: usize, path: PathBuf, expected: DocumentVersion) {
        if self.documents[index].rename_scan_in_flight {
            return;
        }
        self.documents[index].rename_scan_in_flight = true;
        let sender = self.rename_scan_result_sender.clone();
        let document_id = self.documents[index].document_id;
        std::thread::spawn(move || {
            let candidate = find_same_folder_rename(&path, expected).and_then(|candidate| {
                let version = read_document_version(&candidate).ok()?;
                (candidate != path).then_some((candidate, version))
            });
            let observed_current = read_document_version(&path).ok();
            let _ = sender.send(RenameScanResult {
                document_id,
                path,
                expected,
                observed_current,
                candidate,
            });
        });
    }

    fn handle_rename_candidate(
        &mut self,
        index: usize,
        renamed: PathBuf,
        candidate_version: DocumentVersion,
    ) {
        if renamed == self.tabs.tabs()[index].path()
            || self.documents[index].pending_rebind_path.is_some()
        {
            return;
        }
        let collides = self
            .tabs
            .tabs()
            .iter()
            .enumerate()
            .any(|(other, tab)| other != index && tab.path() == renamed);
        if collides {
            self.documents[index].error = Some(
                "名前変更先は既存タブで開かれているため、タブを統合せず追跡を停止しました。"
                    .to_owned(),
            );
            return;
        }

        let previous = self.tabs.tabs()[index].path().to_path_buf();
        let Ok(canonical_path) = canonical_document_path(&renamed) else {
            return;
        };
        if self.tabs.replace_path(index, canonical_path).is_err() {
            return;
        }
        let expected = self.documents[index]
            .info
            .as_ref()
            .expect("rename candidates belong to opened documents")
            .version;
        self.documents[index].external_candidate =
            (candidate_version != expected).then_some((candidate_version, 1));
        if self.documents[index].state == DocumentState::Suspended {
            if let Some(info) = self.documents[index].info.as_mut() {
                info.path = self.tabs.tabs()[index].path().to_path_buf();
            }
            self.status = "休止中のPDFの名前変更を追跡しました。".to_owned();
            return;
        }
        if self.documents[index].send(DocumentCommand::RebindPath(renamed)) {
            self.documents[index].pending_rebind_path = Some(previous);
            self.status = "PDF の名前変更を追跡しています…".to_owned();
        } else {
            let _ = self.tabs.replace_path(index, previous);
        }
    }

    // =================================================================
    // 外部変更との競合からの復旧
    // =================================================================
    pub(super) fn save_conflicted_document_as(&mut self, index: usize) {
        let tab = &self.documents[index];
        if tab.is_reloading_or_saving_as() || tab.save_in_flight {
            return;
        }
        let source = self.tabs.tabs()[index].path();
        let selected = rfd::FileDialog::new()
            .add_filter("PDF", &["pdf"])
            .set_file_name(
                source
                    .file_name()
                    .unwrap_or(source.as_os_str())
                    .to_string_lossy()
                    .into_owned(),
            )
            .save_file();
        self.begin_conflicted_document_save_as(index, selected);
    }

    pub(super) fn begin_conflicted_document_save_as(
        &mut self,
        index: usize,
        selected: Option<PathBuf>,
    ) {
        let Some(path) = selected else {
            return;
        };
        let destination = match canonical_save_as_destination(&path) {
            Ok(destination) => destination,
            Err(error) => {
                self.documents[index].error = Some(error);
                return;
            }
        };
        if self.tabs.tabs().iter().any(|tab| tab.path() == destination) {
            self.documents[index].error = Some(
                "別名保存先は既に開かれているタブです。編集版と既存タブを保護するため上書きを中止しました。"
                    .to_owned(),
            );
            return;
        }
        let Some(source_version) = self.documents[index].info.as_ref().map(|info| info.version)
        else {
            return;
        };
        let expected_destination = match read_optional_document_version(&destination) {
            Ok(version) => version,
            Err(error) => {
                self.documents[index].error = Some(format!(
                    "別名保存先を確認できませんでした。保存先の権限を確認してください。詳細: {error:#}"
                ));
                return;
            }
        };
        if expected_destination.is_some_and(|version| same_file_identity(version, source_version)) {
            self.documents[index].error = Some(
                "別名保存先は元PDFと同じファイル実体です。ハードリンクを含む上書きは中止しました。"
                    .to_owned(),
            );
            return;
        }
        let request = SaveAsRequest {
            path: destination,
            expected_destination,
        };
        let document_id = self.documents[index].document_id;
        if let Some(editor) = self.annotation_editor.as_mut().filter(|editor| {
            editor.document_id == document_id && editor.custom_color_draft.is_some()
        }) {
            // 色の下書きは PDF へ送れる更新ではないため、WaitingEditorCommit に置くと
            // 「戻る」だけでは保留を解消できず、別名保存とタブ終了を永久に塞いでしまう。
            editor.notice = Some(
                "カスタム色を「適用」または「戻る」で確定してから、もう一度別名保存を選択してください。"
                    .to_owned(),
            );
            return;
        }
        if self.annotation_editor.as_ref().is_some_and(|editor| {
            editor.document_id == document_id && (editor.is_dirty() || editor.mutation_in_flight)
        }) {
            self.documents[index].save_as = SaveAsState::WaitingEditorCommit(request);
            if self
                .annotation_editor
                .as_ref()
                .is_some_and(|editor| editor.is_dirty())
            {
                self.request_annotation_update(index);
            }
            return;
        }
        if self.documents[index].send(DocumentCommand::SaveAs {
            path: request.path.clone(),
            expected_destination: request.expected_destination,
        }) {
            self.documents[index].save_as = SaveAsState::Saving(request);
            self.status = "編集版を別名保存しています…".to_owned();
        } else {
            self.documents[index].save_as = SaveAsState::Idle;
            self.error = Some(
                "PDFを別名保存できませんでした。文書処理が停止しているため、編集内容は保持されています。"
                    .to_owned(),
            );
        }
    }

    pub(super) fn request_conflicted_document_reload_confirmation(&mut self, document_id: u64) {
        if self.documents.iter().any(|document| {
            document.document_id == document_id && document.external_conflict.is_some()
        }) {
            self.discard_reload_confirmation = Some(document_id);
        }
    }

    pub(super) fn cancel_conflicted_document_reload(&mut self) {
        self.discard_reload_confirmation = None;
    }

    pub(super) fn confirm_conflicted_document_reload(&mut self) {
        let Some(document_id) = self.discard_reload_confirmation.take() else {
            return;
        };
        let Some(index) = self
            .documents
            .iter()
            .position(|document| document.document_id == document_id)
        else {
            return;
        };
        if self.documents[index].external_conflict.is_none() {
            return;
        }

        if self.documents[index].blocks_conflict_reload() {
            self.documents[index].error = Some(document_failure_message(
                "reload",
                "a save, rename, or reload is already in progress",
            ));
            return;
        }

        let Some(path) = self
            .tabs
            .tabs()
            .get(index)
            .map(|tab| tab.path().to_path_buf())
        else {
            return;
        };
        if !self.documents[index].send(DocumentCommand::Reload(path)) {
            self.documents[index].error = Some(document_failure_message(
                "reload",
                "the document worker is unavailable",
            ));
            return;
        }

        self.documents[index].reload_in_flight = true;
        self.documents[index].discard_reload_in_flight = true;
        self.status = "外部版を再読み込みしています…".to_owned();
    }

    pub(super) fn discard_reload_confirmation_dialog(&mut self, context: &egui::Context) {
        let Some(document_id) = self.discard_reload_confirmation else {
            return;
        };
        let Some(index) = self
            .documents
            .iter()
            .position(|document| document.document_id == document_id)
        else {
            self.discard_reload_confirmation = None;
            return;
        };
        let file_name = self
            .tabs
            .tabs()
            .get(index)
            .map(|tab| {
                tab.path()
                    .file_name()
                    .unwrap_or(tab.path().as_os_str())
                    .to_string_lossy()
                    .into_owned()
            })
            .unwrap_or_default();

        let modal = egui::Modal::new(Id::new(("discard-external-conflict-reload", document_id)))
            .show(context, |ui| {
                ui.heading("未保存の編集を破棄しますか");
                ui.label(format!(
                    "{file_name} の未保存の編集と注釈の下書きを破棄し、外部版を読み込みます。"
                ));
                ui.horizontal(|ui| {
                    let reload = ui.button("保存しないで更新").clicked().then_some(true);
                    let cancel = ui.button("キャンセル").clicked().then_some(false);
                    reload.or(cancel)
                })
                .inner
            });

        if let Some(confirm) = modal.inner {
            if confirm {
                self.confirm_conflicted_document_reload();
            } else {
                self.cancel_conflicted_document_reload();
            }
        } else if modal.should_close() {
            self.cancel_conflicted_document_reload();
        }
    }
}

impl DocumentTab {
    pub(super) fn is_reloading_or_saving_as(&self) -> bool {
        self.reload_in_flight || !matches!(self.save_as, SaveAsState::Idle)
    }

    fn blocks_conflict_reload(&self) -> bool {
        [
            self.is_saving(),
            self.reload_in_flight,
            self.external_resume_in_flight,
            self.rename_scan_in_flight,
            self.state == DocumentState::Suspended,
        ]
        .into_iter()
        .any(|blocked| blocked)
    }

    pub(super) fn prepare_for_external_reload(&mut self, page_count: usize) {
        self.external_candidate = None;
        self.external_conflict = None;
        self.reload_in_flight = false;
        self.discard_reload_in_flight = false;
        self.failed_external_version = None;
        self.external_resume_in_flight = false;
        self.invalidate_outline_request();
        self.clear_selection();
        let generation = self.search.reset(false);
        self.view.clamp_to_page_count(page_count);
        self.page_input = (self.view.current_page + 1).to_string();
        let _queued = self.send(DocumentCommand::SetSearchGeneration(generation));
    }

    pub(super) fn prepare_for_external_open(
        &mut self,
        revision: u64,
        page_count: usize,
    ) -> Vec<ThumbnailCacheKey> {
        self.prepare_for_external_reload(page_count);
        self.invalidate_rendering();
        self.invalidate_text_snapshots();
        self.invalidate_annotation_pages();
        self.reset_highlight_index(revision, page_count);
        self.external_resume_in_flight = false;
        self.invalidate_thumbnails()
    }
}

// =================================================================
// 名前変更候補と別名保存先
// =================================================================
/// 同一フォルダだけを走査し、元の file identity と一致する候補を名前変更として扱う。
/// 元パスへ新しい PDF が作られた場合は identity が異なるため、この経路で誤認しない。
pub(super) fn find_same_folder_rename(path: &Path, expected: DocumentVersion) -> Option<PathBuf> {
    let parent = path.parent()?;
    std::fs::read_dir(parent)
        .ok()?
        .filter_map(Result::ok)
        .find_map(|entry| {
            let candidate = entry.path();
            let version = read_document_version(&candidate).ok()?;
            same_file_identity(version, expected).then_some(candidate)
        })
}

fn canonical_save_as_destination(path: &Path) -> std::result::Result<PathBuf, String> {
    if path.exists() {
        return std::fs::canonicalize(path).map_err(|error| error.to_string());
    }
    let parent = path
        .parent()
        .ok_or_else(|| "別名保存先のフォルダを特定できません。".to_owned())?;
    let file_name = path
        .file_name()
        .ok_or_else(|| "別名保存先のファイル名を特定できません。".to_owned())?;
    Ok(std::fs::canonicalize(parent)
        .map_err(|error| error.to_string())?
        .join(file_name))
}
