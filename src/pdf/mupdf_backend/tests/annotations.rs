use std::path::PathBuf;
use std::time::Duration;

use mupdf::shape::{Shape, TextOptions};
use mupdf::{Rect, Size};

use crate::domain::selection::TextSnapshotRequest;
use crate::pdf::test_support::write_blank_pdf;

use super::super::physical_memory_bytes;
use super::{
    AnnotationColor, AnnotationDeleteRequest, AnnotationFlags, AnnotationId, AnnotationPageRequest,
    AnnotationUpdateRequest, EditAction, HighlightCapability, HighlightIndexRequest, Instant,
    MuPdfBackend, PDF_COORDINATE_TOLERANCE, PDF_PROPERTY_TOLERANCE, PagePoint, PageQuad, Path,
    PdfAnnotationColor, PdfDocument, Point, Quad, annotation_colors_match, fs,
    highlight_capability_from_constraints, highlight_count, mupdf_quad_from_page, property_matches,
    quad_matches,
};

#[test]
fn annotation_colors_match_gray_and_cmyk_within_component_tolerance() {
    let gray = PdfAnnotationColor::Gray(0.4);
    let gray_nearby = PdfAnnotationColor::Gray(0.4 + PDF_PROPERTY_TOLERANCE * 0.5);
    let gray_far = PdfAnnotationColor::Gray(0.4 + PDF_PROPERTY_TOLERANCE * 2.0);
    assert!(annotation_colors_match(Some(gray), Some(gray_nearby)));
    assert!(!annotation_colors_match(Some(gray), Some(gray_far)));
    assert!(!annotation_colors_match(
        Some(gray),
        Some(PdfAnnotationColor::Rgb {
            red: 0.4,
            green: 0.4,
            blue: 0.4,
        })
    ));

    let cmyk = PdfAnnotationColor::Cmyk {
        cyan: 0.1,
        magenta: 0.2,
        yellow: 0.3,
        key: 0.4,
    };
    let cmyk_nearby = PdfAnnotationColor::Cmyk {
        cyan: 0.1 + PDF_PROPERTY_TOLERANCE * 0.5,
        magenta: 0.2 - PDF_PROPERTY_TOLERANCE * 0.5,
        yellow: 0.3 + PDF_PROPERTY_TOLERANCE * 0.5,
        key: 0.4 + PDF_PROPERTY_TOLERANCE * 0.5,
    };
    let distant_cmyk_colors = [
        (
            "cyan",
            PdfAnnotationColor::Cmyk {
                cyan: 0.1 + PDF_PROPERTY_TOLERANCE * 2.0,
                magenta: 0.2,
                yellow: 0.3,
                key: 0.4,
            },
        ),
        (
            "magenta",
            PdfAnnotationColor::Cmyk {
                cyan: 0.1,
                magenta: 0.2 + PDF_PROPERTY_TOLERANCE * 2.0,
                yellow: 0.3,
                key: 0.4,
            },
        ),
        (
            "yellow",
            PdfAnnotationColor::Cmyk {
                cyan: 0.1,
                magenta: 0.2,
                yellow: 0.3 + PDF_PROPERTY_TOLERANCE * 2.0,
                key: 0.4,
            },
        ),
        (
            "key",
            PdfAnnotationColor::Cmyk {
                cyan: 0.1,
                magenta: 0.2,
                yellow: 0.3,
                key: 0.4 + PDF_PROPERTY_TOLERANCE * 2.0,
            },
        ),
    ];
    assert!(annotation_colors_match(Some(cmyk), Some(cmyk_nearby)));
    for (component, distant) in distant_cmyk_colors {
        assert!(
            !annotation_colors_match(Some(cmyk), Some(distant)),
            "{component} outside the tolerance must not match"
        );
    }
    assert!(!annotation_colors_match(Some(cmyk), Some(gray)));
}

#[test]
fn property_matches_accepts_nearby_values_and_rejects_distant_values() {
    let expected = 0.5;
    assert!(property_matches(
        expected + PDF_PROPERTY_TOLERANCE * 0.5,
        expected
    ));
    assert!(!property_matches(
        expected + PDF_PROPERTY_TOLERANCE * 2.0,
        expected
    ));
}

