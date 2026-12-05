use mupdf::shape::{Shape, TextOptions};
use mupdf::{DestinationKind, Point, Rect, Size, document::Location, link::LinkDestination};

use crate::domain::document::ThumbnailRequest;

use super::{
    MuPdfBackend, Outline, PageLinkTarget, PagePoint, PdfDestination, PdfDocument, PdfObject,
    TextSnapshotRequest,
};

#[test]
fn text_snapshot_extracts_only_http_urls_and_in_range_internal_links() {
    use mupdf::pdf::{LinkAction, PdfAction, PdfLink};

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("links.pdf");
    let mut document = PdfDocument::new();
    let mut page = document.new_page(Size::new(300.0, 200.0)).unwrap();
    document.new_page(Size::new(300.0, 200.0)).unwrap();

    let http = "http://example.com/index";
    let https = " HtTpS://example.com/document.pdf#page=2 ";
    let actions = [
        LinkAction::Action(PdfAction::Uri(http.to_owned())),
        LinkAction::Action(PdfAction::Uri(https.to_owned())),
        LinkAction::Dest(PdfDestination::Page {
            page: 1,
            kind: DestinationKind::Fit,
        }),
        LinkAction::Action(PdfAction::Uri("javascript:alert(1)".to_owned())),
        LinkAction::Action(PdfAction::Uri("file:///tmp/example.pdf".to_owned())),
        LinkAction::Action(PdfAction::Uri("mailto:user@example.com".to_owned())),
        LinkAction::Action(PdfAction::Uri("https://example.com/\nbad".to_owned())),
        LinkAction::Dest(PdfDestination::Page {
            page: 0,
            kind: DestinationKind::Fit,
        }),
    ];
    let links = actions
        .into_iter()
        .enumerate()
        .map(|(index, action)| {
            let top = 10.0 + index as f32 * 20.0;
            PdfLink {
                bounds: Rect::new(10.0, top, 130.0, top + 10.0),
                action,
            }
        })
        .collect::<Vec<_>>();
    page.add_links(&mut document, &links).unwrap();
    // 正常な宛先を作ってから範囲外のページ番号に置き換える。
    let mut invalid_destination = page
        .link_annotations()
        .unwrap()
        .last()
        .unwrap()
        .unwrap()
        .into_inner()
        .get_dict("Dest")
        .unwrap()
        .unwrap();
    invalid_destination
        .array_put(0, PdfObject::new_int(99).unwrap())
        .unwrap();
    document.save(path.to_str().unwrap()).unwrap();

    let snapshot = MuPdfBackend::open(path)
        .unwrap()
        .text_snapshot(TextSnapshotRequest {
            page_index: 0,
            expected_revision: 0,
        })
        .unwrap()
        .unwrap();

    assert_eq!(snapshot.links.len(), 3);
    for (index, target) in [
        PageLinkTarget::ExternalUrl(http.to_owned()),
        PageLinkTarget::ExternalUrl(https.trim().to_owned()),
        PageLinkTarget::InternalPage { page_index: 1 },
    ]
    .into_iter()
    .enumerate()
    {
        let top = 10.0 + index as f32 * 20.0;
        let link = snapshot.link_at(PagePoint::new(70.0, top + 5.0)).unwrap();
        assert_eq!(link.target, target);
        assert_eq!(link.quad.bounds(), (10.0, top, 130.0, top + 10.0));
    }
}

