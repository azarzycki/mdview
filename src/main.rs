//! mdview: a fast, small Markdown viewer for Windows.
//!
//! Markdown is parsed here with comrak (GitHub Flavored Markdown). A window shows it at once,
//! drawn natively (see `native`), while the system WebView2 loads the same document as a
//! page behind the picture. The page takes over when the document needs it: diagrams, math,
//! syntax colouring and the editor are not compiled in, the page fetches them from a CDN the
//! first time they are needed (see `assets/app.js`).
//!
//! Each window runs on a thread of its own, so that nothing one window does (starting its
//! web view above all) holds up another. The main thread only hands out the work.

#![windows_subsystem = "windows"]

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use mdview::instance::{self, Requests};
use mdview::native::{Signal, Want};
use mdview::{MARKDOWN_EXTENSIONS, ORIGIN, document, install, native, page, render};
use rfd::{MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};
use tao::dpi::LogicalSize;
use tao::event::{Event, StartCause, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget};
use tao::platform::run_return::EventLoopExtRunReturn;
use tao::platform::windows::{EventLoopBuilderExtWindows, WindowExtWindows};
use tao::window::{Theme, Window, WindowBuilder};
use wry::http::{Request, Response};
use wry::{DragDropEvent, NewWindowResponse, WebContext, WebView, WebViewBuilder};

/// A file to show (or none: the welcome page), for the launch that began at `began`.
struct Open {
    path: Option<PathBuf>,
    began: u128,
    /// `cold`: the launch started this process. `warm`: it was handed to it.
    kind: &'static str,
}

/// What a window's thread is told.
enum Tell {
    /// To the spare window: show this.
    Show(Open),
    Act(Action),
    /// From the native picture.
    Signal(Signal),
    Quit,
}

/// What the main thread is told.
enum Report {
    /// A later launch of mdview handed over its request (see `instance`).
    Request(String),
    /// A window's web view is running.
    Ready(u32),
    /// A window's page has painted.
    Painted,
    /// A window was closed by the user: hidden, and fit to be the spare.
    Closed(u32),
    /// Time to prepare a hidden window for the next file.
    Spare,
}

enum Action {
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
    /// Load number so-and-so of the page has drawn its content; the text is its own timing.
    Painted(u32, String),
    /// The page of that load stands where the picture was being read, and is on screen.
    Anchored(u32),
}

#[derive(Default)]
struct State {
    /// The file being shown.
    path: Option<PathBuf>,
    /// Unsaved text from the editor, kept here so it can be saved when the window closes.
    draft: Option<String>,
    /// A hidden window waiting for a file: it shows an empty page.
    spare: bool,
    /// Timing of the launch being shown: when it began, and its line so far.
    timing: Option<(u128, String)>,
}

type Shared = Arc<Mutex<State>>;

/// How long the process stays, with its spare window, after the last window closes.
const STAY_WARM: Duration = Duration::from_secs(120);
/// How long after a page has painted the spare window is prepared.
const SPARE_AFTER: Duration = Duration::from_millis(1500);
/// How long a page that is needed may take to load before the picture gives way anyway.
const PATIENCE: Duration = Duration::from_secs(20);