#[test]
fn quad_matches_respects_coordinate_tolerance_for_each_corner() {
    let expected = PageQuad {
        upper_left: PagePoint::new(10.0, 20.0),
        upper_right: PagePoint::new(30.0, 20.0),
        lower_left: PagePoint::new(10.0, 40.0),
        lower_right: PagePoint::new(30.0, 40.0),
    };

    let mut nearby = mupdf_quad_from_page(&expected);
    nearby.ul.x += PDF_COORDINATE_TOLERANCE * 0.5;
    assert!(quad_matches(&nearby, &expected));

    type DistantCoordinateChange = (&'static str, fn(&mut Quad));
    let distant_coordinate_changes: [DistantCoordinateChange; 8] = [
        ("ul.x", |quad| {
            quad.ul.x += PDF_COORDINATE_TOLERANCE * 2.0;
        }),
        ("ul.y", |quad| {
            quad.ul.y += PDF_COORDINATE_TOLERANCE * 2.0;
        }),
        ("ur.x", |quad| {
            quad.ur.x += PDF_COORDINATE_TOLERANCE * 2.0;
        }),
        ("ur.y", |quad| {
            quad.ur.y += PDF_COORDINATE_TOLERANCE * 2.0;
        }),
        ("ll.x", |quad| {
            quad.ll.x += PDF_COORDINATE_TOLERANCE * 2.0;
        }),
        ("ll.y", |quad| {
            quad.ll.y += PDF_COORDINATE_TOLERANCE * 2.0;
        }),
        ("lr.x", |quad| {
            quad.lr.x += PDF_COORDINATE_TOLERANCE * 2.0;
        }),
        ("lr.y", |quad| {
            quad.lr.y += PDF_COORDINATE_TOLERANCE * 2.0;
        }),
    ];
    for (coordinate, change) in distant_coordinate_changes {
        let mut distant = mupdf_quad_from_page(&expected);
        change(&mut distant);
        assert!(
            !quad_matches(&distant, &expected),
            "{coordinate} outside the tolerance must not match"
        );
    }
}

#[test]
fn readonly_file_reports_readonly_highlight_capability() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("readonly.pdf");
    write_blank_pdf(&path);

    let original_permissions = fs::metadata(&path).unwrap().permissions();
    let mut permissions = original_permissions.clone();
    permissions.set_readonly(true);
    fs::set_permissions(&path, permissions).unwrap();
    let backend = MuPdfBackend::open(path.clone()).unwrap();

    assert_eq!(
        backend.info().unwrap().highlight_capability,
        HighlightCapability::ReadOnlyFile
    );

    // 読み取り専用属性が設定されている間は Windows が削除を拒否することがある。
    // 元のモードまたは属性を復元することで、上記の権限チェックを弱めずに一時ファイルの
    // クリーンアップを移植可能に保つ。
    fs::set_permissions(path, original_permissions).unwrap();
}

#[test]
fn highlight_capability_reports_each_persistence_restriction() {
    assert_eq!(
        highlight_capability_from_constraints(true, true, false),
        HighlightCapability::ReadOnlyFile
    );
    assert_eq!(
        highlight_capability_from_constraints(false, false, false),
        HighlightCapability::AnnotationPermissionDenied
    );
    assert_eq!(
        highlight_capability_from_constraints(false, true, true),
        HighlightCapability::SignedDocument
    );
    assert_eq!(
        highlight_capability_from_constraints(false, true, false),
        HighlightCapability::Allowed
    );
}

#[test]
fn reads_existing_highlight_identity_geometry_comment_color_and_opacity() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("existing-highlight.pdf");
    let path_text = path.to_str().unwrap();
    let expected_xref;
    {
        let mut document = PdfDocument::new();
        let mut page = document.new_page(Size::new(300.0, 400.0)).unwrap();
        let mut annotation = page
            .add_highlight_annotation(Quad::from(Rect::new(30.0, 40.0, 130.0, 60.0)))
            .unwrap();
        annotation
            .set_color(AnnotationColor::Rgb {
                red: 0.1,
                green: 0.2,
                blue: 0.8,
            })
            .unwrap();
        annotation
            .set_contents("外部コメント\nsecond line")
            .unwrap();
        annotation.set_opacity(0.65).unwrap();
        expected_xref = annotation.xref().unwrap();
        annotation.update().unwrap();
        page.update().unwrap();
        drop(annotation);
        drop(page);
        document.save(path_text).unwrap();
    }

    let backend = MuPdfBackend::open(path).unwrap();
    let snapshot = backend
        .annotation_page(AnnotationPageRequest {
            page_index: 0,
            expected_revision: 0,
        })
        .unwrap()
        .unwrap();

    assert_eq!(snapshot.annotations.len(), 1);
    let annotation = &snapshot.annotations[0];
    assert_eq!(annotation.id.xref, expected_xref);
    assert_eq!(annotation.contents, "外部コメント\nsecond line");
    assert!((annotation.opacity - 0.65).abs() < f32::EPSILON);
    assert_eq!(annotation.quads.len(), 1);
    assert!(annotation.can_edit_contents);
    assert!(annotation.can_edit_color);
    assert!(annotation.can_delete);
    let Some(PdfAnnotationColor::Rgb { red, green, blue }) = annotation.color else {
        panic!("expected the existing RGB annotation color");
    };
    assert!((red - 0.1).abs() < f32::EPSILON);
    assert!((green - 0.2).abs() < f32::EPSILON);
    assert!((blue - 0.8).abs() < f32::EPSILON);

    let repeated = backend
        .annotation_page(AnnotationPageRequest {
            page_index: 0,
            expected_revision: 0,
        })
        .unwrap()
        .unwrap();
    assert_eq!(repeated.annotations[0].id.xref, expected_xref);
    assert!(
        backend
            .annotation_page(AnnotationPageRequest {
                page_index: 0,
                expected_revision: 1,
            })
            .unwrap()
            .is_none()
    );
}