#[test]
fn confirmed_selection_quads_match_preview_geometry() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("selection-range.pdf");
    let path_text = path.to_str().unwrap();
    {
        let mut document = PdfDocument::new();
        let mut page = document.new_page(Size::new(400.0, 200.0)).unwrap();
        let mut shape = Shape::new(&mut page).unwrap();
        shape
            .insert_text(Point::new(40.0, 100.0), "ABCDE", &TextOptions::default())
            .unwrap()
            .commit(&mut document, true)
            .unwrap();
        document.save(path_text).unwrap();
    }

    let backend = MuPdfBackend::open(path).unwrap();
    let snapshot = backend
        .text_snapshot(TextSnapshotRequest {
            page_index: 0,
            expected_revision: 0,
        })
        .unwrap()
        .unwrap();
    let first = snapshot.glyphs.first().unwrap().quad.bounds();
    let last = snapshot.glyphs.last().unwrap().quad.bounds();
    let start = PagePoint::new((first.0 + first.2) / 2.0, (first.1 + first.3) / 2.0);
    let end = PagePoint::new((last.0 + last.2) / 2.0, (last.1 + last.3) / 2.0);
    let selection = backend.select(0, 1, start, end).unwrap();

    assert_eq!(selection.text, "ABCDE");
    assert_eq!(selection.display_quads.len(), 1);
    assert_eq!(
        selection.display_quads[0].upper_left,
        snapshot.glyphs[0].quad.upper_left
    );
    assert_eq!(
        selection.display_quads[0].lower_right,
        snapshot.glyphs[4].quad.lower_right
    );
    assert_eq!(selection.quads, selection.display_quads);
}

#[test]
fn outline_search_and_thumbnail_return_owned_phase_three_snapshots() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("phase-three.pdf");
    let path_text = path.to_str().unwrap();
    {
        let mut document = PdfDocument::new();
        let mut first_page = document.new_page(Size::new(400.0, 600.0)).unwrap();
        let mut shape = Shape::new(&mut first_page).unwrap();
        shape
            .insert_text(
                Point::new(50.0, 100.0),
                "Needle in the first page and another Needle",
                &TextOptions::default(),
            )
            .unwrap()
            .commit(&mut document, true)
            .unwrap();
        let _second_page = document.new_page(Size::new(600.0, 400.0)).unwrap();
        document
            .set_outlines(&[Outline {
                title: "Second page".to_owned(),
                uri: None,
                dest: Some(LinkDestination {
                    loc: Location {
                        chapter: 0,
                        page_in_chapter: 1,
                        page_number: 1,
                    },
                    kind: DestinationKind::Fit,
                }),
                down: vec![Outline {
                    title: "External entry".to_owned(),
                    uri: Some("https://example.invalid".to_owned()),
                    dest: None,
                    down: Vec::new(),
                }],
            }])
            .unwrap();
        document.save(path_text).unwrap();
    }

    let mut backend = MuPdfBackend::open(path).unwrap();
    let outline = backend.load_outline().unwrap();
    let text_snapshot = backend
        .text_snapshot(TextSnapshotRequest {
            page_index: 0,
            expected_revision: 0,
        })
        .unwrap()
        .unwrap();
    let search = backend.search_page(0, "needle", 7).unwrap();
    let thumbnail = backend
        .render_thumbnail(ThumbnailRequest {
            page_index: 1,
            max_pixel_width: 160,
            max_pixel_height: 220,
            generation: 9,
            expected_revision: 0,
        })
        .unwrap()
        .unwrap();

    assert_eq!(outline[0].page_index, Some(1));
    assert_eq!(outline[0].children[0].page_index, None);
    let extracted = text_snapshot
        .glyphs
        .iter()
        .map(|glyph| glyph.character)
        .collect::<String>();
    assert!(extracted.contains("Needle in the first page and another Needle"));
    let first = text_snapshot.glyphs.first().unwrap().quad.bounds();
    let last = text_snapshot.glyphs.last().unwrap().quad.bounds();
    let selection = backend
        .select(
            0,
            11,
            PagePoint::new((first.0 + first.2) / 2.0, (first.1 + first.3) / 2.0),
            PagePoint::new((last.0 + last.2) / 2.0, (last.1 + last.3) / 2.0),
        )
        .unwrap();
    assert!(
        selection
            .text
            .contains("Needle in the first page and another Needle")
    );
    assert!(!selection.quads.is_empty());
    assert_eq!(search.generation, 7);
    assert_eq!(search.matches.len(), 2);
    assert!(search.matches.iter().all(|hit| !hit.quads.is_empty()));
    assert_eq!(thumbnail.generation, 9);
    assert!(thumbnail.pixel_width <= 160);
    assert!(thumbnail.pixel_height <= 220);
    assert_eq!(
        thumbnail.pixels_rgba.len(),
        thumbnail.pixel_width as usize * thumbnail.pixel_height as usize * 4
    );
}
