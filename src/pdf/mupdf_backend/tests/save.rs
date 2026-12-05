#[cfg(unix)]
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
#[cfg(windows)]
use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};

use mupdf::{Rect, Size};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_HIDDEN};

use crate::domain::document::HighlightCapability;
use crate::domain::selection::{PagePoint, PageQuad};
use crate::pdf::test_support::write_blank_pdf;

use super::super::tests::tile_request;
#[cfg(windows)]
use super::PdfWriteOptions;
use super::{
    MuPdfBackend, PdfDocument, TempFileBuilder, fs, highlight_count, persist_temp_if_current,
    read_document_version, verify_saved_document,
};

#[test]
fn second_page_highlight_is_incrementally_saved_and_verified() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("highlight-roundtrip.pdf");
    let path_text = path.to_str().unwrap();
    {
        let mut document = PdfDocument::new();
        let _first_page = document.new_page(Size::new(300.0, 400.0)).unwrap();
        let _second_page = document.new_page(Size::new(400.0, 300.0)).unwrap();
        document.save(path_text).unwrap();
    }

    let mut backend = MuPdfBackend::open(path).unwrap();
    let initial = backend.info().unwrap();
    assert_eq!(initial.page_bounds.len(), 2);
    let second_page = backend
        .render_tile(tile_request(1, 1.0, 7, 0))
        .unwrap()
        .unwrap();
    assert_eq!(second_page.page_index, 1);
    assert_eq!(second_page.generation, 7);
    assert!(second_page.page_pixel_width > second_page.page_pixel_height);
    let unannotated_pixels = second_page.pixels_rgba;

    backend
        .create_highlight(
            1,
            &[PageQuad {
                upper_left: PagePoint::new(40.0, 40.0),
                upper_right: PagePoint::new(180.0, 40.0),
                lower_left: PagePoint::new(40.0, 60.0),
                lower_right: PagePoint::new(180.0, 60.0),
            }],
        )
        .unwrap();
    assert!(backend.info().unwrap().dirty);
    let annotated_page = backend
        .render_tile(tile_request(1, 1.0, 8, 1))
        .unwrap()
        .unwrap();
    assert_ne!(annotated_page.pixels_rgba, unannotated_pixels);

    let verified_highlights = backend.save().unwrap();
    let saved = backend.info().unwrap();
    assert_eq!(verified_highlights, 1);
    assert_eq!(saved.highlight_count, 1);
    assert!(!saved.dirty);
}

#[test]
fn redacted_pdf_accepts_highlight_and_is_saved_by_full_rewrite() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("redacted.pdf");
    let path_text = path.to_str().unwrap();
    write_blank_pdf(&path);

    let original_mode = fs::metadata(&path).unwrap().permissions();
    let mut backend = MuPdfBackend::open(path.clone()).unwrap();
    let mut page = backend.document.load_pdf_page(0).unwrap();
    page.add_redact_annotation(Rect::new(0.0, 0.0, 10.0, 10.0))
        .unwrap();
    assert!(page.apply_redactions().unwrap());
    // 本番コマンドが 1 回のバックエンド呼び出しの外でページを保持することはない。
    // このテスト専用ハンドルを ReplaceFileW の前に破棄し、Windows でバックエンドの
    // 実際の所有権境界をテストする。
    drop(page);
    assert!(!backend.document.can_be_saved_incrementally());
    assert_eq!(
        backend.info().unwrap().highlight_capability,
        HighlightCapability::Allowed
    );
    backend
        .create_highlight(
            0,
            &[PageQuad {
                upper_left: PagePoint::new(20.0, 20.0),
                upper_right: PagePoint::new(80.0, 20.0),
                lower_left: PagePoint::new(20.0, 40.0),
                lower_right: PagePoint::new(80.0, 40.0),
            }],
        )
        .unwrap();
    assert!(backend.info().unwrap().dirty);

    assert_eq!(backend.save().unwrap(), 1);
    let saved = backend.info().unwrap();
    assert_eq!(saved.page_bounds.len(), 1);
    assert_eq!(saved.highlight_count, 1);
    assert!(!saved.dirty);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().readonly(),
        original_mode.readonly()
    );
    #[cfg(unix)]
    assert_eq!(fs::metadata(&path).unwrap().mode(), original_mode.mode());
    assert!(!fs::read_dir(directory.path()).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".lunapdf-")
    }));

    let reopened = PdfDocument::open(path_text).unwrap();
    assert_eq!(reopened.page_count().unwrap(), 1);
    assert_eq!(highlight_count(&reopened).unwrap(), 1);
}

