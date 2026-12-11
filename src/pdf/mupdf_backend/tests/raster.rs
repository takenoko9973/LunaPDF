use mupdf::pdf::{PdfDocument, PdfObject};
use mupdf::{Point, Size};

use crate::pdf::print_layout::{PrintLayout, PrintableArea};
use crate::pdf::test_support::write_blank_pdf;

use super::super::tests::{tile_request, tile_request_with_spec};
use super::{
    MuPdfBackend, PageRect, PdfRotation, Rect, TileSpec, pixmap_samples_to_rgba, tile_clip,
};

#[test]
fn print_transform_keeps_nonzero_page_corners_and_contiguous_strips() {
    let bounds = PageRect {
        x0: 10.25,
        y0: 20.25,
        x1: 110.75,
        y1: 220.75,
    };
    let printable_area = crate::pdf::print_layout::PrintableArea {
        width: 800,
        height: 1_000,
    };
    let corners = [
        Point::new(bounds.x0, bounds.y0),
        Point::new(bounds.x1, bounds.y0),
        Point::new(bounds.x0, bounds.y1),
        Point::new(bounds.x1, bounds.y1),
    ];

    for rotation in [
        PdfRotation::None,
        PdfRotation::Clockwise90,
        PdfRotation::Clockwise270,
    ] {
        let (transform, pixel_bounds) =
            MuPdfBackend::print_transform(bounds, 2.0, rotation).unwrap();
        let transformed_bounds = Rect::new(bounds.x0, bounds.y0, bounds.x1, bounds.y1)
            .transform(&transform)
            .round();
        assert_eq!(transformed_bounds, pixel_bounds);
        for corner in corners {
            let transformed = corner.transform(&transform);
            let x = transformed.x.round() as i32;
            let y = transformed.y.round() as i32;
            assert!(
                (pixel_bounds.x0..=pixel_bounds.x1).contains(&x)
                    && (pixel_bounds.y0..=pixel_bounds.y1).contains(&y),
                "corner {transformed:?} escaped {pixel_bounds:?} for {rotation:?}"
            );
        }

        let layout =
            crate::pdf::print_layout::PrintLayout::fit_rotated(bounds, rotation, printable_area)
                .unwrap();
        assert!(layout.pixel_width <= printable_area.width);
        assert!(layout.pixel_height <= printable_area.height);
        let strips = layout.strips(16 * 1_024).unwrap();
        assert_eq!(strips.first().unwrap().pixel_y, 0);
        for pair in strips.windows(2) {
            assert_eq!(
                pair[0].pixel_y + pair[0].pixel_height,
                pair[1].pixel_y,
                "print strips must be adjacent for {rotation:?}"
            );
        }
        assert_eq!(
            strips.last().unwrap().pixel_y + strips.last().unwrap().pixel_height,
            layout.pixel_height
        );
    }
}

#[test]
fn print_layout_strips_match_mupdf_at_fractional_scale() {
    let bounds = PageRect {
        x0: 10.25,
        y0: 20.25,
        x1: 110.75,
        y1: 220.75,
    };
    let printable_area = PrintableArea {
        width: 3_201,
        height: 4_000,
    };
    let byte_budget = 8 * 1_024 * 1_024;
    for rotation in [
        PdfRotation::None,
        PdfRotation::Clockwise90,
        PdfRotation::Clockwise270,
    ] {
        let layout = PrintLayout::fit_rotated(bounds, rotation, printable_area).unwrap();
        assert_ne!(layout.scale.fract(), 0.0, "{rotation:?}");
        let (_, pixel_bounds) =
            MuPdfBackend::print_transform(bounds, layout.scale, rotation).unwrap();
        assert_eq!(
            (layout.pixel_width, layout.pixel_height),
            (
                pixel_bounds.x1.abs_diff(pixel_bounds.x0),
                pixel_bounds.y1.abs_diff(pixel_bounds.y0),
            ),
            "{rotation:?}"
        );

        let strips = layout.strips(byte_budget).unwrap();
        assert!(strips.len() > 1, "{rotation:?}");
        assert!(strips.last().unwrap().pixel_height < strips[0].pixel_height);
        let mut next_y = 0;
        for strip in strips {
            assert_eq!(strip.pixel_y, next_y, "{rotation:?}");
            let spec = TileSpec {
                pixel_x: 0,
                pixel_y: strip.pixel_y,
                pixel_width: layout.pixel_width,
                pixel_height: strip.pixel_height,
            };
            let clip = tile_clip(pixel_bounds, spec).unwrap();
            assert_eq!(clip.x0 - pixel_bounds.x0, spec.pixel_x as i32);
            assert_eq!(clip.y0 - pixel_bounds.y0, spec.pixel_y as i32);
            assert_eq!(clip.x1 - clip.x0, spec.pixel_width as i32);
            assert_eq!(clip.y1 - clip.y0, spec.pixel_height as i32);
            assert!(spec.pixel_width as usize * spec.pixel_height as usize * 4 <= byte_budget);
            next_y += strip.pixel_height;
        }
        assert_eq!(next_y, layout.pixel_height, "{rotation:?}");
    }
}

