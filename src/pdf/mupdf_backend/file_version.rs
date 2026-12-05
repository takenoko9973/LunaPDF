use std::fs;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt as _;
#[cfg(windows)]
use std::os::windows::io::AsRawHandle as _;
use std::path::Path;

use anyhow::{Context, Result, ensure};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
};

use crate::domain::document::DocumentVersion;

// =================================================================
// ファイルの識別情報と版の取得
// =================================================================
pub(crate) fn read_document_version(path: &Path) -> Result<DocumentVersion> {
    // ハンドルベースのメタデータは Windows のボリューム ID とファイル ID を提供する。
    // パスのみのメタデータではこれらが欠落し、同じサイズのパス置換を検出できない場合がある。
    let file = fs::File::open(path)
        .with_context(|| format!("failed to open PDF metadata: {}", path.display()))?;
    let metadata = file
        .metadata()
        .with_context(|| format!("failed to read PDF metadata: {}", path.display()))?;
    let (identity_primary, identity_secondary) = file_identity(&file, &metadata)?;
    Ok(DocumentVersion {
        identity_primary,
        identity_secondary,
        length: metadata.len(),
        modified: metadata
            .modified()
            .with_context(|| format!("failed to read PDF modification time: {}", path.display()))?,
    })
}

// 最初から存在しない保存先だけを None とする。版の取得中に消えた場合はエラーを返す。
pub(crate) fn read_optional_document_version(path: &Path) -> Result<Option<DocumentVersion>> {
    match fs::metadata(path) {
        Ok(_) => read_document_version(path).map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error)
            .with_context(|| format!("failed to inspect Save As destination: {}", path.display())),
    }
}

#[cfg(unix)]
fn file_identity(_file: &fs::File, metadata: &fs::Metadata) -> Result<(u64, u64)> {
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(windows)]
fn file_identity(file: &fs::File, _metadata: &fs::Metadata) -> Result<(u64, u64)> {
    let mut information = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `file` は有効なオープンハンドルを所有し、`information` はこの同期 Windows API
    // 呼び出しの期間中、書き込み可能なままである。
    let succeeded = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut information) };
    ensure!(
        succeeded != 0,
        "failed to query the Windows PDF file identity: {}",
        std::io::Error::last_os_error()
    );

    // Windows は永続的な 64 ビットファイルインデックスを 2 つの DWORD に分割する。
    // 同じサイズのパス置換も検出できるよう、完全な値を保持する。
    let file_index =
        (u64::from(information.nFileIndexHigh) << 32) | u64::from(information.nFileIndexLow);
    Ok((u64::from(information.dwVolumeSerialNumber), file_index))
}

// =================================================================
// 読み込み・保存時の版の照合
// =================================================================
/// MuPDF の `open`・`read` 処理と競合するパス置換またはインプレース書き込みを拒否する。
pub(super) fn stable_open_version(
    before: DocumentVersion,
    after: DocumentVersion,
) -> Result<DocumentVersion> {
    ensure!(
        before == after,
        "the PDF changed while LunaPDF was opening it"
    );
    Ok(after)
}

pub(super) fn ensure_current_version(path: &Path, expected: DocumentVersion) -> Result<()> {
    let current_version = read_document_version(path)?;
    ensure!(
        current_version == expected,
        "the PDF changed outside LunaPDF; refusing to overwrite it"
    );
    Ok(())
}

pub(super) fn ensure_destination_version(
    path: &Path,
    expected_destination: Option<DocumentVersion>,
) -> Result<()> {
    let actual = read_optional_document_version(path)?;
    ensure!(
        actual == expected_destination,
        "Save As destination changed before atomic install"
    );
    Ok(())
}

#[cfg(test)]
#[path = "tests/file_version.rs"]
mod tests;
