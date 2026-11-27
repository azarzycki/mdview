//! mdview: a fast, small Markdown viewer for Windows.
//!
//! Markdown is parsed here with comrak (GitHub Flavored Markdown) and shown in the system
//! WebView2. Diagrams, math, syntax colouring and the editor are not compiled in: the page
//! fetches them from a CDN the first time they are needed (see `assets/app.js`).

#![windows_subsystem = "windows"]

mod page;
mod render;

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use rfd::{MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::{Theme, Window, WindowBuilder};
use wry::http::{Request, Response};
use wry::{DragDropEvent, NewWindowResponse, WebContext, WebView, WebViewBuilder};

/// Where the page lives. wry maps the `mdview` scheme to this origin on Windows.
const ORIGIN: &str = "http://mdview.localhost/";
const MARKDOWN_EXTENSIONS: [&str; 5] = ["md", "markdown", "mdown", "mkd", "txt"];

enum UserEvent {
    /// Show this file.
    Open(PathBuf),
    /// The file being shown changed on disk.
    Changed,
    /// Ask for a file with the system dialog.
    Pick,
    /// A link was clicked in the page.
    Link(String),
    /// The editor holds unsaved text (`Some`), or no longer does (`None`).
    Draft(Option<String>),
    /// Write the editor's text to the file.
    Save(String),
    /// Render the editor's text in the view without saving it.
    Preview(String),
}

#[derive(Default)]
struct State {
    /// The file being shown.
    path: Option<PathBuf>,
    /// Unsaved text from the editor, kept here so it can be saved when the window closes.
    draft: Option<String>,
}

type Shared = Arc<Mutex<State>>;

fn main() {
    let start = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .map(|p| std::path::absolute(&p).unwrap_or(p));
    let state: Shared = Arc::new(Mutex::new(State { path: start, draft: None }));

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let window = WindowBuilder::new()
        .with_title(title(&state.lock().unwrap()))
        .with_inner_size(LogicalSize::new(1040.0, 860.0))
        .build(&event_loop)
        .expect("window");
    let background = match window.theme() {
        Theme::Dark => (13, 17, 23, 255),
        _ => (255, 255, 255, 255),
    };

    let data_dir = std::env::var_os("LOCALAPPDATA")
        .map(|d| PathBuf::from(d).join("mdview"))
        .unwrap_or_else(std::env::temp_dir);
    let mut context = WebContext::new(Some(data_dir));

    let for_protocol = state.clone();
    let for_ipc = event_loop.create_proxy();
    let for_drop = event_loop.create_proxy();
    let webview = WebViewBuilder::new_with_web_context(&mut context)
        .with_background_color(background)
        .with_custom_protocol("mdview".into(), move |_, request| {
            serve(&for_protocol, &request)
        })
        .with_ipc_handler(move |request| {
            let message = request.body();
            let event = match message.split_once(':') {
                Some(("open", url)) => UserEvent::Link(url.to_owned()),
                Some(("draft", text)) => UserEvent::Draft(Some(text.to_owned())),
                Some(("save", text)) => UserEvent::Save(text.to_owned()),
                Some(("preview", text)) => UserEvent::Preview(text.to_owned()),
                _ if message == "pick" => UserEvent::Pick,
                _ if message == "clean" => UserEvent::Draft(None),
                _ => return,
            };
            let _ = for_ipc.send_event(event);
        })
        .with_drag_drop_handler(move |event| {
            if let DragDropEvent::Drop { paths, .. } = event {
                if let Some(path) = paths.into_iter().next() {
                    let _ = for_drop.send_event(UserEvent::Open(path));
                }
            }
            true
        })
        // The page never navigates: links are handled in `open_link`.
        .with_navigation_handler(|url| url == ORIGIN)
        .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
        .with_url("mdview://localhost/")
        .build(&window)
        .expect("WebView2 runtime");

    watch(state.clone(), event_loop.create_proxy());

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                if settle_draft(&window, &state) {
                    *control_flow = ControlFlow::Exit;
                }
            }
            Event::UserEvent(UserEvent::Open(path)) => show(&window, &webview, &state, path),
            Event::UserEvent(UserEvent::Changed) => {
                let state = state.lock().unwrap();
                // Unsaved edits win over a change on disk until they are saved or dropped.
                if state.draft.is_none() {
                    if let Some(text) = state.path.as_deref().and_then(|p| render::read(p).ok()) {
                        update_view(&webview, &text);
                    }
                }
            }
            Event::UserEvent(UserEvent::Pick) => {
                let picked = rfd::FileDialog::new()
                    .set_parent(&window)
                    .add_filter("Markdown", &MARKDOWN_EXTENSIONS)
                    .add_filter("All files", &["*"])
                    .pick_file();
                if let Some(path) = picked {
                    show(&window, &webview, &state, path);
                }
            }
            Event::UserEvent(UserEvent::Link(url)) => {
                if let Some(path) = open_link(&url) {
                    show(&window, &webview, &state, path);
                }
            }
            Event::UserEvent(UserEvent::Draft(draft)) => {
                let mut state = state.lock().unwrap();
                state.draft = draft;
                window.set_title(&title(&state));
            }
            Event::UserEvent(UserEvent::Save(text)) => {
                let saved = match save(&state, &text) {
                    Ok(()) => true,
                    Err(err) => {
                        alert(&window, &format!("The file could not be saved.\n\n{err}"));
                        false
                    }
                };
                window.set_title(&title(&state.lock().unwrap()));
                let _ = webview.evaluate_script(&format!("mdviewSaved({saved})"));
            }
            Event::UserEvent(UserEvent::Preview(text)) => update_view(&webview, &text),
            _ => {}
        }
    });
}