#[test]
fn recovery_state_forces_full_rewrite_even_when_mupdf_reports_incremental() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("memory-recovery.pdf");
    write_blank_pdf(&path);
    let bytes = fs::read(&path).unwrap();
    let recovery = PdfDocument::from_bytes(&bytes).unwrap();
    let mut backend = MuPdfBackend::open(path).unwrap();

    // MuPDF はバイトを基盤とするドキュメントを増分書き込み可能と報告することがある。
    // そのためバックエンドは、復旧再試行でこの値を信頼せず、パスとの関連付けを明示的に追跡する。
    assert!(recovery.can_be_saved_incrementally());
    backend.document = recovery;
    backend.incremental_association_lost = true;
    assert!(!backend.should_save_incrementally());
    assert!(!backend.info().unwrap().can_save_incrementally);
}

#[test]
fn externally_replaced_pdf_is_not_overwritten_by_save() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("external-change.pdf");
    write_blank_pdf(&path);
    let mut backend = MuPdfBackend::open(path.clone()).unwrap();
    backend
        .create_highlight(
            0,
            &[PageQuad {
                upper_left: PagePoint::new(20.0, 20.0),
                upper_right: PagePoint::new(80.0, 20.0),
                lower_left: PagePoint::new(20.0, 40.0),
                lower_right: PagePoint::new(80.0, 40.0),
            }],
        )
        .unwrap();
    let external_bytes = b"%PDF-1.7\n% external replacement is intentionally distinct\n";
    fs::write(&path, external_bytes).unwrap();

    let error = backend.save().unwrap_err();

    assert!(error.to_string().contains("changed outside LunaPDF"));
    assert!(backend.info().unwrap().dirty);
    assert_eq!(fs::read(path).unwrap(), external_bytes);
}

#[test]
fn save_as_verifies_temp_copy_and_keeps_source_unchanged() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("save-as-source.pdf");
    let destination = directory.path().join("save-as-copy.pdf");
    write_blank_pdf(&source);
    let source_before = fs::read(&source).unwrap();
    let mut backend = MuPdfBackend::open(source.clone()).unwrap();
    backend
        .create_highlight(
            0,
            &[PageQuad {
                upper_left: PagePoint::new(20.0, 20.0),
                upper_right: PagePoint::new(80.0, 20.0),
                lower_left: PagePoint::new(20.0, 40.0),
                lower_right: PagePoint::new(80.0, 40.0),
            }],
        )
        .unwrap();

    backend.save_as(&destination, None).unwrap();

    assert_eq!(fs::read(&source).unwrap(), source_before);
    let saved = PdfDocument::open(destination.to_str().unwrap()).unwrap();
    assert_eq!(highlight_count(&saved).unwrap(), 1);
    assert!(backend.info().unwrap().dirty);
    assert!(!fs::read_dir(directory.path()).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".lunapdf-save-as-")
    }));
}

#[test]
fn self_save_synchronizes_version_without_an_external_reload() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("self-save-sync.pdf");
    write_blank_pdf(&source);
    let mut backend = MuPdfBackend::open(source.clone()).unwrap();
    backend
        .create_highlight(
            0,
            &[PageQuad {
                upper_left: PagePoint::new(20.0, 20.0),
                upper_right: PagePoint::new(80.0, 20.0),
                lower_left: PagePoint::new(20.0, 40.0),
                lower_right: PagePoint::new(80.0, 40.0),
            }],
        )
        .unwrap();
    let before_save = backend.info().unwrap().version;

    backend.save().unwrap();
    let after_save = backend.info().unwrap();

    assert_eq!(after_save.version, read_document_version(&source).unwrap());
    assert_ne!(after_save.version, before_save);
    assert!(!after_save.dirty);
}

#[test]
fn save_as_destination_compare_and_swap_rejects_third_party_change() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("save-as-cas-source.pdf");
    let destination = directory.path().join("save-as-cas-destination.pdf");
    write_blank_pdf(&source);
    write_blank_pdf(&destination);
    let backend = MuPdfBackend::open(source).unwrap();
    let expected = read_document_version(&destination).unwrap();
    let external = b"third party destination";
    fs::write(&destination, external).unwrap();

    let error = backend.save_as(&destination, Some(expected)).unwrap_err();

    assert!(error.to_string().contains("destination changed"));
    assert_eq!(fs::read(&destination).unwrap(), external);
}