#[test]
fn missing_highlight_contents_is_normalized_to_empty_string() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("missing-highlight-contents.pdf");
    let path_text = path.to_str().unwrap();
    {
        let mut document = PdfDocument::new();
        let mut page = document.new_page(Size::new(300.0, 400.0)).unwrap();
        let mut annotation = page
            .add_highlight_annotation(Quad::from(Rect::new(30.0, 40.0, 130.0, 60.0)))
            .unwrap();
        annotation.update().unwrap();
        page.update().unwrap();
        drop(annotation);
        drop(page);
        document.save(path_text).unwrap();
    }

    let backend = MuPdfBackend::open(path).unwrap();
    let snapshot = backend
        .annotation_page(AnnotationPageRequest {
            page_index: 0,
            expected_revision: 0,
        })
        .unwrap()
        .unwrap();
    assert_eq!(snapshot.annotations.len(), 1);
    assert_eq!(snapshot.annotations[0].contents, "");

    let batch = backend
        .highlight_index_batch(HighlightIndexRequest {
            generation: 1,
            expected_revision: 0,
            first_page: 0,
            page_count: 1,
        })
        .unwrap()
        .unwrap();
    assert_eq!(batch.pages.len(), 1);
    assert_eq!(batch.pages[0].highlights.len(), 1);
    assert_eq!(batch.pages[0].highlights[0].contents, "");
}

#[test]
fn highlight_index_batch_keeps_page_and_pdf_annotation_order() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("highlight-index.pdf");
    let path_text = path.to_str().unwrap();
    {
        let mut document = PdfDocument::new();
        let mut first_page = document.new_page(Size::new(300.0, 400.0)).unwrap();
        let mut first = first_page
            .add_highlight_annotation(Quad::from(Rect::new(20.0, 30.0, 120.0, 50.0)))
            .unwrap();
        first.set_contents("first").unwrap();
        first.update().unwrap();
        drop(first);
        let mut ignored = first_page
            .add_underline_annotation(Quad::from(Rect::new(20.0, 60.0, 120.0, 80.0)))
            .unwrap();
        ignored.set_contents("not a Highlight").unwrap();
        ignored.update().unwrap();
        drop(ignored);
        let mut second = first_page
            .add_highlight_annotation(Quad::from(Rect::new(20.0, 90.0, 120.0, 110.0)))
            .unwrap();
        second.set_contents("second").unwrap();
        second.update().unwrap();
        first_page.update().unwrap();
        drop(second);
        drop(first_page);

        let _empty_page = document.new_page(Size::new(300.0, 400.0)).unwrap();
        let mut third_page = document.new_page(Size::new(300.0, 400.0)).unwrap();
        let mut third = third_page
            .add_highlight_annotation(Quad::from(Rect::new(20.0, 30.0, 120.0, 50.0)))
            .unwrap();
        third.set_contents("third").unwrap();
        third.update().unwrap();
        third_page.update().unwrap();
        drop(third);
        drop(third_page);
        document.save(path_text).unwrap();
    }

    let backend = MuPdfBackend::open(path).unwrap();
    let batch = backend
        .highlight_index_batch(HighlightIndexRequest {
            generation: 9,
            expected_revision: 0,
            first_page: 0,
            page_count: 3,
        })
        .unwrap()
        .unwrap();

    assert_eq!(batch.generation, 9);
    assert_eq!(batch.total_pages, 3);
    assert_eq!(
        batch
            .pages
            .iter()
            .map(|page| page.page_index)
            .collect::<Vec<_>>(),
        vec![0, 1, 2]
    );
    assert_eq!(
        batch.pages[0]
            .highlights
            .iter()
            .map(|summary| summary.contents.as_str())
            .collect::<Vec<_>>(),
        vec!["first", "second"]
    );
    assert!(batch.pages[1].highlights.is_empty());
    assert_eq!(batch.pages[2].highlights[0].contents, "third");

    let partial = backend
        .highlight_index_batch(HighlightIndexRequest {
            generation: 10,
            expected_revision: 0,
            first_page: 1,
            page_count: 1,
        })
        .unwrap()
        .unwrap();
    assert_eq!(partial.pages.len(), 1);
    assert_eq!(partial.pages[0].page_index, 1);
    assert!(
        backend
            .highlight_index_batch(HighlightIndexRequest {
                generation: 10,
                expected_revision: 1,
                first_page: 0,
                page_count: 1,
            })
            .unwrap()
            .is_none()
    );
}