#[test]
fn rgb_rows_with_padding_are_converted_to_rgba() {
    let samples = [10, 20, 30, 40, 50, 60, 0, 0];

    let rgba = pixmap_samples_to_rgba(&samples, 2, 1, 8, 3).unwrap();

    assert_eq!(rgba, [10, 20, 30, 255, 40, 50, 60, 255]);
}

#[test]
fn rgba_rows_preserve_alpha_and_skip_stride_padding() {
    let samples = [10, 20, 30, 40, 99, 99, 50, 60, 70, 80, 99, 99];

    let rgba = pixmap_samples_to_rgba(&samples, 1, 2, 6, 4).unwrap();

    assert_eq!(rgba, [10, 20, 30, 40, 50, 60, 70, 80]);
}

#[test]
fn unexpected_pixmap_components_fail_explicitly() {
    let error = pixmap_samples_to_rgba(&[128], 1, 1, 1, 1).unwrap_err();

    assert!(error.to_string().contains("got 1 components"));
}

#[test]
fn invalid_page_or_scale_is_rejected_at_adapter_boundary() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("bounds.pdf");
    write_blank_pdf(&path);
    let mut backend = MuPdfBackend::open(path).unwrap();

    assert!(backend.render_tile(tile_request(1, 1.0, 0, 0)).is_err());
    assert!(backend.render_tile(tile_request(0, 0.0, 0, 0)).is_err());
    assert!(
        backend
            .render_tile(tile_request(0, 1.0, 0, 99))
            .unwrap()
            .is_none()
    );
}

#[test]
fn nonzero_pdf_boxes_render_internal_and_right_bottom_edge_tiles() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("nonzero-boxes.pdf");
    let path_text = path.to_str().unwrap();
    {
        let mut document = PdfDocument::new();
        let mut page = document.new_page(Size::new(1_400.0, 1_300.0)).unwrap();
        let mut media_box = document.new_array_with_capacity(4).unwrap();
        for coordinate in [100.0, 200.0, 1_300.0, 1_100.0] {
            media_box
                .array_push(PdfObject::new_real(coordinate).unwrap())
                .unwrap();
        }
        page.object().dict_put("MediaBox", media_box).unwrap();
        page.set_crop_box(Rect::new(100.0, 200.0, 1_300.0, 1_100.0))
            .unwrap();
        document.save(path_text).unwrap();
    }

    let mut backend = MuPdfBackend::open(path).unwrap();
    let bounds = backend.info().unwrap().page_bounds[0];
    assert_eq!((bounds.width(), bounds.height()), (1_200.0, 700.0));
    let specs = [
        TileSpec {
            pixel_x: 512,
            pixel_y: 0,
            pixel_width: 512,
            pixel_height: 512,
        },
        TileSpec {
            pixel_x: 1_024,
            pixel_y: 0,
            pixel_width: 176,
            pixel_height: 512,
        },
        TileSpec {
            pixel_x: 0,
            pixel_y: 512,
            pixel_width: 512,
            pixel_height: 188,
        },
    ];

    for spec in specs {
        let tile = backend
            .render_tile(tile_request_with_spec(0, 1.0, 1, 0, spec))
            .unwrap()
            .unwrap();
        assert_eq!(tile.spec, spec);
        assert_eq!(tile.pixels_rgba.len(), spec.rgba_bytes().unwrap());
    }
}

#[test]
fn landscape_fractional_dpi_keeps_request_and_rendered_tile_edges_identical() {
    use crate::render::tiles::TileGrid;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("landscape-fractional-dpi.pdf");
    let path_text = path.to_str().unwrap();
    {
        let mut document = PdfDocument::new();
        let mut page = document.new_page(Size::new(1_600.0, 1_100.0)).unwrap();
        let mut media_box = document.new_array_with_capacity(4).unwrap();
        for coordinate in [100.25, 200.5, 893.951, 795.776] {
            media_box
                .array_push(PdfObject::new_real(coordinate).unwrap())
                .unwrap();
        }
        page.object().dict_put("MediaBox", media_box).unwrap();
        page.set_crop_box(Rect::new(100.25, 200.5, 893.951, 795.776))
            .unwrap();
        document.save(path_text).unwrap();
    }

    let mut backend = MuPdfBackend::open(path).unwrap();
    let bounds = backend.info().unwrap().page_bounds[0];
    for scale in [0.942_420_66, 0.9375, 1.125, 1.5] {
        let grid = TileGrid::new(bounds, scale).unwrap();
        let specs = grid
            .specs_in_pixel_rect(0, 0, grid.pixel_width(), grid.pixel_height())
            .unwrap();

        for spec in specs {
            let tile = backend
                .render_tile(tile_request_with_spec(0, scale, 1, 0, spec))
                .unwrap()
                .unwrap();
            assert_eq!(tile.spec, spec);
            assert_eq!(tile.page_pixel_width, grid.pixel_width());
            assert_eq!(tile.page_pixel_height, grid.pixel_height());
        }
    }
}