/// Switches the window to another file. The page is reloaded; `serve` renders the new file.
fn show(window: &Window, webview: &WebView, state: &Shared, path: PathBuf) {
    if !settle_draft(window, state) {
        return;
    }
    let mut state = state.lock().unwrap();
    state.path = Some(path);
    state.draft = None;
    window.set_title(&title(&state));
    let _ = webview.load_url(ORIGIN);
}

fn update_view(webview: &WebView, markdown: &str) {
    let html = render::to_html(markdown);
    let _ = webview.evaluate_script(&format!("mdviewUpdate({})", page::js_string(&html)));
}

/// Before the document goes away: offers to save unsaved edits.
/// Returns false when the user cancels, or when saving failed.
fn settle_draft(window: &Window, state: &Shared) -> bool {
    let (draft, name) = {
        let state = state.lock().unwrap();
        (state.draft.clone(), file_name(&state))
    };
    let Some(draft) = draft else { return true };
    let answer = MessageDialog::new()
        .set_parent(window)
        .set_level(MessageLevel::Warning)
        .set_title("mdview")
        .set_description(format!("Save changes to {name}?"))
        .set_buttons(MessageButtons::YesNoCancel)
        .show();
    match answer {
        MessageDialogResult::Yes => match save(state, &draft) {
            Ok(()) => true,
            Err(err) => {
                alert(window, &format!("The file could not be saved.\n\n{err}"));
                false
            }
        },
        MessageDialogResult::No => {
            state.lock().unwrap().draft = None;
            true
        }
        _ => false,
    }
}

fn alert(window: &Window, text: &str) {
    MessageDialog::new()
        .set_parent(window)
        .set_level(MessageLevel::Error)
        .set_title("mdview")
        .set_description(text)
        .show();
}

/// Writes the editor's text to the shown file, keeping the file's line endings and
/// byte order mark, and forgets the draft.
fn save(state: &Shared, text: &str) -> std::io::Result<()> {
    let mut state = state.lock().unwrap();
    let path = state.path.clone().ok_or(std::io::ErrorKind::NotFound)?;
    let old = std::fs::read(&path).unwrap_or_default();
    let mut text = text.replace("\r\n", "\n");
    if old.windows(2).any(|w| w == b"\r\n") {
        text = text.replace('\n', "\r\n");
    }
    let mut bytes = Vec::with_capacity(text.len() + 3);
    if old.starts_with(&[0xEF, 0xBB, 0xBF]) {
        bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    }
    bytes.extend_from_slice(text.as_bytes());
    std::fs::write(&path, bytes)?;
    state.draft = None;
    Ok(())
}

