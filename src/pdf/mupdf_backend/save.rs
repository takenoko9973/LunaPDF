use std::fs;
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt as _;
use std::path::Path;

use anyhow::{Context, Result, anyhow, ensure};
use mupdf::pdf::{Encryption, PdfDocument, PdfWriteOptions};
use tempfile::{Builder as TempFileBuilder, TempPath};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;

use crate::domain::document::{DocumentVersion, PageRect};
use crate::domain::lifecycle::same_file_identity;

use super::annotations::{
    PendingEdit, determine_highlight_capability, highlight_count, verify_pending_annotations,
};
use super::file_version::{
    ensure_current_version, ensure_destination_version, read_document_version,
    read_optional_document_version,
};
use super::{MuPdfBackend, load_page_bounds};

impl MuPdfBackend {
    // =================================================================
    // 文書の保存と名前を付けて保存
    // =================================================================
    /// メモリ上の PDF を保存し、まず MuPDF の安全な増分経路を選択する。
    ///
    /// 全書き換えが必要なドキュメントは同じディレクトリの一時 PDF に書き込み、そこで検証する。
    /// 元のバージョンを再確認した後にだけアトミック置換することで、書き込み失敗時にユーザーの
    /// 唯一のコピーを切り詰めないようにする。
    pub(in crate::pdf) fn save(&mut self) -> Result<usize> {
        ensure_current_version(&self.path, self.version)?;
        if self.should_save_incrementally() {
            self.save_incrementally_verified()
        } else {
            self.save_full_rewrite()
        }
    }

    /// Save As は現在の関連付け先を変更せず、編集中の版だけを新規ファイルへ書き出す。
    pub(in crate::pdf) fn save_as(
        &self,
        path: &Path,
        expected_destination: Option<DocumentVersion>,
    ) -> Result<()> {
        ensure!(
            path != self.path,
            "Save As destination must differ from the source PDF"
        );
        let source_version = read_document_version(&self.path)?;
        let destination_version = read_optional_document_version(path)?;
        ensure!(
            !destination_version.is_some_and(|version| same_file_identity(version, source_version)),
            "Save As destination identifies the source PDF"
        );
        ensure!(
            destination_version == expected_destination,
            "Save As destination changed before writing"
        );
        let parent = path
            .parent()
            .context("Save As destination has no parent directory")?;
        let named_temp = TempFileBuilder::new()
            .prefix(".lunapdf-save-as-")
            .suffix(".pdf")
            .tempfile_in(parent)
            .with_context(|| {
                format!(
                    "failed to create temporary Save As PDF in {}",
                    parent.display()
                )
            })?;
        let temp_path = named_temp.into_temp_path();
        let name = temp_path
            .to_str()
            .context("MuPDF cannot save a path that is not valid Unicode")?;
        let mut options = PdfWriteOptions::default();
        options
            .set_incremental(false)
            .set_encryption(Encryption::Keep);
        if let Err(error) = self
            .document
            .save_with_options(name, options)
            .with_context(|| format!("failed to save PDF copy: {}", path.display()))
        {
            return Err(cleanup_temp_after_error(temp_path, error));
        }
        if let Err(error) = sync_file(&temp_path) {
            return Err(cleanup_temp_after_error(temp_path, error));
        }
        let saved = match PdfDocument::open(name).context("saved PDF copy could not be reopened") {
            Ok(saved) => saved,
            Err(error) => return Err(cleanup_temp_after_error(temp_path, error)),
        };
        if let Err(error) = verify_saved_document(
            &saved,
            self.page_bounds.len(),
            highlight_count(&self.document)?,
            &self.pending_edits,
        ) {
            return Err(cleanup_temp_after_error(temp_path, error));
        }
        drop(saved);

        // パスを再確認してからinstallする。取得時に存在しなかった保存先を第三者が
        // 作成した場合も、既存ファイルの上書きと同じく拒否する。
        if let Err(error) = ensure_destination_version(path, expected_destination) {
            return Err(cleanup_temp_after_error(temp_path, error));
        }
        install_save_as_temp(temp_path, path, expected_destination.is_some())
    }

    // =================================================================
    // 増分保存と全面書き換え
    // =================================================================
    pub(super) fn should_save_incrementally(&self) -> bool {
        !self.incremental_association_lost && self.document.can_be_saved_incrementally()
    }

