//! mdview-setup: installs mdview for the current user, without administrator rights.
//!
//! The program and the preview handler are carried inside this executable. Build them
//! first: `cargo build --release && cargo build --release -p mdview-setup`.
//!
//! `mdview-setup --quiet` installs without asking or reporting.

#![windows_subsystem = "windows"]

use std::io;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use mdview::install::{self, DLL_NAME, EXE_NAME, PowerToysPreview};
use rfd::{MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};

const FILES: [(&str, &[u8]); 2] = [
    (EXE_NAME, include_bytes!("../../target/release/mdview.exe")),
    (DLL_NAME, include_bytes!("../../target/release/mdview_preview.dll")),
];

const INSTALLED: &str = "mdview is installed.\n\nIn Explorer, turn on the preview pane (Alt+P) and \
    select a Markdown file.\n\nTo remove it, use \"Installed apps\" in Windows Settings.";

/// PowerToys installed for this user re-registers its own Markdown preview at every
/// start while that preview is switched on, so the user has to switch it off first.
const POWERTOYS_HOLDS_PANE: &str = "mdview is installed, but PowerToys will take the preview pane \
    back.\n\nPowerToys' own Markdown preview is switched on, and PowerToys restores it every time \
    it starts. To use mdview in the preview pane:\n\n\
    1. Open PowerToys Settings > File Explorer add-ons.\n\
    2. Under Preview Pane, turn off Markdown.\n\
    3. Run this setup once more.\n\n\
    PowerToys Peek is separate: it always shows Markdown its own way. Press Enter in Peek to \
    open the file in your default app.";

fn main() {
    let quiet = std::env::args().any(|a| a == "--quiet");
    let version = env!("CARGO_PKG_VERSION");
    if !quiet {
        let go = MessageDialog::new()
            .set_title("mdview setup")
            .set_description(format!(
                "Install mdview {version} for your account?\n\n\
                 \u{2022} the viewer, in the Start menu and under \"Open with\"\n\
                 \u{2022} a preview of Markdown files in Explorer's preview pane\n\n\
                 Your default app for Markdown files is not changed."
            ))
            .set_buttons(MessageButtons::OkCancel)
            .show();
        if go != MessageDialogResult::Ok {
            return;
        }
    }
    // Looked at before installing, because installing replaces the entry it reads.
    let powertoys = install::powertoys_markdown_preview();
    let result = install();
    if !quiet {
        let (level, text) = match &result {
            Ok(()) if powertoys == PowerToysPreview::PerUser => {
                (MessageLevel::Warning, POWERTOYS_HOLDS_PANE.to_owned())
            }
            Ok(()) => (MessageLevel::Info, INSTALLED.to_owned()),
            Err(err) => (MessageLevel::Error, format!("mdview could not be installed.\n\n{err}")),
        };
        MessageDialog::new().set_title("mdview setup").set_level(level).set_description(text).show();
    }
    if result.is_err() {
        std::process::exit(1);
    }
}

fn install() -> io::Result<()> {
    let dir = install::install_dir()?;
    std::fs::create_dir_all(&dir)?;
    sweep(&dir);
    for (name, bytes) in FILES {
        replace(&dir.join(name), bytes)?;
    }
    install::register(&dir)
}

/// Writes a file that may be in use: a running mdview, or the preview DLL loaded in
/// Explorer's preview host. Windows lets such a file be renamed, so the old copy steps
/// aside and is deleted by a later run.
fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if path.exists() && std::fs::remove_file(path).is_err() {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
        let mut aside = path.as_os_str().to_owned();
        aside.push(format!(".old-{stamp}"));
        std::fs::rename(path, aside)?;
    }
    std::fs::write(path, bytes)
}

/// Deletes copies that earlier updates moved aside and that are free by now.
fn sweep(dir: &Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().contains(".old-") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}