#[test]
#[ignore = "generates the explicit Highlight index performance matrix"]
fn measure_highlight_index_performance_matrix() {
    let directory = tempfile::tempdir().unwrap();
    for page_count in [100_usize, 500, 1_000] {
        for highlights_per_page in [0_usize, 1, 10] {
            let path = directory
                .path()
                .join(format!("index-{page_count}-{highlights_per_page}.pdf"));
            write_highlight_index_fixture(&path, page_count, highlights_per_page);
            for batch_size in [8_usize, 16, 32] {
                measure_highlight_index_case(&path, page_count, highlights_per_page, batch_size);
            }
        }
    }
}

fn write_highlight_index_fixture(path: &Path, page_count: usize, highlights_per_page: usize) {
    let mut document = PdfDocument::new();
    for page_index in 0..page_count {
        let mut page = document.new_page(Size::new(300.0, 400.0)).unwrap();
        for highlight_index in 0..highlights_per_page {
            let y = 20.0 + highlight_index as f32 * 20.0;
            let mut annotation = page
                .add_highlight_annotation(Quad::from(Rect::new(20.0, y, 120.0, y + 12.0)))
                .unwrap();
            annotation
                .set_contents(&format!("{page_index}-{highlight_index}"))
                .unwrap();
            annotation.update().unwrap();
        }
        page.update().unwrap();
    }
    document.save(path.to_str().unwrap()).unwrap();
}

fn measure_highlight_index_case(
    path: &Path,
    page_count: usize,
    highlights_per_page: usize,
    batch_size: usize,
) {
    let backend = MuPdfBackend::open(path.to_path_buf()).unwrap();
    let memory_before = physical_memory_bytes();
    let started_at = Instant::now();
    let mut first_item_time = None;
    let mut page_times = Vec::with_capacity(page_count);
    let mut batch_times = Vec::new();
    let mut batch_wait_times = Vec::new();
    let mut previous_batch_finished = None;
    let mut indexed_highlights = 0;
    let mut retained_pages = Vec::with_capacity(page_count);

    for first_page in (0..page_count).step_by(batch_size) {
        if let Some(finished_at) = previous_batch_finished {
            batch_wait_times.push(Instant::now().duration_since(finished_at));
        }
        let pages_in_batch = batch_size.min(page_count - first_page);
        let batch_started_at = Instant::now();
        let batch = backend
            .highlight_index_batch(HighlightIndexRequest {
                generation: 1,
                expected_revision: 0,
                first_page,
                page_count: pages_in_batch,
            })
            .unwrap()
            .unwrap();
        batch_times.push(batch_started_at.elapsed());
        for page in batch.pages {
            indexed_highlights += page.highlights.len();
            if first_item_time.is_none() && !page.highlights.is_empty() {
                first_item_time = Some(started_at.elapsed());
            }
            page_times.push(page.scan_time);
            retained_pages.push(page.highlights);
        }
        previous_batch_finished = Some(Instant::now());
    }

    let total_time = started_at.elapsed();
    let memory_after = physical_memory_bytes();
    let (mean_page, median_page, p95_page) = duration_statistics(&page_times);
    let mean_batch_wait = duration_mean(&batch_wait_times);
    let first_batch = batch_times.first().copied().unwrap_or_default();
    let longest_batch = batch_times.iter().copied().max().unwrap_or_default();
    assert_eq!(indexed_highlights, page_count * highlights_per_page);
    assert_eq!(retained_pages.len(), page_count);
    eprintln!(
        concat!(
            "HIGHLIGHT_INDEX_METRIC pages={} highlights_per_page={} batch={} ",
            "first_batch_ms={:.3} first_item_ms={} total_ms={:.3} page_mean_us={:.3} ",
            "page_median_us={:.3} page_p95_us={:.3} batch_wait_mean_us={:.3} ",
            "memory_before={} memory_after={} memory_delta={} longest_batch_ms={:.3}"
        ),
        page_count,
        highlights_per_page,
        batch_size,
        first_batch.as_secs_f64() * 1_000.0,
        first_item_time
            .map(|duration| format!("{:.3}", duration.as_secs_f64() * 1_000.0))
            .unwrap_or_else(|| "none".to_owned()),
        total_time.as_secs_f64() * 1_000.0,
        mean_page.as_secs_f64() * 1_000_000.0,
        median_page.as_secs_f64() * 1_000_000.0,
        p95_page.as_secs_f64() * 1_000_000.0,
        mean_batch_wait.as_secs_f64() * 1_000_000.0,
        memory_before
            .map(|bytes| bytes.to_string())
            .unwrap_or_else(|| "unavailable".to_owned()),
        memory_after
            .map(|bytes| bytes.to_string())
            .unwrap_or_else(|| "unavailable".to_owned()),
        memory_delta(memory_before, memory_after)
            .map(|bytes| bytes.to_string())
            .unwrap_or_else(|| "unavailable".to_owned()),
        longest_batch.as_secs_f64() * 1_000.0,
    );
}