fn main() {
    let began = now_ms();
    if std::env::args().nth(1).as_deref() == Some("--uninstall") {
        return uninstall(std::env::args().any(|a| a == "--quiet"));
    }
    let data_dir = std::env::var_os("LOCALAPPDATA")
        .map(|d| PathBuf::from(d).join("mdview"))
        .unwrap_or_else(std::env::temp_dir);
    let mut args = std::env::args_os().skip(1).peekable();
    let timing = args.next_if(|a| a == "--timing").is_some();
    start_timing(&data_dir, timing);
    let start = args
        .next()
        .map(PathBuf::from)
        .map(|p| std::path::absolute(&p).unwrap_or(p));

    // Either become the process that shows windows, or hand the file to the one that is.
    let request = format!(
        "open\t{began}\t{}",
        start.as_deref().map(|p| p.to_string_lossy()).unwrap_or_default()
    );
    let mut listener = None;
    for _ in 0..3 {
        listener = instance::claim();
        if listener.is_some() {
            break;
        }
        if instance::send(&request) {
            return;
        }
    }

    let (reports, inbox) = mpsc::channel();
    let for_requests = reports.clone();
    let mut hub = Hub {
        windows: Vec::new(),
        leaving: Vec::new(),
        next: 0,
        reports,
        data_dir,
        // `None` when this process could not claim that role; it then shows its one
        // window and exits with it.
        requests: listener.map(|l| {
            l.listen(move |line| {
                let _ = for_requests.send(Report::Request(line));
            })
        }),
        warm_until: None,
        spare_due: false,
    };
    hub.open(Open { path: start, began, kind: "cold" });
    hub.run(&inbox);
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

/// A window, as the main thread knows it.
struct Seat {
    id: u32,
    to: EventLoopProxy<Tell>,
    thread: JoinHandle<()>,
    /// Not shown, it is the spare: hidden, its web view running, so the next file appears
    /// without the wait for one to start.
    shown: bool,
    /// Its web view is running.
    ready: bool,
}

/// The main thread's part: which windows there are, and who shows the next file.
struct Hub {
    windows: Vec<Seat>,
    /// Threads of windows told to quit.
    leaving: Vec<JoinHandle<()>>,
    next: u32,
    reports: Sender<Report>,
    data_dir: PathBuf,
    requests: Option<Requests>,
    warm_until: Option<Instant>,
    /// A `Report::Spare` is on its way.
    spare_due: bool,
}

impl Hub {
    fn shown(&self) -> usize {
        self.windows.iter().filter(|w| w.shown).count()
    }

    /// A window on a thread of its own: showing `open`, or hidden as the spare.
    fn spawn(&mut self, open: Option<Open>) {
        let id = self.next;
        self.next += 1;
        let shown = open.is_some();
        let (proxy_out, proxy_in) = mpsc::sync_channel(1);
        let (reports, data_dir) = (self.reports.clone(), self.data_dir.clone());
        let thread = std::thread::spawn(move || window_thread(id, open, reports, data_dir, &proxy_out));
        if let Ok(to) = proxy_in.recv() {
            self.windows.push(Seat { id, to, thread, shown, ready: false });
        }
    }

    /// Shows a file in a window of its own: the spare if it is ready, a new one otherwise.
    fn open(&mut self, open: Open) {
        self.warm_until = None;
        match self.windows.iter_mut().find(|w| !w.shown && w.ready) {
            Some(spare) => {
                spare.shown = true;
                let _ = spare.to.send_event(Tell::Show(open));
            }
            None => self.spawn(Some(open)),
        }
    }

    fn dismiss(&mut self, index: usize) {
        let seat = self.windows.remove(index);
        let _ = seat.to.send_event(Tell::Quit);
        self.leaving.push(seat.thread);
    }

    fn run(mut self, inbox: &Receiver<Report>) {
        loop {
            let report = match self.warm_until {
                Some(until) if self.shown() == 0 => {
                    match inbox.recv_timeout(until.saturating_duration_since(Instant::now())) {
                        Ok(report) => Some(report),
                        Err(RecvTimeoutError::Timeout) => None,
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
                _ => match inbox.recv() {
                    Ok(report) => Some(report),
                    Err(_) => break,
                },
            };
            match report {
                Some(Report::Request(line)) => {
                    if let Some(requests) = &self.requests {
                        requests.handled();
                    }
                    let mut parts = line.splitn(3, '\t');
                    match (parts.next(), parts.next(), parts.next()) {
                        (Some("open"), Some(began), Some(path)) => self.open(Open {
                            path: (!path.is_empty()).then(|| PathBuf::from(path)),
                            began: began.parse().unwrap_or_else(|_| now_ms()),
                            kind: "warm",
                        }),
                        // Sent by the installer and uninstaller, which replace or remove the files.
                        (Some("quit"), ..) if self.shown() == 0 => self.warm_until = Some(Instant::now()),
                        _ => {}
                    }
                }
                Some(Report::Ready(id)) => {
                    if let Some(seat) = self.windows.iter_mut().find(|w| w.id == id) {
                        seat.ready = true;
                    }
                }
                // With a document on screen, get a spare ready for the next one: a little
                // later, so as not to compete with the page that is still settling in.
                Some(Report::Painted) => {
                    if self.requests.is_some() && !self.spare_due && self.windows.iter().all(|w| w.shown) {
                        self.spare_due = true;
                        let reports = self.reports.clone();
                        std::thread::spawn(move || {
                            std::thread::sleep(SPARE_AFTER);
                            let _ = reports.send(Report::Spare);
                        });
                    }
                }
                Some(Report::Spare) => {
                    self.spare_due = false;
                    if self.requests.is_some() && self.shown() > 0 && self.windows.iter().all(|w| w.shown) {
                        self.spawn(None);
                    }
                }
                Some(Report::Closed(id)) => {
                    let Some(index) = self.windows.iter().position(|w| w.id == id) else { continue };
                    self.windows[index].shown = false;
                    // One spare is enough; and a process that serves no later launches needs none.
                    let spares = self.windows.iter().filter(|w| !w.shown).count();
                    if self.requests.is_none() || spares > 1 {
                        self.dismiss(index);
                    }
                    if self.shown() == 0 && self.requests.is_some() {
                        self.warm_until = Some(Instant::now() + STAY_WARM);
                    }
                }
                None => {}
            }
            if self.shown() == 0 && !self.warm_until.is_some_and(|until| Instant::now() < until) {
                // Nothing shown and the wait is over, or there never was one.
                if self.requests.as_ref().is_none_or(Requests::close) {
                    break;
                }
                // A request slipped in; it is the next report.
                self.warm_until = None;
            }
        }
        // Let the web views close properly: one cut off leaves processes behind that hold
        // up the next start. But do not wait for ever on a thread that is stuck.
        while !self.windows.is_empty() {
            self.dismiss(0);
        }
        let patience = Instant::now() + Duration::from_secs(5);
        while self.leaving.iter().any(|t| !t.is_finished()) && Instant::now() < patience {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// One window's life, on its own thread.
fn window_thread(
    id: u32,
    open: Option<Open>,
    reports: Sender<Report>,
    data_dir: PathBuf,
    proxy_out: &SyncSender<EventLoopProxy<Tell>>,
) {
    let mut event_loop = EventLoopBuilder::<Tell>::with_user_event().with_any_thread(true).build();
    let proxy = event_loop.create_proxy();
    if proxy_out.send(proxy.clone()).is_err() {
        return;
    }
    let mut context = WebContext::new(Some(data_dir));
    let mut open = Some(open);
    let mut view: Option<View> = None;
    event_loop.run_return(|event, target, control_flow| {
        if let Event::NewEvents(StartCause::Init) = event {
            if let Some(open) = open.take() {
                view = Some(View::build(target, &mut context, id, open, &proxy, &reports));
                let _ = reports.send(Report::Ready(id));
            }
        }
        let Some(view) = &mut view else { return };
        match event {
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => view.close(),
            // Dropped on the picture; the page takes drops itself (see `build`).
            Event::WindowEvent { event: WindowEvent::DroppedFile(path), .. } => view.act(Action::Open(path)),
            Event::WindowEvent { event: WindowEvent::ThemeChanged(theme), .. } => {
                if let Some(native) = &view.native {
                    native.set_dark(theme == Theme::Dark);
                }
            }
            Event::UserEvent(Tell::Show(open)) => view.show(open),
            Event::UserEvent(Tell::Act(action)) => view.act(action),
            Event::UserEvent(Tell::Signal(signal)) => view.signal(signal),
            Event::UserEvent(Tell::Quit) => return *control_flow = ControlFlow::Exit,
            _ => {}
        }
        if view.deadline.is_some_and(|at| Instant::now() >= at) {
            view.give_way();
        }
        *control_flow = view.deadline.map_or(ControlFlow::Wait, ControlFlow::WaitUntil);
    });
}

/// One window: the document drawn natively, and the web view with the same document as a
/// page, behind the picture or in its place.
struct View {
    id: u32,
    window: Window,
    webview: WebView,
    state: Shared,
    /// The native picture of the document. While it is here it is what the window shows.
    native: Option<native::Layer>,
    /// Which load of the page is the current one.
    serial: u32,
    /// The current load has painted: the page can take the picture's place at any time.
    ready: bool,
    /// The reader asked for something only the page does.
    want: Option<Want>,
    /// The page is finding the reader's place; it answers `Anchored`.
    swapping: bool,
    /// When to stop waiting for the page and show whatever it has.
    deadline: Option<Instant>,
    proxy: EventLoopProxy<Tell>,
    reports: Sender<Report>,
}

/// The text to draw natively: the file's, or the welcome page's. `None` for a file that
/// cannot be read; the page then says why.
fn source(path: Option<&Path>) -> Option<String> {
    match path {
        Some(path) => render::read(path).ok(),
        None => Some(document::WELCOME.to_owned()),
    }
}

/// The native picture of the window's document. A spare gets an empty one: setting it up
/// takes a moment too, and a spare is there to have such moments behind it.
fn picture(window: &Window, state: &Shared, proxy: &EventLoopProxy<Tell>) -> Option<native::Layer> {
    let (path, spare) = {
        let state = state.lock().unwrap();
        (state.path.clone(), state.spare)
    };
    let text = if spare { String::new() } else { source(path.as_deref())? };
    let proxy = proxy.clone();
    let layer = native::Layer::new(
        window.hwnd() as isize,
        &text,
        window.theme() == Theme::Dark,
        path.is_some(),
        move |signal| {
            let _ = proxy.send_event(Tell::Signal(signal));
        },
    );
    mark(state, "native");
    layer
}

impl View {
    /// A window with its web view: showing `open`, or hidden and empty as the spare.
    fn build(
        target: &EventLoopWindowTarget<Tell>,
        context: &mut WebContext,
        id: u32,
        open: Option<Open>,
        proxy: &EventLoopProxy<Tell>,
        reports: &Sender<Report>,
    ) -> View {
        let shown = open.is_some();
        let state: Shared = Arc::new(Mutex::new(State { spare: !shown, ..State::default() }));
        match open {
            Some(open) => {
                restart_timing(&state, open.began, open.kind);
                state.lock().unwrap().path = open.path;
            }
            None => restart_timing(&state, now_ms(), "spare"),
        }
        // Hidden until there is something to see in it.
        let window = WindowBuilder::new()
            .with_title(title(&state.lock().unwrap()))
            .with_inner_size(LogicalSize::new(1040.0, 860.0))
            .with_visible(false)
            .build(target)
            .expect("window");
        let dark = window.theme() == Theme::Dark;
        let background = if dark { (13, 17, 23, 255) } else { (255, 255, 255, 255) };
        // Starting a web view takes a while: show the document drawn natively first.
        let native = picture(&window, &state, proxy);
        if shown {
            window.set_visible(true);
            if let Some(native) = &native {
                native.show();
            }
            mark(&state, "window");
        }

        let for_protocol = state.clone();
        let for_ipc = proxy.clone();
        let for_drop = proxy.clone();
        let webview = WebViewBuilder::new_with_web_context(context)
            .with_background_color(background)
            .with_custom_protocol("mdview".into(), move |_, request| {
                serve(&for_protocol, &request)
            })
            .with_ipc_handler(move |request| {
                let message = request.body();
                let number = |text: &str| text.parse().unwrap_or(0);
                let action = match message.split_once(':') {
                    Some(("open", url)) => Action::Link(url.to_owned()),
                    Some(("draft", text)) => Action::Draft(Some(text.to_owned())),
                    Some(("save", text)) => Action::Save(text.to_owned()),
                    Some(("preview", text)) => Action::Preview(text.to_owned()),
                    Some(("painted", rest)) => {
                        let (serial, page) = rest.split_once(':').unwrap_or((rest, ""));
                        Action::Painted(number(serial), page.to_owned())
                    }
                    Some(("anchored", serial)) => Action::Anchored(number(serial)),
                    _ if message == "pick" => Action::Pick,
                    _ if message == "clean" => Action::Draft(None),
                    _ => return,
                };
                let _ = for_ipc.send_event(Tell::Act(action));
            })
            .with_drag_drop_handler(move |event| {
                if let DragDropEvent::Drop { paths, .. } = event {
                    if let Some(path) = paths.into_iter().next() {
                        let _ = for_drop.send_event(Tell::Act(Action::Open(path)));
                    }
                }
                true
            })
            // The page never navigates: links are handled in `open_link`.
            .with_navigation_handler(|url| url.split('?').next() == Some(ORIGIN))
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .with_url("mdview://localhost/?1")
            .build(&window)
            .expect("WebView2 runtime");
        mark(&state, if shown { "webview" } else { "built" });
        if let Some(native) = &native {
            native.cover();
        }
        if !shown {
            finish_timing(&state, "");
        }
        watch(Arc::downgrade(&state), proxy.clone());
        View {
            id,
            window,
            webview,
            state,
            deadline: (shown && native.is_some()).then(|| Instant::now() + PATIENCE),
            native,
            serial: 1,
            ready: false,
            want: None,
            swapping: false,
            proxy: proxy.clone(),
            reports: reports.clone(),
        }
    }

    /// Puts a document in the window: drawn natively at once, with the page loading behind.
    fn present(&mut self, path: Option<PathBuf>) {
        {
            let mut state = self.state.lock().unwrap();
            let timing = state.timing.take();
            *state = State { path, timing, ..State::default() };
            self.window.set_title(&title(&state));
        }
        let path = self.state.lock().unwrap().path.clone();
        match (source(path.as_deref()), &self.native) {
            (Some(text), Some(native)) => {
                native.set(&text, false, path.is_some());
                mark(&self.state, "native");
            }
            (Some(_), None) => {
                self.native = picture(&self.window, &self.state, &self.proxy);
                if let Some(native) = &self.native {
                    native.cover();
                }
            }
            (None, _) => self.native = None,
        }
        self.serial += 1;
        self.ready = false;
        self.want = None;
        self.swapping = false;
        self.deadline = self.native.is_some().then(|| Instant::now() + PATIENCE);
        let _ = self.webview.load_url(&format!("{ORIGIN}?{}", self.serial));
    }

    /// The spare comes out with a document.
    fn show(&mut self, open: Open) {
        restart_timing(&self.state, open.began, open.kind);
        self.present(open.path);
        self.window.set_visible(true);
        self.window.set_focus();
        match &self.native {
            Some(native) => native.show(),
            None => {
                let _ = self.webview.focus();
            }
        }
        mark(&self.state, "shown");
    }

    /// Switches the window to another file.
    fn switch(&mut self, path: PathBuf) {
        if settle_draft(&self.window, &self.state) {
            restart_timing(&self.state, now_ms(), "switch");
            self.present(Some(path));
            if let Some(native) = &self.native {
                native.show();
            }
        }
    }

    /// The user closed the window. It goes out of sight and is fit to be the spare; the
    /// main thread says if it is to quit instead.
    fn close(&mut self) {
        if !settle_draft(&self.window, &self.state) {
            return;
        }
        self.window.set_visible(false);
        *self.state.lock().unwrap() = State { spare: true, ..State::default() };
        match &self.native {
            Some(native) => native.set("", false, false),
            None => {
                self.native = picture(&self.window, &self.state, &self.proxy);
                if let Some(native) = &self.native {
                    native.cover();
                }
            }
        }
        self.serial += 1;
        self.ready = false;
        self.want = None;
        self.swapping = false;
        self.deadline = None;
        let _ = self.webview.load_url(ORIGIN);
        let _ = self.reports.send(Report::Closed(self.id));
    }

    /// Starts the hand-over from the picture to the page, if the page is ready for it:
    /// the page goes to the reader's place and answers `Anchored`.
    fn swap(&mut self) {
        let Some(native) = &self.native else { return };
        if self.swapping || !self.ready {
            return;
        }
        self.swapping = true;
        let (line, part) = native.anchor().unwrap_or((0, 0.0));
        let edit = self.want == Some(Want::Edit);
        let _ = self.webview.evaluate_script(&format!("mdviewAnchor({line},{part},{edit})"));
        self.deadline = Some(Instant::now() + Duration::from_secs(2));
    }

    /// Takes the picture away; the page is what the window shows from here on.
    fn uncover(&mut self) {
        self.swapping = false;
        self.want = None;
        self.deadline = None;
        if self.native.take().is_some() {
            let _ = self.webview.focus();
            mark(&self.state, "uncovered");
            finish_timing(&self.state, "");
        }
    }

    /// The wait for the page is over: if it is needed, show what it has.
    fn give_way(&mut self) {
        self.deadline = None;
        let needed = self.native.as_ref().is_some_and(|n| n.needs_page());
        if needed || self.want.is_some() || self.swapping {
            self.uncover();
        }
    }

    fn signal(&mut self, signal: Signal) {
        match signal {
            Signal::Pick => self.act(Action::Pick),
            Signal::Page(want) => {
                if self.want != Some(Want::Edit) {
                    self.want = Some(want);
                }
                self.swap();
            }
            Signal::Link(link) => {
                // As the page would resolve it: against the document's folder.
                let dir = self.state.lock().unwrap().path.as_deref().and_then(Path::parent).map(Path::to_owned);
                let url = match dir {
                    _ if link.contains("://") || link.starts_with("mailto:") => link,
                    Some(dir) => {
                        let local = link.split(['#', '?']).next().unwrap_or(&link);
                        let file = dir.join(page::percent_decode(local).replace('/', "\\"));
                        format!("{ORIGIN}f/{}", page::percent_encode(&file.to_string_lossy().replace('\\', "/")))
                    }
                    None => return,
                };
                self.act(Action::Link(url));
            }
        }
    }

    fn act(&mut self, action: Action) {
        match action {
            Action::Open(path) => self.switch(path),
            Action::Changed => {
                let (path, draft) = {
                    let state = self.state.lock().unwrap();
                    (state.path.clone(), state.draft.is_some())
                };
                // Unsaved edits win over a change on disk until they are saved or dropped.
                if let (Some(text), false) = (path.and_then(|p| render::read(&p).ok()), draft) {
                    update_view(&self.webview, &text);
                    if let Some(native) = &self.native {
                        native.set(&text, true, true);
                        if native.needs_page() {
                            self.swap();
                        }
                    }
                }
            }
            Action::Pick => {
                let picked = rfd::FileDialog::new()
                    .set_parent(&self.window)
                    .add_filter("Markdown", &MARKDOWN_EXTENSIONS)
                    .add_filter("Text", &["txt"])
                    .add_filter("All files", &["*"])
                    .pick_file();
                if let Some(path) = picked {
                    self.switch(path);
                }
            }
            Action::Link(url) => {
                if let Some(path) = open_link(&url) {
                    self.switch(path);
                }
            }
            Action::Draft(draft) => {
                let mut state = self.state.lock().unwrap();
                state.draft = draft;
                self.window.set_title(&title(&state));
            }
            Action::Save(text) => {
                let saved = match save(&self.state, &text) {
                    Ok(()) => true,
                    Err(err) => {
                        alert(&self.window, &format!("The file could not be saved.\n\n{err}"));
                        false
                    }
                };
                self.window.set_title(&title(&self.state.lock().unwrap()));
                let _ = self.webview.evaluate_script(&format!("mdviewSaved({saved})"));
            }
            Action::Preview(text) => update_view(&self.webview, &text),
            Action::Painted(serial, page) => {
                if serial != self.serial {
                    return;
                }
                self.ready = true;
                mark(&self.state, "painted");
                let _ = self.reports.send(Report::Painted);
                match &self.native {
                    // The page is needed: bring it to the reader's place and show it.
                    Some(native) if native.needs_page() || self.want.is_some() => {
                        mark_text(&self.state, &format!("page: {page} | "));
                        self.swap();
                    }
                    // Plain Markdown: the picture is the view. The page stays behind it,
                    // ready for when the reader wants to select, find, print or edit.
                    Some(_) => {
                        self.deadline = None;
                        finish_timing(&self.state, &format!("stays native | page: {page}"));
                    }
                    None => finish_timing(&self.state, &format!("page: {page}")),
                }
            }
            Action::Anchored(serial) => {
                if serial == self.serial && self.swapping {
                    self.uncover();
                }
            }
        }
    }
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

/// What a hidden spare window holds: nothing, in the page's background colour.
const SPARE_PAGE: &str = "<!doctype html><meta name=color-scheme content=\"light dark\">\
<style>html{background:#fff}@media(prefers-color-scheme:dark){html{background:#0d1117}}</style>";

/// Answers requests from the page (see `document::serve`).
fn serve(state: &Shared, request: &Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
    let (file, spare) = {
        let state = state.lock().unwrap();
        (state.path.clone(), state.spare)
    };
    let page = request.uri().path() == "/" && !spare;
    if page {
        mark(state, "request");
    }
    let (status, mime, body) = if spare {
        (200, "text/html; charset=utf-8", SPARE_PAGE.as_bytes().to_vec())
    } else {
        document::serve(file.as_deref(), request.uri().path(), true)
    };
    if page {
        mark(state, "rendered");
    }
    Response::builder()
        .status(status)
        .header("Content-Type", mime)
        .header("Cache-Control", "no-store")
        .body(Cow::Owned(body))
        .unwrap()
}

/// Where launches are timed, when they are: see `start_timing`.
static TIMING_LOG: OnceLock<PathBuf> = OnceLock::new();

/// Timing is on while `timing.log` exists in the data folder. `mdview --timing` creates it;
/// deleting it turns timing off again.
fn start_timing(data_dir: &Path, enable: bool) {
    let log = data_dir.join("timing.log");
    if enable {
        let _ = std::fs::create_dir_all(data_dir);
        let _ = std::fs::OpenOptions::new().create(true).append(true).open(&log);
    }
    if log.is_file() {
        let _ = TIMING_LOG.set(log);
    }
}

/// A window starts on a launch that began at `began`. Its line in the log: milliseconds
/// from then to each step.
fn restart_timing(state: &Shared, began: u128, kind: &str) {
    if TIMING_LOG.get().is_some() {
        state.lock().unwrap().timing = Some((began, format!("{kind} | ")));
        mark(state, "start");
    }
}

fn mark(state: &Shared, step: &str) {
    if let Some((began, line)) = state.lock().unwrap().timing.as_mut() {
        line.push_str(&format!("{step} {} | ", now_ms().saturating_sub(*began)));
    }
}

fn mark_text(state: &Shared, text: &str) {
    if let Some((_, line)) = state.lock().unwrap().timing.as_mut() {
        line.push_str(text);
    }
}

/// The launch has been shown: writes its line, with `end` after the steps.
fn finish_timing(state: &Shared, end: &str) {
    let Some(log) = TIMING_LOG.get() else { return };
    let Some((began, line)) = state.lock().unwrap().timing.take() else { return };
    let text = format!("{} | {line}{end}\r\n", began / 1000);
    if let Ok(mut file) = std::fs::OpenOptions::new().append(true).open(log) {
        let _ = std::io::Write::write_all(&mut file, text.as_bytes());
    }
}

/// `mdview --uninstall`, as run from Windows' list of installed apps.
fn uninstall(quiet: bool) {
    let ask = || {
        MessageDialog::new()
            .set_level(MessageLevel::Warning)
            .set_title("mdview")
            .set_description("Remove mdview and its Explorer preview for Markdown files?")
            .set_buttons(MessageButtons::YesNo)
            .show()
            == MessageDialogResult::Yes
    };
    if !quiet && !ask() {
        return;
    }
    let result = install::uninstall();
    if !quiet {
        let text = match result {
            Ok(()) => "mdview has been removed.".to_owned(),
            Err(err) => format!("mdview could not be removed completely.

{err}"),
        };
        MessageDialog::new().set_title("mdview").set_description(text).show();
    }
}

/// A clicked link: web addresses go to the default browser, links to other Markdown
/// files are returned so they open here. Anything else is ignored.
fn open_link(url: &str) -> Option<PathBuf> {
    if let Some(local) = url.strip_prefix(ORIGIN).and_then(|p| p.strip_prefix("f/")) {
        let local = local.split(['#', '?']).next().unwrap_or(local);
        let path = document::local_path(local);
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        let markdown = MARKDOWN_EXTENSIONS.contains(&ext.as_str()) || ext == "txt";
        return (markdown && path.is_file()).then_some(path);
    }
    if ["http://", "https://", "mailto:"].iter().any(|s| url.starts_with(s)) {
        let _ = std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", url])
            .spawn();
    }
    None
}

/// Polls the shown file's timestamp and size; cheap, and it survives editors that save
/// by replacing the file. Ends when the window is gone.
fn watch(state: std::sync::Weak<Mutex<State>>, proxy: EventLoopProxy<Tell>) {
    std::thread::spawn(move || {
        let stamp = |p: &Path| -> Option<(SystemTime, u64)> {
            let meta = std::fs::metadata(p).ok()?;
            Some((meta.modified().ok()?, meta.len()))
        };
        let mut seen: Option<(PathBuf, Option<(SystemTime, u64)>)> = None;
        loop {
            std::thread::sleep(Duration::from_millis(300));
            let Some(state) = state.upgrade() else { return };
            let Some(path) = state.lock().unwrap().path.clone() else {
                continue;
            };
            let now = stamp(&path);
            match &seen {
                Some((p, old)) if *p == path => {
                    if *old != now && now.is_some() {
                        let _ = proxy.send_event(Tell::Act(Action::Changed));
                    }
                }
                _ => {}
            }
            seen = Some((path, now));
        }
    });
}
