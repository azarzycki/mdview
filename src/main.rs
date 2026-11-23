//! mdview: a fast, small Markdown viewer for Windows.
//!
//! Markdown is parsed here with comrak (GitHub Flavored Markdown) and shown in the system
//! WebView2. Diagrams, math and syntax colouring are not compiled in: the page fetches
//! those renderers from a CDN the first time a document needs them (see `assets/app.js`).

#![windows_subsystem = "windows"]

mod page;
mod render;

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::{Theme, WindowBuilder};
use wry::http::{Request, Response};
use wry::{DragDropEvent, NewWindowResponse, WebContext, WebViewBuilder};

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
}

type Current = Arc<Mutex<Option<PathBuf>>>;

fn main() {
    let start = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .map(|p| std::path::absolute(&p).unwrap_or(p));
    let current: Current = Arc::new(Mutex::new(start));

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let window = WindowBuilder::new()
        .with_title(title(current.lock().unwrap().as_deref()))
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

    let for_protocol = current.clone();
    let for_ipc = event_loop.create_proxy();
    let for_drop = event_loop.create_proxy();
    let webview = WebViewBuilder::new_with_web_context(&mut context)
        .with_background_color(background)
        .with_custom_protocol("mdview".into(), move |_, request| {
            serve(&for_protocol, &request)
        })
        .with_ipc_handler(move |request| {
            let message = request.body();
            let event = match message.strip_prefix("open:") {
                Some(url) => UserEvent::Link(url.to_owned()),
                None if message == "pick" => UserEvent::Pick,
                None => return,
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

    watch(current.clone(), event_loop.create_proxy());

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => *control_flow = ControlFlow::Exit,
            Event::UserEvent(UserEvent::Open(path)) => show(&window, &webview, &current, path),
            Event::UserEvent(UserEvent::Changed) => {
                let path = current.lock().unwrap().clone();
                if let Some(text) = path.and_then(|p| render::read(&p).ok()) {
                    let html = render::to_html(&text);
                    let _ = webview
                        .evaluate_script(&format!("mdviewUpdate({})", page::js_string(&html)));
                }
            }
            Event::UserEvent(UserEvent::Pick) => {
                let picked = rfd::FileDialog::new()
                    .set_parent(&window)
                    .add_filter("Markdown", &MARKDOWN_EXTENSIONS)
                    .add_filter("All files", &["*"])
                    .pick_file();
                if let Some(path) = picked {
                    show(&window, &webview, &current, path);
                }
            }
            Event::UserEvent(UserEvent::Link(url)) => {
                if let Some(path) = open_link(&url) {
                    show(&window, &webview, &current, path);
                }
            }
            _ => {}
        }
    });
}

/// Switches the window to another file. The page is reloaded; `serve` renders the new file.
fn show(
    window: &tao::window::Window,
    webview: &wry::WebView,
    current: &Current,
    path: PathBuf,
) {
    window.set_title(&title(Some(&path)));
    *current.lock().unwrap() = Some(path);
    let _ = webview.load_url(ORIGIN);
}

fn title(path: Option<&Path>) -> String {
    match path.and_then(Path::file_name) {
        Some(name) => format!("{} - mdview", name.to_string_lossy()),
        None => "mdview".into(),
    }
}

/// Answers requests from the page: `/` is the document, `/f/<path>` a local image it refers to.
fn serve(current: &Current, request: &Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
    let path = request.uri().path();
    if path == "/" {
        let file = current.lock().unwrap().clone();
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
    if let Some(encoded) = path.strip_prefix("/f/") {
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
fn watch(current: Current, proxy: tao::event_loop::EventLoopProxy<UserEvent>) {
    std::thread::spawn(move || {
        let stamp = |p: &Path| -> Option<(SystemTime, u64)> {
            let meta = std::fs::metadata(p).ok()?;
            Some((meta.modified().ok()?, meta.len()))
        };
        let mut seen: Option<(PathBuf, Option<(SystemTime, u64)>)> = None;
        loop {
            std::thread::sleep(Duration::from_millis(300));
            let Some(path) = current.lock().unwrap().clone() else {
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
