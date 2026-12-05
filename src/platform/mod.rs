use std::io;
use std::path::{Path, PathBuf};

#[cfg(any(windows, test))]
pub(crate) mod windows;

pub(crate) fn canonical_document_path(path: &Path) -> io::Result<PathBuf> {
    std::fs::canonicalize(path)
}

pub(crate) fn external_http_url(uri: &str) -> Option<&str> {
    let url = uri.trim();
    let (scheme, _) = url.split_once("://")?;
    let supported = scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https");
    (supported && !url.chars().any(char::is_control)).then_some(url)
}

pub(crate) fn open_external_url(url: &str) -> io::Result<()> {
    let url = external_http_url(url)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "HTTP(S) URL が必要です"))?;

    #[cfg(windows)]
    return windows::default_apps::shell_open(url);

    #[cfg(not(windows))]
    {
        let opener = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        let mut child = std::process::Command::new(opener).arg(url).spawn()?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }
}

#[cfg(windows)]
pub(crate) fn line_scroll_speed(percent: u16) -> f32 {
    windows::wheel::line_scroll_speed(percent)
}

#[cfg(not(windows))]
pub(crate) fn line_scroll_speed(percent: u16) -> f32 {
    let native_line_scroll_speed = eframe::egui::InputOptions::default().line_scroll_speed;
    native_line_scroll_speed * f32::from(percent) / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_document_path_normalizes_an_existing_file_after_rename() {
        let directory = tempfile::tempdir().unwrap();
        let root = canonical_document_path(directory.path()).unwrap();
        let original = root.join("original.pdf");
        let renamed = root.join("renamed.pdf");
        std::fs::create_dir(root.join("nested")).unwrap();
        std::fs::write(&original, b"pdf").unwrap();

        assert_eq!(
            canonical_document_path(&directory.path().join("nested/../original.pdf")).unwrap(),
            original
        );
        std::fs::rename(&original, &renamed).unwrap();
        assert_eq!(
            canonical_document_path(&directory.path().join("nested/../renamed.pdf")).unwrap(),
            renamed
        );
        assert_eq!(
            canonical_document_path(&original).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn external_url_opener_rejects_unsupported_schemes_and_control_characters() {
        for url in [
            "javascript:alert(1)",
            "file:///tmp/example",
            "mailto:user@example.com",
            "https://example.com/\npath",
            "http://example.com/\0path",
        ] {
            assert_eq!(
                open_external_url(url).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
        assert_eq!(
            external_http_url("  HtTpS://example.com/document.pdf#page=2  "),
            Some("HtTpS://example.com/document.pdf#page=2")
        );
    }
}