    fn save_incrementally_verified(&mut self) -> Result<usize> {
        let file_name = self
            .path
            .to_str()
            .context("MuPDF cannot save a path that is not valid Unicode")?;
        let expected_highlights = highlight_count(&self.document)?;
        let expected_page_count = self.page_bounds.len();
        let mut options = PdfWriteOptions::default();
        options
            .set_incremental(true)
            // ライターのデフォルトで保護されたドキュメントが黙って変更されないよう、
            // 元の暗号化設定を保持する。
            .set_encryption(Encryption::Keep);
        self.document
            .save_with_options(file_name, options)
            .with_context(|| format!("failed to save PDF: {}", self.path.display()))?;

        let reopened = PdfDocument::open(file_name)
            .context("saved PDF could not be reopened for verification")?;
        let (verified_highlights, page_bounds) = verify_saved_document(
            &reopened,
            expected_page_count,
            expected_highlights,
            &self.pending_edits,
        )?;
        self.update_after_save(reopened, page_bounds)?;
        Ok(verified_highlights)
    }

    fn save_full_rewrite(&mut self) -> Result<usize> {
        let parent = self
            .path
            .parent()
            .context("PDF path has no parent directory for atomic replacement")?;
        let expected_highlights = highlight_count(&self.document)?;
        let expected_page_count = self.page_bounds.len();
        let named_temp = TempFileBuilder::new()
            .prefix(".lunapdf-")
            .suffix(".pdf")
            .tempfile_in(parent)
            .with_context(|| format!("failed to create temporary PDF in {}", parent.display()))?;
        let temp_path = named_temp.into_temp_path();

        if let Err(error) = preserve_temp_permissions(&self.path, &temp_path) {
            return Err(cleanup_temp_after_error(temp_path, error));
        }
        let temp_name = match temp_path.to_str() {
            Some(name) => name.to_owned(),
            None => {
                return Err(cleanup_temp_after_error(
                    temp_path,
                    anyhow!("MuPDF cannot save a temporary path that is not valid Unicode"),
                ));
            }
        };
        let mut options = PdfWriteOptions::default();
        options
            .set_incremental(false)
            // 一時パスには既に元ファイルの権限が設定されている。ライターのデフォルトでは
            // PDF の暗号化が除去されるため、これも保持する。
            .set_encryption(Encryption::Keep);

        if let Err(error) = self
            .document
            .save_with_options(&temp_name, options)
            .with_context(|| format!("failed to write temporary PDF: {temp_name}"))
        {
            return Err(cleanup_temp_after_error(temp_path, error));
        }
        if let Err(error) = sync_file(&temp_path) {
            return Err(cleanup_temp_after_error(temp_path, error));
        }

        let temporary_document = match PdfDocument::open(&temp_name)
            .context("temporary PDF could not be reopened for verification")
        {
            Ok(document) => document,
            Err(error) => return Err(cleanup_temp_after_error(temp_path, error)),
        };
        if let Err(error) = verify_saved_document(
            &temporary_document,
            expected_page_count,
            expected_highlights,
            &self.pending_edits,
        ) {
            return Err(cleanup_temp_after_error(temp_path, error));
        }
        drop(temporary_document);

        // MuPDF のパス基盤ドキュメントは通常の FILE* ハンドルを保持することがある。
        // Windows では Rust がラッパーを破棄した後もそのハンドルが置換を拒否する可能性があるため、
        // 元のハンドルを解放する前に検証済みバイト列からハンドルを持たない復旧用ドキュメントを
        // 作成する。この一時的な全ファイルコピーはまれな経路に限定され、アトミック置換自体が
        // 失敗した場合もユーザーのメモリ上の編集を保持する。
        let temporary_bytes = match fs::read(&temp_path)
            .with_context(|| format!("failed to read verified temporary PDF: {temp_name}"))
        {
            Ok(bytes) => bytes,
            Err(error) => return Err(cleanup_temp_after_error(temp_path, error)),
        };
        let recovery_document = match PdfDocument::from_bytes(&temporary_bytes)
            .context("verified temporary PDF could not be opened from memory")
        {
            Ok(document) => document,
            Err(error) => return Err(cleanup_temp_after_error(temp_path, error)),
        };
        if let Err(error) = verify_saved_document(
            &recovery_document,
            expected_page_count,
            expected_highlights,
            &self.pending_edits,
        ) {
            return Err(cleanup_temp_after_error(temp_path, error));
        }

        let destination = self.path.clone();
        let expected_version = self.version;
        let mut recovery_document = Some(recovery_document);
        persist_temp_if_current(temp_path, &destination, expected_version, || {
            let replacement = recovery_document
                .take()
                .expect("recovery document callback executes at most once");
            let previous = std::mem::replace(&mut self.document, replacement);
            drop(previous);
            self.display_list = None;
            self.incremental_association_lost = true;
        })?;

        // 保存完了後も通常表示へパス基盤の MuPDF 文書を戻さない。ここで reopen すると
        // 次の Explorer rename が再び拒否されるため、検証済みの出力をメモリから開き直す。
        let saved_bytes = fs::read(&self.path).map_err(|error| {
            anyhow!(
                "replacement completed but saved PDF could not be read for verification: {error}"
            )
        })?;
        let reopened = PdfDocument::from_bytes(&saved_bytes).map_err(|error| {
            anyhow!(
                "replacement completed but verification failed: saved PDF could not be reopened: {error}"
            )
        })?;
        let (verified_highlights, page_bounds) = verify_saved_document(
            &reopened,
            expected_page_count,
            expected_highlights,
            &self.pending_edits,
        )
        .map_err(|error| anyhow!("replacement completed but verification failed: {error:#}"))?;
        self.update_after_save(reopened, page_bounds)
            .map_err(|error| anyhow!("replacement completed but verification failed: {error:#}"))?;
        Ok(verified_highlights)
    }