fn duration_statistics(durations: &[Duration]) -> (Duration, Duration, Duration) {
    let mut sorted = durations.to_vec();
    sorted.sort_unstable();
    let median = sorted[sorted.len() / 2];
    let p95_index = (sorted.len() * 95).div_ceil(100).saturating_sub(1);
    (duration_mean(&sorted), median, sorted[p95_index])
}

fn duration_mean(durations: &[Duration]) -> Duration {
    if durations.is_empty() {
        return Duration::ZERO;
    }
    let total_seconds = durations.iter().map(Duration::as_secs_f64).sum::<f64>();
    Duration::from_secs_f64(total_seconds / durations.len() as f64)
}

fn memory_delta(before: Option<usize>, after: Option<usize>) -> Option<i128> {
    let before = i128::try_from(before?).ok()?;
    let after = i128::try_from(after?).ok()?;
    Some(after - before)
}

#[test]
fn annotation_flags_limit_only_the_supported_edits() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("locked-highlights.pdf");
    let path_text = path.to_str().unwrap();
    let contents_locked_xref;
    let properties_locked_xref;
    {
        let mut document = PdfDocument::new();
        let mut page = document.new_page(Size::new(300.0, 400.0)).unwrap();
        let mut contents_locked = page
            .add_highlight_annotation(Quad::from(Rect::new(30.0, 40.0, 130.0, 60.0)))
            .unwrap();
        contents_locked
            .set_flags(AnnotationFlags::IS_LOCKED_CONTENTS)
            .unwrap();
        contents_locked_xref = contents_locked.xref().unwrap();
        contents_locked.update().unwrap();
        drop(contents_locked);

        let mut properties_locked = page
            .add_highlight_annotation(Quad::from(Rect::new(30.0, 80.0, 130.0, 100.0)))
            .unwrap();
        properties_locked
            .set_flags(AnnotationFlags::IS_LOCKED)
            .unwrap();
        properties_locked_xref = properties_locked.xref().unwrap();
        properties_locked.update().unwrap();
        page.update().unwrap();
        drop(properties_locked);
        drop(page);
        document.save(path_text).unwrap();
    }

    let mut backend = MuPdfBackend::open(path).unwrap();
    let snapshot = backend
        .annotation_page(AnnotationPageRequest {
            page_index: 0,
            expected_revision: 0,
        })
        .unwrap()
        .unwrap();
    let contents_locked = snapshot
        .annotations
        .iter()
        .find(|annotation| annotation.id.xref == contents_locked_xref)
        .unwrap();
    let properties_locked = snapshot
        .annotations
        .iter()
        .find(|annotation| annotation.id.xref == properties_locked_xref)
        .unwrap();

    assert!(!contents_locked.can_edit_contents);
    assert!(contents_locked.can_edit_color);
    assert!(contents_locked.can_delete);
    assert!(!properties_locked.can_edit_contents);
    assert!(!properties_locked.can_edit_color);
    assert!(!properties_locked.can_delete);
    assert!(
        backend
            .update_annotation(AnnotationUpdateRequest {
                id: contents_locked.id,
                expected_revision: 0,
                contents: Some("拒否される更新".to_owned()),
                color: None,
            })
            .is_err()
    );
    assert!(
        backend
            .update_annotation(AnnotationUpdateRequest {
                id: properties_locked.id,
                expected_revision: 0,
                contents: None,
                color: Some(PdfAnnotationColor::Rgb {
                    red: 1.0,
                    green: 0.0,
                    blue: 0.0,
                }),
            })
            .is_err()
    );
    assert!(
        backend
            .delete_annotation(AnnotationDeleteRequest {
                id: properties_locked.id,
                expected_revision: 0,
            })
            .is_err()
    );
    assert_eq!(backend.info().unwrap().revision, 0);
    assert!(!backend.info().unwrap().dirty);
}

