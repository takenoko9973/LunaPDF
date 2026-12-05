use std::path::Path;

use mupdf::Size;
use mupdf::pdf::PdfDocument;

pub(crate) fn write_blank_pdf(path: &Path) {
    let path_text = path.to_str().unwrap();
    let mut document = PdfDocument::new();
    let _page = document.new_page(Size::new(300.0, 400.0)).unwrap();
    document.save(path_text).unwrap();
}
