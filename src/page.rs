//! The HTML page that wraps a rendered document, and the string encodings it needs.

use std::collections::hash_map::RandomState;
use std::fmt::Write;
use std::hash::{BuildHasher, Hasher};
use std::path::Path;

/// Builds the full page. `dir` is the document's folder, so relative images resolve.
/// `editable` adds the switch to edit mode.
pub fn build(body: &str, dir: Option<&Path>, editable: bool) -> String {
    let nonce = nonce();
    let css = concat!(
        include_str!("../assets/github-markdown.css"),
        include_str!("../assets/app.css")
    );
    let js = include_str!("../assets/app.js");

    let mut html = String::with_capacity(body.len() + css.len() + js.len() + 1024);
    html.push_str("<!doctype html><html><head><meta charset=\"utf-8\">");
    // Scripts: only the one below (by nonce) and what it loads itself. Raw HTML inside
    // a document therefore cannot execute anything, submit forms or embed frames.
    let _ = write!(
        html,
        "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; \
         script-src 'nonce-{nonce}' 'strict-dynamic'; \
         style-src 'unsafe-inline' https://cdn.jsdelivr.net; \
         font-src https://cdn.jsdelivr.net data:; \
         img-src 'self' https: http: data:; media-src 'self' https: http:; \
         connect-src 'self' https://cdn.jsdelivr.net; base-uri 'self'; form-action 'none'\">"
    );
    if let Some(dir) = dir {
        let dir = dir.to_string_lossy().replace('\\', "/");
        let _ = write!(html, "<base href=\"/f/{}/\">", percent_encode(dir.trim_end_matches('/')));
    }
    html.push_str("<style>");
    html.push_str(css);
    html.push_str("</style></head><body><article id=\"content\" class=\"markdown-body\">");
    html.push_str(body);
    html.push_str("</article>");
    // Editing needs a file to save to; the editor itself is loaded by the page on demand.
    if editable {
        html.push_str("<div id=\"editor\"></div><button id=\"toggle\" type=\"button\" title=\"Ctrl+E\">Edit</button>");
    }
    let _ = write!(html, "<script nonce=\"{nonce}\">");
    html.push_str(js);
    html.push_str("</script></body></html>");
    html
}

/// An unguessable token for the content security policy, from the OS-seeded hasher keys.
fn nonce() -> String {
    let a = RandomState::new().build_hasher().finish();
    let b = RandomState::new().build_hasher().finish();
    format!("{a:016x}{b:016x}")
}

/// A JavaScript string literal holding `text`.
pub fn js_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 16 + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Encodes a path for use in a URL, keeping `/` and the drive colon readable.
pub fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for &b in text.as_bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/:".contains(&b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

pub fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        match (bytes[i], bytes.get(i + 1).copied().and_then(hex), bytes.get(i + 2).copied().and_then(hex)) {
            (b'%', Some(hi), Some(lo)) => {
                out.push((hi * 16 + lo) as u8);
                i += 3;
            }
            (b, _, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_round_trip() {
        let path = "C:/Users/a b/Désktop/100%#1";
        let encoded = percent_encode(path);
        assert_eq!(encoded, "C:/Users/a%20b/D%C3%A9sktop/100%25%231");
        assert_eq!(percent_decode(&encoded), path);
    }

    #[test]
    fn js_string_escapes() {
        assert_eq!(js_string("a\"b\\c\n</script>\u{2028}"), "\"a\\\"b\\\\c\\n</script>\\u2028\"");
    }

    #[test]
    fn nonces_differ() {
        assert_ne!(nonce(), nonce());
    }
}