#[test]
fn updates_existing_highlight_and_undo_restores_exact_properties() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("update-highlight.pdf");
    let path_text = path.to_str().unwrap();
    let expected_xref;
    {
        let mut document = PdfDocument::new();
        let mut page = document.new_page(Size::new(300.0, 400.0)).unwrap();
        let mut annotation = page
            .add_highlight_annotation(Quad::from(Rect::new(30.0, 40.0, 130.0, 60.0)))
            .unwrap();
        annotation.set_contents("更新前").unwrap();
        annotation
            .set_color(AnnotationColor::Rgb {
                red: 0.1,
                green: 0.2,
                blue: 0.8,
            })
            .unwrap();
        annotation.set_opacity(0.65).unwrap();
        expected_xref = annotation.xref().unwrap();
        annotation.update().unwrap();
        page.update().unwrap();
        drop(annotation);
        drop(page);
        document.save(path_text).unwrap();
    }

    let mut backend = MuPdfBackend::open(path).unwrap();
    let id = AnnotationId {
        page_index: 0,
        xref: expected_xref,
    };
    let action = backend
        .update_annotation(AnnotationUpdateRequest {
            id,
            expected_revision: 0,
            contents: Some("日本語\nupdated".to_owned()),
            color: Some(PdfAnnotationColor::Rgb {
                red: 0.9,
                green: 0.1,
                blue: 0.2,
            }),
        })
        .unwrap();

    assert!(matches!(
        action,
        EditAction::UpdateAnnotation {
            annotation_id,
            revision_after: 1
        } if annotation_id == id
    ));
    assert!(backend.info().unwrap().dirty);
    let updated = backend
        .annotation_page(AnnotationPageRequest {
            page_index: 0,
            expected_revision: 1,
        })
        .unwrap()
        .unwrap();
    let updated = &updated.annotations[0];
    assert_eq!(updated.id, id);
    assert_eq!(updated.contents, "日本語\nupdated");
    assert!(annotation_colors_match(
        updated.color,
        Some(PdfAnnotationColor::Rgb {
            red: 0.9,
            green: 0.1,
            blue: 0.2,
        })
    ));
    assert!(property_matches(updated.opacity, 0.65));

    backend.undo(action).unwrap();

    assert!(!backend.info().unwrap().dirty);
    let restored = backend
        .annotation_page(AnnotationPageRequest {
            page_index: 0,
            expected_revision: 2,
        })
        .unwrap()
        .unwrap();
    let restored = &restored.annotations[0];
    assert_eq!(restored.id, id);
    assert_eq!(restored.contents, "更新前");
    assert!(annotation_colors_match(
        restored.color,
        Some(PdfAnnotationColor::Rgb {
            red: 0.1,
            green: 0.2,
            blue: 0.8,
        })
    ));
    assert!(property_matches(restored.opacity, 0.65));
}

#[test]
fn update_and_delete_survive_save_and_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("persist-mutations.pdf");
    let path_text = path.to_str().unwrap();
    let update_xref;
    let delete_xref;
    {
        let mut document = PdfDocument::new();
        let mut page = document.new_page(Size::new(300.0, 400.0)).unwrap();
        let mut update_target = page
            .add_highlight_annotation(Quad::from(Rect::new(20.0, 30.0, 120.0, 50.0)))
            .unwrap();
        update_xref = update_target.xref().unwrap();
        update_target.update().unwrap();
        drop(update_target);
        let mut delete_target = page
            .add_highlight_annotation(Quad::from(Rect::new(20.0, 70.0, 120.0, 90.0)))
            .unwrap();
        delete_target.set_contents("削除対象").unwrap();
        delete_xref = delete_target.xref().unwrap();
        delete_target.update().unwrap();
        page.update().unwrap();
        drop(delete_target);
        drop(page);
        document.save(path_text).unwrap();
    }

    let mut backend = MuPdfBackend::open(path).unwrap();
    backend
        .update_annotation(AnnotationUpdateRequest {
            id: AnnotationId {
                page_index: 0,
                xref: update_xref,
            },
            expected_revision: 0,
            contents: Some("保存後コメント\nsecond line".to_owned()),
            color: Some(PdfAnnotationColor::Rgb {
                red: 0.2,
                green: 0.8,
                blue: 0.3,
            }),
        })
        .unwrap();
    backend
        .delete_annotation(AnnotationDeleteRequest {
            id: AnnotationId {
                page_index: 0,
                xref: delete_xref,
            },
            expected_revision: 1,
        })
        .unwrap();
    backend
        .update_annotation(AnnotationUpdateRequest {
            id: AnnotationId {
                page_index: 0,
                xref: update_xref,
            },
            expected_revision: 2,
            contents: Some("最後のコメント\nsecond line".to_owned()),
            color: None,
        })
        .unwrap();

    assert_eq!(backend.save().unwrap(), 1);
    assert!(!backend.info().unwrap().dirty);
    let saved = backend
        .annotation_page(AnnotationPageRequest {
            page_index: 0,
            expected_revision: 4,
        })
        .unwrap()
        .unwrap();
    assert_eq!(saved.annotations.len(), 1);
    assert_eq!(saved.annotations[0].id.xref, update_xref);
    assert_eq!(saved.annotations[0].contents, "最後のコメント\nsecond line");
    assert!(annotation_colors_match(
        saved.annotations[0].color,
        Some(PdfAnnotationColor::Rgb {
            red: 0.2,
            green: 0.8,
            blue: 0.3,
        })
    ));
}

