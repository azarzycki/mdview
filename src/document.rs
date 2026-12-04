//! Answers the page's requests: the rendered document, its source, and local images.

use std::path::{Path, PathBuf};

use crate::{page, render};

/// What a window shows when it has no file.
pub const WELCOME: &str = include_str!("../assets/welcome.md");

/// A response to the page: status, content type, body.
pub type Reply = (u16, &'static str, Vec<u8>);

/// `/` is the document, `/raw` its Markdown source for the editor, `/f/<path>` a local
/// image it refers to. `editable` adds the switch to edit mode to the page.
pub fn serve(file: Option<&Path>, request_path: &str, editable: bool) -> Reply {
    if request_path == "/" {
        let body = match file {
            Some(file) => match render::read(file) {
                Ok(text) => render::to_html(&text),
                Err(err) => render::to_html(&format!(
                    "> [!CAUTION]\n> Cannot read `{}`: {err}",
                    file.display()
                )),
            },
            None => render::to_html(WELCOME),
        };
        let dir = file.and_then(Path::parent);
        let html = page::build(&body, dir, editable && file.is_some());
        return (200, "text/html; charset=utf-8", html.into_bytes());
    }
    if request_path == "/raw" {
        if let Some(text) = file.and_then(|f| render::read(f).ok()) {
            return (200, "text/plain; charset=utf-8", text.into_bytes());
        }
    } else if let Some(encoded) = request_path.strip_prefix("/f/") {
        let file = local_path(encoded);
        if let Some(mime) = media_type(&file) {
            if let Ok(bytes) = std::fs::read(&file) {
                return (200, mime, bytes);
            }
        }
    }
    (404, "text/plain", Vec::new())
}

/// The file a `/f/<path>` address names.
pub fn local_path(encoded: &str) -> PathBuf {
    PathBuf::from(page::percent_decode(encoded).replace('/', "\\"))
}

/// Only images and media are served from disk; a document cannot pull in anything else.
fn media_type(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        _ => return None,
    })
}
