//! Markdown to HTML, configured to match what GitHub renders.

use std::path::Path;

use comrak::Options;

pub fn to_html(markdown: &str) -> String {
    comrak::markdown_to_html(markdown, &options())
}

/// The Markdown dialect and HTML output, set to match GitHub.
pub fn options() -> Options<'static> {
    let mut options = Options::default();

    let ext = &mut options.extension;
    ext.strikethrough = true;
    ext.table = true;
    ext.autolink = true;
    ext.tasklist = true;
    ext.footnotes = true;
    ext.alerts = true;
    ext.shortcodes = true;
    ext.math_dollars = true;
    ext.math_code = true;
    ext.header_id_prefix = Some(String::new());
    ext.front_matter_delimiter = Some("---".into());

    let render = &mut options.render;
    // Raw HTML is passed through as on GitHub. It cannot run script: the page's
    // content security policy only admits the app's own nonce-tagged script.
    render.r#unsafe = true;
    render.github_pre_lang = true;
    render.gfm_quirks = true;
    render.tasklist_classes = true;
    // Elements carry their source lines, so the page can be scrolled to where the native
    // first paint was being read (see `native`).
    render.sourcepos = true;

    options
}

/// Reads a text file as UTF-8, accepting the UTF-16 files older Windows tools write.
pub fn read(path: &Path) -> std::io::Result<String> {
    let bytes = std::fs::read(path)?;
    Ok(match bytes.as_slice() {
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes),
        _ => String::from_utf8_lossy(&bytes).into_owned(),
    })
}

fn utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16) -> String {
    let units = bytes.chunks_exact(2).map(|c| unit([c[0], c[1]]));
    char::decode_utf16(units)
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::to_html;

    #[test]
    fn github_extensions() {
        let html = to_html(
            "# Title\n\n- [x] done\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n~~gone~~ :tada:\n\n\
             > [!NOTE]\n> hi\n\n$x^2$\n\n```mermaid\ngraph TD; A-->B\n```\n",
        );
        assert!(html.contains("id=\"title\""), "{html}");
        assert!(html.contains("type=\"checkbox\""), "{html}");
        assert!(html.contains("<table data-sourcepos=\"5:1-"), "{html}");
        assert!(html.contains(">gone</del>"), "{html}");
        assert!(html.contains('🎉'), "{html}");
        assert!(html.contains("markdown-alert-note"), "{html}");
        assert!(html.contains("data-math-style=\"inline\""), "{html}");
        assert!(html.contains("lang=\"mermaid\""), "{html}");
    }
}