#[cfg(unix)]
#[test]
fn save_as_rejects_hardlink_to_source_before_writing() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("save-as-hardlink-source.pdf");
    let destination = directory.path().join("save-as-hardlink-destination.pdf");
    write_blank_pdf(&source);
    fs::hard_link(&source, &destination).unwrap();
    let backend = MuPdfBackend::open(source).unwrap();

    let error = backend.save_as(
        &destination,
        Some(read_document_version(&destination).unwrap()),
    );

    assert!(error.is_err());
    assert!(error.unwrap_err().to_string().contains("source PDF"));
}

#[test]
fn version_check_before_replace_preserves_external_bytes_and_cleans_temp() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("external-before-replace.pdf");
    write_blank_pdf(&path);
    let backend = MuPdfBackend::open(path.clone()).unwrap();
    let expected_version = backend.version;
    let named_temp = TempFileBuilder::new()
        .prefix(".lunapdf-")
        .suffix(".pdf")
        .tempfile_in(directory.path())
        .unwrap();
    let temp_path = named_temp.into_temp_path();
    fs::write(&temp_path, b"candidate bytes").unwrap();
    let external_bytes = b"external replacement before atomic replace";
    fs::write(&path, external_bytes).unwrap();

    let mut callback_called = false;
    let error = persist_temp_if_current(temp_path, &path, expected_version, || {
        callback_called = true;
    })
    .unwrap_err();
    assert!(error.to_string().contains("changed outside LunaPDF"));
    assert!(!callback_called);
    assert_eq!(fs::read(&path).unwrap(), external_bytes);
    assert!(!fs::read_dir(directory.path()).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".lunapdf-")
    }));
}

#[test]
fn persist_callback_runs_only_after_current_version_check_succeeds() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("callback.pdf");
    #[cfg(not(windows))]
    write_blank_pdf(&path);
    #[cfg(windows)]
    let original_attributes = {
        use std::io::Write as _;

        let attributes = FILE_ATTRIBUTE_ARCHIVE | FILE_ATTRIBUTE_HIDDEN;
        let mut document = PdfDocument::new();
        let _page = document.new_page(Size::new(300.0, 400.0)).unwrap();
        let mut bytes = Vec::new();
        document
            .write_to_with_options(&mut bytes, PdfWriteOptions::default())
            .unwrap();
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .attributes(attributes)
            .open(&path)
            .unwrap()
            .write_all(&bytes)
            .unwrap();
        let actual_attributes = fs::metadata(&path).unwrap().file_attributes();
        assert_eq!(actual_attributes & attributes, attributes);
        actual_attributes
    };
    let expected_version = read_document_version(&path).unwrap();
    let named_temp = TempFileBuilder::new()
        .prefix(".lunapdf-")
        .suffix(".pdf")
        .tempfile_in(directory.path())
        .unwrap();
    let temp_path = named_temp.into_temp_path();
    write_blank_pdf(&temp_path);
    let mut callback_called = false;
    persist_temp_if_current(temp_path, &path, expected_version, || {
        callback_called = true;
    })
    .unwrap();
    assert!(callback_called);
    assert_eq!(
        PdfDocument::open(path.to_str().unwrap())
            .unwrap()
            .page_count()
            .unwrap(),
        1
    );
    #[cfg(windows)]
    {
        let current_attributes = fs::metadata(&path).unwrap().file_attributes();
        assert_eq!(current_attributes, original_attributes);
    }
}

#[test]
fn pre_replace_verification_failure_keeps_original_and_cleans_temp() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("verification-failure.pdf");
    write_blank_pdf(&path);
    let original_bytes = fs::read(&path).unwrap();
    let named_temp = TempFileBuilder::new()
        .prefix(".lunapdf-")
        .suffix(".pdf")
        .tempfile_in(directory.path())
        .unwrap();
    let temp_path = named_temp.into_temp_path();
    write_blank_pdf(&temp_path);
    let temporary_document = PdfDocument::open(temp_path.to_str().unwrap()).unwrap();

    let error = verify_saved_document(&temporary_document, 1, 1, &[]).unwrap_err();
    assert!(error.to_string().contains("Highlight count changed"));
    drop(temporary_document);
    temp_path.close().unwrap();
    assert_eq!(fs::read(&path).unwrap(), original_bytes);
    assert!(!fs::read_dir(directory.path()).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".lunapdf-")
    }));
}
