use std::fs;

use mupdf::Size;
use mupdf::pdf::{Encryption, PdfDocument, PdfWriteOptions};

use crate::pdf::test_support::write_blank_pdf;

use super::super::{MuPdfBackend, load_page_bounds, read_document_version};

#[test]
fn page_bounds_include_intrinsic_pdf_rotate_0_90_180_270() {
    let mut document = PdfDocument::new();
    for rotation in [0, 90, 180, 270] {
        let mut page = document.new_page(Size::new(300.0, 400.0)).unwrap();
        page.set_rotation(rotation).unwrap();
        page.update().unwrap();
    }

    let page_bounds = load_page_bounds(&document).unwrap();
    let dimensions = page_bounds
        .iter()
        .map(|bounds| (bounds.width(), bounds.height()))
        .collect::<Vec<_>>();
    assert_eq!(
        dimensions,
        vec![
            (300.0, 400.0),
            (400.0, 300.0),
            (300.0, 400.0),
            (400.0, 300.0)
        ]
    );
}

#[test]
fn password_protected_pdf_is_rejected_before_page_geometry() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("encrypted.pdf");
    let path_text = path.to_str().unwrap();
    {
        let mut document = PdfDocument::new();
        let _page = document.new_page(Size::new(300.0, 400.0)).unwrap();
        let mut options = PdfWriteOptions::default();
        options
            .set_encryption(Encryption::Aes256)
            .set_user_password("user-password")
            .set_owner_password("owner-password");
        document.save_with_options(path_text, options).unwrap();
    }

    let error = MuPdfBackend::open(path)
        .err()
        .expect("encrypted PDF must fail");

    assert!(
        error
            .to_string()
            .contains("password-protected documents are not supported")
    );
}

#[test]
fn corrupt_pdf_is_rejected_without_changing_original_bytes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("corrupt.pdf");
    let bytes = b"not a PDF";
    fs::write(&path, bytes).unwrap();

    assert!(MuPdfBackend::open(path.clone()).is_err());
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn renamed_document_rebinds_only_the_same_file_identity() {
    let directory = tempfile::tempdir().unwrap();
    let original = directory.path().join("original.pdf");
    let renamed = directory.path().join("renamed.pdf");
    write_blank_pdf(&original);
    let mut backend = MuPdfBackend::open(original.clone()).unwrap();
    std::fs::rename(&original, &renamed).unwrap();

    backend.rebind_path(renamed.clone()).unwrap();
    assert_eq!(backend.info().unwrap().path, renamed);

    write_blank_pdf(&original);
    assert!(backend.rebind_path(original).is_err());
}

#[test]
fn rename_with_content_change_rebinds_path_without_falsifying_old_version() {
    let directory = tempfile::tempdir().unwrap();
    let original = directory.path().join("rename-content-original.pdf");
    let renamed = directory.path().join("rename-content-renamed.pdf");
    write_blank_pdf(&original);
    let mut backend = MuPdfBackend::open(original).unwrap();
    let old_version = backend.info().unwrap().version;
    fs::rename(
        directory.path().join("rename-content-original.pdf"),
        &renamed,
    )
    .unwrap();
    fs::write(&renamed, b"%PDF-1.7\n% changed after rename\n").unwrap();
    let new_version = read_document_version(&renamed).unwrap();

    let info = backend.rebind_path(renamed.clone()).unwrap();

    assert_eq!(info.path, renamed);
    assert_eq!(info.version, old_version);
    assert_ne!(new_version, old_version);
}

#[test]
fn reload_failure_keeps_old_info_and_corrupt_to_valid_reloads() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("reload-corrupt-valid.pdf");
    write_blank_pdf(&path);
    let mut backend = MuPdfBackend::open(path.clone()).unwrap();
    let old_info = backend.info().unwrap();

    fs::write(&path, b"not a PDF").unwrap();
    assert!(backend.reload(path.clone()).is_err());
    let preserved = backend.info().unwrap();
    assert_eq!(preserved.version, old_info.version);
    assert_eq!(preserved.page_bounds, old_info.page_bounds);

    write_blank_pdf(&path);
    let recovered = backend.reload(path).unwrap();
    assert_eq!(recovered.page_bounds.len(), old_info.page_bounds.len());
    assert_ne!(recovered.version, old_info.version);
}

#[test]
fn zero_byte_reload_and_disappear_recreate_preserve_the_old_document() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("reload-transient.pdf");
    write_blank_pdf(&path);
    let mut backend = MuPdfBackend::open(path.clone()).unwrap();
    let old_info = backend.info().unwrap();

    fs::write(&path, []).unwrap();
    assert!(backend.reload(path.clone()).is_err());
    assert_eq!(backend.info().unwrap().version, old_info.version);

    fs::remove_file(&path).unwrap();
    write_blank_pdf(&path);
    assert_ne!(read_document_version(&path).unwrap(), old_info.version);
    assert_eq!(backend.info().unwrap().version, old_info.version);
}