#[test]
fn delete_undo_restores_target_and_leaves_other_annotation_unchanged() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("delete-undo.pdf");
    let path_text = path.to_str().unwrap();
    let target_xref;
    let other_xref;
    {
        let mut document = PdfDocument::new();
        let mut page = document.new_page(Size::new(300.0, 400.0)).unwrap();
        let mut target = page
            .add_highlight_annotation(Quad::from(Rect::new(20.0, 30.0, 120.0, 50.0)))
            .unwrap();
        target.set_contents("復元対象").unwrap();
        target.set_opacity(0.4).unwrap();
        target_xref = target.xref().unwrap();
        target.update().unwrap();
        drop(target);
        let mut other = page
            .add_highlight_annotation(Quad::from(Rect::new(20.0, 70.0, 120.0, 90.0)))
            .unwrap();
        other.set_contents("変更しない").unwrap();
        other_xref = other.xref().unwrap();
        other.update().unwrap();
        page.update().unwrap();
        drop(other);
        drop(page);
        document.save(path_text).unwrap();
    }

    let mut backend = MuPdfBackend::open(path).unwrap();
    let target_id = AnnotationId {
        page_index: 0,
        xref: target_xref,
    };
    let action = backend
        .delete_annotation(AnnotationDeleteRequest {
            id: target_id,
            expected_revision: 0,
        })
        .unwrap();
    let deleted = backend
        .annotation_page(AnnotationPageRequest {
            page_index: 0,
            expected_revision: 1,
        })
        .unwrap()
        .unwrap();
    assert_eq!(deleted.annotations.len(), 1);
    assert_eq!(deleted.annotations[0].id.xref, other_xref);

    backend.undo(action).unwrap();

    let restored = backend
        .annotation_page(AnnotationPageRequest {
            page_index: 0,
            expected_revision: 2,
        })
        .unwrap()
        .unwrap();
    assert_eq!(restored.annotations.len(), 2);
    let target = restored
        .annotations
        .iter()
        .find(|annotation| annotation.id == target_id)
        .unwrap();
    assert_eq!(target.contents, "復元対象");
    assert!(property_matches(target.opacity, 0.4));
    assert!(
        restored
            .annotations
            .iter()
            .any(|annotation| annotation.id.xref == other_xref
                && annotation.contents == "変更しない")
    );
    assert!(!backend.info().unwrap().dirty);
}

#[test]
fn stale_or_wrong_annotation_identity_is_rejected_without_dirtying_document() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("reject-stale-annotation.pdf");
    write_blank_pdf(&path);
    let mut backend = MuPdfBackend::open(path).unwrap();

    let missing = AnnotationId {
        page_index: 0,
        xref: 999_999,
    };
    assert!(
        backend
            .update_annotation(AnnotationUpdateRequest {
                id: missing,
                expected_revision: 1,
                contents: Some("stale".to_owned()),
                color: None,
            })
            .is_err()
    );
    assert!(
        backend
            .delete_annotation(AnnotationDeleteRequest {
                id: missing,
                expected_revision: 0,
            })
            .is_err()
    );
    assert_eq!(backend.info().unwrap().revision, 0);
    assert!(!backend.info().unwrap().dirty);
}

#[test]
fn undo_deletes_only_the_exact_created_xref() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("highlight-undo.pdf");
    let path_text = path.to_str().unwrap();
    let existing_quad = Quad::from(Rect::new(20.0, 20.0, 80.0, 40.0));
    let existing_xref = {
        let mut document = PdfDocument::new();
        let mut page = document.new_page(Size::new(300.0, 400.0)).unwrap();
        let mut annotation = page.add_highlight_annotation(existing_quad).unwrap();
        annotation.update().unwrap();
        page.update().unwrap();
        drop(annotation);
        drop(page);
        document.save(path_text).unwrap();
        let reopened = PdfDocument::open(path_text).unwrap();
        let page = reopened.load_pdf_page(0).unwrap();
        page.annotations().next().unwrap().xref().unwrap()
    };

    let mut backend = MuPdfBackend::open(path).unwrap();
    let action = backend
        .create_highlight(
            0,
            &[PageQuad {
                upper_left: PagePoint::new(120.0, 20.0),
                upper_right: PagePoint::new(180.0, 20.0),
                lower_left: PagePoint::new(120.0, 40.0),
                lower_right: PagePoint::new(180.0, 40.0),
            }],
        )
        .unwrap();
    let EditAction::CreateHighlight {
        annotation_xref: created_xref,
        ..
    } = &action
    else {
        panic!("create_highlight must return a create action");
    };
    let created_xref = *created_xref;
    assert_ne!(created_xref, existing_xref);
    assert!(backend.info().unwrap().dirty);
    assert!(
        backend
            .undo(EditAction::CreateHighlight {
                page_index: 0,
                annotation_xref: existing_xref,
            })
            .is_err()
    );

    backend.undo(action).unwrap();

    let page = backend.document.load_pdf_page(0).unwrap();
    let remaining_xrefs = page
        .annotations()
        .map(|annotation| annotation.xref().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(remaining_xrefs, vec![existing_xref]);
    assert!(backend.pending_edits.is_empty());
    assert!(!backend.info().unwrap().dirty);
}

