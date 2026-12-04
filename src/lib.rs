//! What the mdview window, the Explorer preview handler and the installer share.

pub mod document;
pub mod install;
pub mod instance;
pub mod native;
pub mod page;
pub mod render;

/// Where the page lives. wry maps the `mdview` scheme to this origin on Windows.
pub const ORIGIN: &str = "http://mdview.localhost/";

/// File name extensions treated as Markdown, without the dot.
pub const MARKDOWN_EXTENSIONS: [&str; 4] = ["md", "markdown", "mdown", "mkd"];