    // =================================================================
    // 保存後の文書状態の更新
    // =================================================================
    fn update_after_save(
        &mut self,
        reopened: PdfDocument,
        page_bounds: Vec<PageRect>,
    ) -> Result<()> {
        let highlight_capability = determine_highlight_capability(&reopened, &self.path)?;
        let version = read_document_version(&self.path)?;
        self.document = reopened;
        self.page_bounds = page_bounds;
        self.highlight_capability = highlight_capability;
        self.version = version;
        self.pending_edits.clear();
        self.display_list = None;
        self.incremental_association_lost = false;
        self.revision += 1;
        Ok(())
    }
}

// =================================================================
// 一時ファイルの置換
// =================================================================
/// このワーカーが開いたバージョンと元ファイルが一致している間だけ置換する。
///
/// 比較によって `rename` をファイルシステムの比較交換にはできないが、`persist` の
/// 直前に置くことで避けられない競合を最小化し、置換前の全ての失敗でクリーンアップを一元化する。
fn persist_temp_if_current(
    temp_path: TempPath,
    destination: &Path,
    expected_version: DocumentVersion,
    release_original_handle: impl FnOnce(),
) -> Result<()> {
    if let Err(error) = ensure_current_version(destination, expected_version) {
        return Err(cleanup_temp_after_error(temp_path, error));
    }
    release_original_handle();
    replace_temp_file(temp_path, destination)
}

#[cfg(not(windows))]
fn preserve_temp_permissions(source: &Path, temp_path: &Path) -> Result<()> {
    let permissions = fs::metadata(source)
        .with_context(|| format!("failed to read PDF permissions: {}", source.display()))?
        .permissions();
    fs::set_permissions(temp_path, permissions)
        .with_context(|| format!("failed to preserve permissions on {}", temp_path.display()))?;
    Ok(())
}

#[cfg(windows)]
fn preserve_temp_permissions(_source: &Path, _temp_path: &Path) -> Result<()> {
    // ReplaceFileW は元ファイルの DACL、属性、暗号化、圧縮、名前付きストリームをマージする。
    // Rust の読み取り専用ビットを事前コピーするだけでは不完全であり、まず tempfile::keep で
    // 置換ファイルを正規化する必要がある。
    Ok(())
}