fn file_name(state: &State) -> String {
    state
        .path
        .as_deref()
        .and_then(Path::file_name)
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn title(state: &State) -> String {
    let name = file_name(state);
    match (name.is_empty(), state.draft.is_some()) {
        (true, _) => "mdview".into(),
        (false, false) => format!("{name} - mdview"),
        (false, true) => format!("\u{25CF} {name} - mdview"),
    }
}

/// Answers requests from the page: `/` is the document, `/raw` its Markdown source for
/// the editor, `/f/<path>` a local image it refers to.
fn serve(state: &Shared, request: &Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
    let path = request.uri().path();
    let file = state.lock().unwrap().path.clone();
    if path == "/" {
        let body = match &file {
            Some(file) => match render::read(file) {
                Ok(text) => render::to_html(&text),
                Err(err) => render::to_html(&format!(
                    "> [!CAUTION]\n> Cannot read `{}`: {err}",
                    file.display()
                )),
            },
            None => render::to_html(include_str!("../assets/welcome.md")),
        };
        let dir = file.as_deref().and_then(Path::parent);
        return respond(200, "text/html; charset=utf-8", page::build(&body, dir).into_bytes());
    }
    if path == "/raw" {
        if let Some(text) = file.and_then(|f| render::read(&f).ok()) {
            return respond(200, "text/plain; charset=utf-8", text.into_bytes());
        }
    } else if let Some(encoded) = path.strip_prefix("/f/") {
        let file = PathBuf::from(page::percent_decode(encoded).replace('/', "\\"));
        if let Some(mime) = media_type(&file) {
            if let Ok(bytes) = std::fs::read(&file) {
                return respond(200, mime, bytes);
            }
        }
    }
    respond(404, "text/plain", Vec::new())
}

fn respond(status: u16, mime: &str, body: Vec<u8>) -> Response<Cow<'static, [u8]>> {
    Response::builder()
        .status(status)
        .header("Content-Type", mime)
        .header("Cache-Control", "no-store")
        .body(Cow::Owned(body))
        .unwrap()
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

/// A clicked link: web addresses go to the default browser, links to other Markdown
/// files are returned so they open here. Anything else is ignored.
fn open_link(url: &str) -> Option<PathBuf> {
    if let Some(local) = url.strip_prefix(ORIGIN).and_then(|p| p.strip_prefix("f/")) {
        let local = local.split(['#', '?']).next().unwrap_or(local);
        let path = PathBuf::from(page::percent_decode(local).replace('/', "\\"));
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        return (MARKDOWN_EXTENSIONS.contains(&ext.as_str()) && path.is_file()).then_some(path);
    }
    if ["http://", "https://", "mailto:"].iter().any(|s| url.starts_with(s)) {
        let _ = std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", url])
            .spawn();
    }
    None
}

/// Polls the shown file's timestamp and size; cheap, and it survives editors that save
/// by replacing the file.
fn watch(state: Shared, proxy: tao::event_loop::EventLoopProxy<UserEvent>) {
    std::thread::spawn(move || {
        let stamp = |p: &Path| -> Option<(SystemTime, u64)> {
            let meta = std::fs::metadata(p).ok()?;
            Some((meta.modified().ok()?, meta.len()))
        };
        let mut seen: Option<(PathBuf, Option<(SystemTime, u64)>)> = None;
        loop {
            std::thread::sleep(Duration::from_millis(300));
            let Some(path) = state.lock().unwrap().path.clone() else {
                continue;
            };
            let now = stamp(&path);
            match &seen {
                Some((p, old)) if *p == path => {
                    if *old != now && now.is_some() && proxy.send_event(UserEvent::Changed).is_err()
                    {
                        return;
                    }
                }
                _ => {}
            }
            seen = Some((path, now));
        }
    });
}