#[test]
fn undo_rejects_non_latest_edit_and_preserves_history_order() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("undo-order.pdf");
    write_blank_pdf(&path);
    let mut backend = MuPdfBackend::open(path).unwrap();
    let first = backend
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
    let second = backend
        .create_highlight(
            0,
            &[PageQuad {
                upper_left: PagePoint::new(20.0, 60.0),
                upper_right: PagePoint::new(80.0, 60.0),
                lower_left: PagePoint::new(20.0, 80.0),
                lower_right: PagePoint::new(80.0, 80.0),
            }],
        )
        .unwrap();

    assert!(backend.undo(first.clone()).is_err());
    assert_eq!(backend.pending_edits.len(), 2);
    assert_eq!(highlight_count(&backend.document).unwrap(), 2);

    backend.undo(second).unwrap();
    backend.undo(first).unwrap();
    assert!(backend.pending_edits.is_empty());
    assert_eq!(highlight_count(&backend.document).unwrap(), 0);
    assert!(!backend.info().unwrap().dirty);
}

#[test]
#[ignore = "writes a PDF to LUNAPDF_ACCEPTANCE_OUTPUT for external inspection"]
fn exports_highlight_fixture_for_external_viewers() {
    let output = PathBuf::from(
        std::env::var_os("LUNAPDF_ACCEPTANCE_OUTPUT")
            .expect("LUNAPDF_ACCEPTANCE_OUTPUT must name the output PDF"),
    );
    // 絶対パスの宛先を要求し、明示的な受入れ実行でシェル依存の相対パスに追跡不能な
    // 成果物を残さないようにする。
    assert!(
        output.is_absolute(),
        "LUNAPDF_ACCEPTANCE_OUTPUT must be an absolute path"
    );
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("external-viewer-highlight.pdf");
    {
        let mut document = PdfDocument::new();
        let mut page = document.new_page(Size::new(400.0, 200.0)).unwrap();
        let mut shape = Shape::new(&mut page).unwrap();
        // テキストをページ端から離すことで、ビューアーのページ余白表示に依存せず注釈を
        // 識別しやすくする。
        shape
            .insert_text(
                Point::new(40.0, 100.0),
                "LunaPDF external viewer highlight",
                &TextOptions::default(),
            )
            .unwrap()
            .commit(&mut document, true)
            .unwrap();
        document.save(source.to_str().unwrap()).unwrap();
    }

    let mut backend = MuPdfBackend::open(source.clone()).unwrap();
    let text_snapshot = backend
        .text_snapshot(TextSnapshotRequest {
            page_index: 0,
            expected_revision: 0,
        })
        .unwrap()
        .unwrap();
    let first = text_snapshot.glyphs.first().unwrap().quad.bounds();
    let last = text_snapshot.glyphs.last().unwrap().quad.bounds();
    let selection = backend
        .select(
            0,
            1,
            PagePoint::new((first.0 + first.2) / 2.0, (first.1 + first.3) / 2.0),
            PagePoint::new((last.0 + last.2) / 2.0, (last.1 + last.3) / 2.0),
        )
        .unwrap();
    assert!(!selection.quads.is_empty());
    let first_action = backend.create_highlight(0, &selection.quads).unwrap();
    let EditAction::CreateHighlight {
        annotation_xref: first_xref,
        ..
    } = first_action
    else {
        panic!("create_highlight must return a create action");
    };
    let second_action = backend
        .create_highlight(0, std::slice::from_ref(&selection.quads[0]))
        .unwrap();
    let EditAction::CreateHighlight {
        annotation_xref: second_xref,
        ..
    } = second_action
    else {
        panic!("create_highlight must return a create action");
    };
    backend
        .delete_annotation(AnnotationDeleteRequest {
            id: AnnotationId {
                page_index: 0,
                xref: second_xref,
            },
            expected_revision: 2,
        })
        .unwrap();
    backend
        .update_annotation(AnnotationUpdateRequest {
            id: AnnotationId {
                page_index: 0,
                xref: first_xref,
            },
            expected_revision: 3,
            contents: Some("LunaPDF 日本語コメント\nexternal viewer check".to_owned()),
            color: Some(PdfAnnotationColor::Rgb {
                red: 0.2,
                green: 0.45,
                blue: 0.95,
            }),
        })
        .unwrap();
    assert_eq!(backend.save().unwrap(), 1);
    drop(backend);

    let output_directory = output.parent().expect("absolute paths have a parent");
    fs::create_dir_all(output_directory).unwrap();
    // create_new は上書きしないことを保証する。別プロセスが検証と最終コピーの間に
    // 存在チェックの結果を置き換えることはできない。
    let mut source_file = fs::File::open(source).unwrap();
    let mut output_file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)
        .unwrap();
    std::io::copy(&mut source_file, &mut output_file).unwrap();
    output_file.sync_all().unwrap();
}