#[cfg(not(windows))]
fn replace_temp_file(temp_path: TempPath, destination: &Path) -> Result<()> {
    if let Err(error) = temp_path.persist(destination) {
        let tempfile::PathPersistError { error, path } = error;
        return Err(cleanup_temp_after_error(
            path,
            anyhow!(
                "failed to atomically replace {}: {error}",
                destination.display()
            ),
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn replace_temp_file(temp_path: TempPath, destination: &Path) -> Result<()> {
    let replacement = match temp_path.keep() {
        Ok(path) => path,
        Err(tempfile::PathPersistError { error, path }) => {
            return Err(cleanup_temp_after_error(
                path,
                anyhow!("failed to prepare temporary PDF for replacement: {error}"),
            ));
        }
    };
    let destination_wide = match wide_path(destination) {
        Ok(path) => path,
        Err(error) => return cleanup_kept_temp_after_error(&replacement, error),
    };
    let replacement_wide = match wide_path(&replacement) {
        Ok(path) => path,
        Err(error) => return cleanup_kept_temp_after_error(&replacement, error),
    };
    // IGNORE_* フラグを渡さないのは意図的である。マージ失敗時は ACL や属性を緩めて PDF を
    // 黙って置換せず、中断しなければならない。
    // SAFETY: 両方のパスは呼び出し中有効な NUL 終端 UTF-16 で、省略可能なポインターは null を渡す。
    let replaced = unsafe {
        ReplaceFileW(
            destination_wide.as_ptr(),
            replacement_wide.as_ptr(),
            std::ptr::null(),
            0,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    if replaced != 0 {
        return Ok(());
    }

    let error = anyhow!(
        "failed to atomically replace {} while preserving Windows metadata: {}",
        destination.display(),
        std::io::Error::last_os_error()
    );
    cleanup_kept_temp_after_error(&replacement, error)
}

#[cfg(not(windows))]
fn install_save_as_temp(
    temp_path: TempPath,
    destination: &Path,
    _replace_existing: bool,
) -> Result<()> {
    replace_temp_file(temp_path, destination)
}

#[cfg(windows)]
fn install_save_as_temp(
    temp_path: TempPath,
    destination: &Path,
    replace_existing: bool,
) -> Result<()> {
    if replace_existing {
        return replace_temp_file(temp_path, destination);
    }
    let replacement = match temp_path.keep() {
        Ok(path) => path,
        Err(tempfile::PathPersistError { error, path }) => {
            return Err(cleanup_temp_after_error(
                path,
                anyhow!("failed to prepare temporary PDF for Save As: {error}"),
            ));
        }
    };
    if let Err(error) = fs::rename(&replacement, destination) {
        return cleanup_kept_temp_after_error(
            &replacement,
            anyhow!(
                "failed to create Save As destination {}: {error}",
                destination.display()
            ),
        );
    }
    Ok(())
}

#[cfg(windows)]
fn wide_path(path: &Path) -> Result<Vec<u16>> {
    let mut wide = path.as_os_str().encode_wide().collect::<Vec<_>>();
    ensure!(
        !wide.contains(&0),
        "Windows cannot replace a path containing an embedded NUL: {}",
        path.display()
    );
    wide.push(0);
    Ok(wide)
}

// =================================================================
// 保存した PDF の検証
// =================================================================
fn verify_saved_document(
    document: &PdfDocument,
    expected_page_count: usize,
    expected_highlights: usize,
    pending_edits: &[PendingEdit],
) -> Result<(usize, Vec<PageRect>)> {
    let verified_highlights = highlight_count(document)?;
    ensure!(
        verified_highlights == expected_highlights,
        "saved PDF Highlight count changed during verification"
    );
    let page_bounds = load_page_bounds(document)?;
    ensure!(
        page_bounds.len() == expected_page_count,
        "saved PDF page count changed during verification"
    );
    verify_pending_annotations(document, pending_edits)?;
    Ok((verified_highlights, page_bounds))
}

// =================================================================
// 一時ファイルの同期と後始末
// =================================================================
fn sync_file(path: &Path) -> Result<()> {
    // Windows の FlushFileBuffers はここでバイトを変更しなくても書き込み可能なハンドルを要求する。
    // 読み取り専用ハンドルでは全ての全書き換えが失敗する。
    let file = fs::OpenOptions::new()
        .write(true)
        .open(path)
        .with_context(|| {
            format!(
                "failed to reopen temporary PDF for syncing: {}",
                path.display()
            )
        })?;
    file.sync_all()
        .with_context(|| format!("failed to sync temporary PDF: {}", path.display()))?;
    Ok(())
}

#[cfg(windows)]
fn cleanup_kept_temp_after_error(path: &Path, error: anyhow::Error) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Err(error),
        // ReplaceFileW はマージまたは移動のエラーを報告しながら置換ファイルを消費することがある。
        // 一時ファイルが見つからないというクリーンアップ結果で最初のエラーを隠してはならない。
        Err(cleanup_error) if cleanup_error.kind() == std::io::ErrorKind::NotFound => Err(error),
        Err(cleanup_error) => Err(anyhow!(
            "{error:#}; additionally failed to remove temporary PDF: {cleanup_error}"
        )),
    }
}

fn cleanup_temp_after_error(temp_path: TempPath, error: anyhow::Error) -> anyhow::Error {
    match temp_path.close() {
        Ok(()) => error,
        Err(cleanup_error) => {
            anyhow!("{error:#}; additionally failed to remove temporary PDF: {cleanup_error}")
        }
    }
}

#[cfg(test)]
#[path = "tests/save.rs"]
mod tests;
