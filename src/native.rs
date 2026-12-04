//! The document drawn natively. Starting the web view takes from half a second to several
//! seconds on a busy PC; this draws the document with Direct2D and DirectWrite in a child
//! window laid over it, at once. It aims for the look of the real page, not for equality.
//!
//! A document of plain Markdown stays here: text, lists, tables, quotes and links need
//! nothing more. What only the page can show (diagrams, math, coloured code, images, raw
//! HTML) or do (select, find, print, edit) makes the picture give way to the page, which
//! has been loading behind it: see `Doc::needs_page` and `Signal`.
//!
//! The window has its own window procedure, so it paints and scrolls while the thread is
//! busy creating the web view (which pumps messages while it waits).

use std::sync::Once;

use comrak::nodes::{AlertType, AstNode, ListType, NodeValue, TableAlignment};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_COLOR_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_ALIASED, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_HWND_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_ROUNDED_RECT, D2D1CreateFactory, ID2D1Factory,
    ID2D1HwndRenderTarget, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_ITALIC,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_HIT_TEST_METRICS, DWRITE_LINE_SPACING_METHOD_UNIFORM, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE, DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteFactory,
    IDWriteTextFormat, IDWriteTextLayout,
};
use windows::Win32::Graphics::Gdi::{InvalidateRect, ScreenToClient, UpdateWindow, ValidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::SetScrollInfo;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SetFocus, VK_CONTROL, VK_DOWN, VK_END, VK_F3, VK_HOME, VK_MENU, VK_NEXT,
    VK_PRIOR, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow,
    FindWindowExW, GWLP_USERDATA, GetClassNameW, GetClientRect, GetCursorPos, GetScrollInfo,
    GetWindowLongPtrW, IDC_ARROW, IDC_HAND, KillTimer, LoadCursorW, RegisterClassW, SB_BOTTOM,
    SB_LINEDOWN, SB_LINEUP, SB_PAGEDOWN, SB_PAGEUP, SB_THUMBPOSITION, SB_THUMBTRACK, SB_TOP,
    SB_VERT, SCROLLINFO, SIF_PAGE, SIF_POS, SIF_RANGE, SIF_TRACKPOS, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, SetCursor, SetTimer, SetWindowLongPtrW, SetWindowPos,
    WINDOW_EX_STYLE, WM_CREATE, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCDESTROY, WM_PAINT, WM_PARENTNOTIFY,
    WM_RBUTTONUP, WM_SETCURSOR, WM_SETFOCUS, WM_SIZE, WM_TIMER, WM_VSCROLL, WNDCLASSW, WS_CHILD,
    WS_VISIBLE, WS_VSCROLL,
};
use windows::core::{BOOL, PCWSTR, w};
use windows_numerics::Vector2;

/// What the picture cannot do itself and hands to its owner.
#[derive(Debug)]
pub enum Signal {
    /// A link was clicked: its address as written in the document.
    Link(String),
    /// The reader did something only the page can answer.
    Page(Want),
    /// Ctrl+O.
    Pick,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Want {
    /// The page as it is: to select text, find, print, zoom.
    Read,
    /// The page in edit mode.
    Edit,
}

const BODY: f32 = 16.0;
const MONO: f32 = 13.6;

/// How a run of text differs from the block's plain text.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct Style {
    bold: bool,
    italic: bool,
    code: bool,
    strike: bool,
    link: bool,
    muted: bool,
}

/// Text as DirectWrite wants it (UTF-16), with the styled runs as (start, length, style).
#[derive(Default, Debug)]
struct Text {
    units: Vec<u16>,
    spans: Vec<(u32, u32, Style)>,
    /// Links as (start, length, address).
    links: Vec<(u32, u32, String)>,
    /// It holds something only the page can show.
    page: bool,
}

impl Text {
    fn push(&mut self, text: &str, style: Style) {
        let start = self.units.len();
        self.units.extend(text.encode_utf16());
        if style != Style::default() && self.units.len() > start {
            self.spans.push((start as u32, (self.units.len() - start) as u32, style));
        }
    }
}

#[derive(Debug)]
enum Kind {
    Text(Text),
    /// A code block: monospaced, not wrapped.
    Code(Text),
    Rule,
    /// Stands in for something only the page can draw; the text names it.
    Placeholder(&'static str),
    /// Cells row by row; the first row is the header.
    /// `align` per column: 0 left, 1 centre, 2 right.
    Table { columns: usize, align: Vec<u8>, cells: Vec<Text> },
}

#[derive(Debug)]
enum Marker {
    Label(String),
    Check(bool),
}

/// One thing stacked down the page.
#[derive(Debug)]
struct Block {
    /// The line of the Markdown source it starts on: what ties it to the page's elements.
    line: u32,
    kind: Kind,
    /// Left edge, from the edge of the content column.
    indent: f32,
    /// Quote and alert bars to its left: (x, colour).
    bars: Vec<(f32, u32)>,
    marker: Option<Marker>,
    /// 1 to 6 for headings, else 0.
    heading: u8,
    colour: Option<u32>,
    muted: bool,
    above: f32,
    below: f32,
    // Set by layout:
    y: f32,
    height: f32,
    layouts: Vec<IDWriteTextLayout>,
    columns: Vec<f32>,
    rows: Vec<f32>,
}

struct Theme {
    background: u32,
    text: u32,
    muted: u32,
    link: u32,
    border: u32,
    code: u32,
    /// Inline code background, to be drawn at `INLINE_ALPHA`.
    inline: u32,
    alerts: [u32; 5],
}

const INLINE_ALPHA: f32 = 0.16;

const LIGHT: Theme = Theme {
    background: 0xffffff,
    text: 0x1f2328,
    muted: 0x59636e,
    link: 0x0969da,
    border: 0xd1d9e0,
    code: 0xf6f8fa,
    inline: 0x818b98,
    alerts: [0x0969da, 0x1a7f37, 0x8250df, 0x9a6700, 0xcf222e],
};

const DARK: Theme = Theme {
    background: 0x0d1117,
    text: 0xf0f6fc,
    muted: 0x9198a1,
    link: 0x4493f8,
    border: 0x3d444d,
    code: 0x151b23,
    inline: 0x656c76,
    alerts: [0x4493f8, 0x3fb950, 0xab7df8, 0xd29922, 0xf85149],
};

/// Turns the Markdown into blocks. Positions come later, in `Doc::layout`.
struct Builder<'t> {
    theme: &'t Theme,
    blocks: Vec<Block>,
    indent: f32,
    bars: Vec<(f32, u32)>,
    muted: bool,
    marker: Option<Marker>,
    tight: bool,
    /// How many lists deep.
    depth: usize,
    /// Headings by the name links use for them, with their block.
    anchors: Vec<(String, usize)>,
    anchorizer: comrak::Anchorizer,
    page: bool,
}

/// A document as blocks.
struct Parsed {
    blocks: Vec<Block>,
    anchors: Vec<(String, usize)>,
    /// Something in it can only be shown by the page.
    page: bool,
}

/// Code blocks in these "languages" are not coloured by the page either.
const PLAIN_CODE: [&str; 6] = ["", "text", "txt", "plain", "plaintext", "nohighlight"];

fn parse(markdown: &str, theme: &Theme) -> Parsed {
    let arena = comrak::Arena::new();
    let root = comrak::parse_document(&arena, markdown, &crate::render::options());
    let mut builder = Builder {
        theme,
        blocks: Vec::new(),
        indent: 0.0,
        bars: Vec::new(),
        muted: false,
        marker: None,
        tight: false,
        depth: 0,
        anchors: Vec::new(),
        anchorizer: comrak::Anchorizer::new(),
        page: false,
    };
    builder.walk(root);
    Parsed { blocks: builder.blocks, anchors: builder.anchors, page: builder.page }
}

impl Builder<'_> {
    fn block(&mut self, line: usize, kind: Kind) -> &mut Block {
        self.page |= match &kind {
            Kind::Text(text) | Kind::Code(text) => text.page,
            Kind::Table { cells, .. } => cells.iter().any(|cell| cell.page),
            Kind::Placeholder(_) => true,
            Kind::Rule => false,
        };
        self.blocks.push(Block {
            line: line as u32,
            kind,
            indent: self.indent,
            bars: self.bars.clone(),
            marker: self.marker.take(),
            heading: 0,
            colour: None,
            muted: self.muted,
            above: 0.0,
            below: if self.tight { 4.0 } else { 16.0 },
            y: 0.0,
            height: 0.0,
            layouts: Vec::new(),
            columns: Vec::new(),
            rows: Vec::new(),
        });
        self.blocks.last_mut().unwrap()
    }

    fn children<'a>(&mut self, node: &'a AstNode<'a>) {
        for child in node.children() {
            self.walk(child);
        }
    }

    /// Everything inside is set in by `by`, with a bar at the old edge.
    fn barred<'a>(&mut self, node: &'a AstNode<'a>, colour: u32, f: impl FnOnce(&mut Self)) {
        self.bars.push((self.indent, colour));
        self.indent += 20.0;
        let tight = std::mem::replace(&mut self.tight, false);
        f(self);
        self.children(node);
        self.tight = tight;
        self.indent -= 20.0;
        self.bars.pop();
        if let Some(last) = self.blocks.last_mut() {
            last.below = 16.0;
        }
    }

    fn walk<'a>(&mut self, node: &'a AstNode<'a>) {
        let data = node.data.borrow();
        let line = data.sourcepos.start.line;
        match &data.value {
            NodeValue::FrontMatter(_) => {}
            NodeValue::Paragraph => {
                let text = inline_text(node);
                self.block(line, Kind::Text(text));
            }
            NodeValue::Heading(heading) => {
                let text = inline_text(node);
                let name = self.anchorizer.anchorize(&String::from_utf16_lossy(&text.units));
                self.anchors.push((name, self.blocks.len()));
                let block = self.block(line, Kind::Text(text));
                block.heading = heading.level;
                block.above = 24.0;
                block.below = 16.0;
            }
            NodeValue::BlockQuote | NodeValue::MultilineBlockQuote(_) => {
                let muted = std::mem::replace(&mut self.muted, true);
                self.barred(node, self.theme.border, |_| {});
                self.muted = muted;
            }
            NodeValue::Alert(alert) => {
                let (index, name) = match alert.alert_type {
                    AlertType::Note => (0, "Note"),
                    AlertType::Tip => (1, "Tip"),
                    AlertType::Important => (2, "Important"),
                    AlertType::Warning => (3, "Warning"),
                    AlertType::Caution => (4, "Caution"),
                    _ => (0, "Note"),
                };
                let colour = self.theme.alerts[index];
                let title = alert.title.clone().unwrap_or_else(|| name.to_owned());
                self.barred(node, colour, |this| {
                    let mut text = Text::default();
                    text.push(&title, Style { bold: true, ..Style::default() });
                    this.block(line, Kind::Text(text)).colour = Some(colour);
                });
            }
            NodeValue::List(list) => {
                let tight = std::mem::replace(&mut self.tight, list.tight);
                let nested = self.indent > 0.0 && tight;
                self.indent += 32.0;
                self.depth += 1;
                for (index, item) in node.children().enumerate() {
                    let number = list.start + index;
                    // Numbers, then roman numerals, then letters, as lists nest; likewise bullets.
                    self.marker = Some(match &item.data.borrow().value {
                        NodeValue::TaskItem(task) => Marker::Check(task.symbol.is_some()),
                        _ if list.list_type == ListType::Ordered => Marker::Label(match self.depth {
                            1 => format!("{number}."),
                            2 => format!("{}.", roman(number)),
                            _ => format!("{}.", (b'a' + ((number.max(1) - 1) % 26) as u8) as char),
                        }),
                        _ => Marker::Label(["\u{2022}", "\u{25E6}", "\u{25AA}"][self.depth.min(3) - 1].into()),
                    });
                    self.children(item);
                    self.marker = None;
                }
                self.depth -= 1;
                self.indent -= 32.0;
                self.tight = tight;
                if let Some(last) = self.blocks.last_mut() {
                    last.below = if nested { 4.0 } else { 16.0 };
                }
            }
            NodeValue::CodeBlock(code) => {
                let language = code.info.split_whitespace().next().unwrap_or("");
                let kind = match language {
                    "mermaid" => Kind::Placeholder("Diagram"),
                    "math" => Kind::Placeholder("Math"),
                    _ => {
                        let mut text = Text::default();
                        text.push(code.literal.trim_end_matches(['\r', '\n']), Style::default());
                        text.page = !PLAIN_CODE.contains(&language.to_ascii_lowercase().as_str());
                        Kind::Code(text)
                    }
                };
                self.block(line, kind).below = 16.0;
            }
            NodeValue::HtmlBlock(html) => {
                if !html.literal.trim_start().starts_with("<!--") {
                    self.block(line, Kind::Placeholder("HTML content")).below = 16.0;
                }
            }
            NodeValue::ThematicBreak(_) => {
                let block = self.block(line, Kind::Rule);
                block.above = 24.0;
                block.below = 24.0;
            }
            NodeValue::Table(table) => {
                let columns = table.num_columns.max(1);
                let mut cells = Vec::new();
                for (index, row) in node.children().enumerate() {
                    let mut count = 0;
                    for cell in row.children() {
                        let mut text = inline_text(cell);
                        if index == 0 {
                            let all = text.units.len() as u32;
                            text.spans.insert(0, (0, all, Style { bold: true, ..Style::default() }));
                        }
                        cells.push(text);
                        count += 1;
                    }
                    cells.extend((count..columns).map(|_| Text::default()));
                }
                let align = table.alignments.iter().map(|a| match a {
                    TableAlignment::Center => 1,
                    TableAlignment::Right => 2,
                    _ => 0,
                });
                let align = align.chain(std::iter::repeat(0)).take(columns).collect();
                self.block(line, Kind::Table { columns, align, cells }).below = 16.0;
            }
            NodeValue::FootnoteDefinition(_) => {
                self.page = true;
                self.indent += 32.0;
                self.marker = Some(Marker::Label(format!("{}.", self.footnotes() + 1)));
                self.children(node);
                self.marker = None;
                self.indent -= 32.0;
            }
            _ => self.children(node),
        }
    }

    /// Footnote definitions come last, one numbered label each.
    fn footnotes(&self) -> usize {
        let numbered = |b: &&Block| matches!(&b.marker, Some(Marker::Label(l)) if l.ends_with('.'));
        self.blocks.iter().rev().take_while(|b| b.indent == 32.0).filter(numbered).count()
    }
}

fn roman(mut number: usize) -> String {
    let mut out = String::new();
    for (value, digits) in [(10, "x"), (9, "ix"), (5, "v"), (4, "iv"), (1, "i")] {
        while number >= value && out.len() < 12 {
            out.push_str(digits);
            number -= value;
        }
    }
    out
}

fn inline_text<'a>(node: &'a AstNode<'a>) -> Text {
    let mut text = Text::default();
    for child in node.children() {
        inline(child, Style::default(), &mut text);
    }
    text
}

fn inline<'a>(node: &'a AstNode<'a>, style: Style, out: &mut Text) {
    let data = node.data.borrow();
    let mut inner = style;
    match &data.value {
        NodeValue::Text(text) => return out.push(text, style),
        NodeValue::SoftBreak => return out.push(" ", style),
        NodeValue::LineBreak => return out.push("\n", style),
        NodeValue::Code(code) => return out.push(&code.literal, Style { code: true, ..style }),
        NodeValue::Math(math) => {
            out.page = true;
            return out.push(math.literal.trim(), Style { code: true, ..style });
        }
        NodeValue::ShortCode(code) => return out.push(&code.emoji, style),
        NodeValue::HtmlInline(html) => {
            if html.to_ascii_lowercase().starts_with("<br") {
                out.push("\n", style);
            } else if !html.starts_with("<!--") {
                out.page = true;
            }
            return;
        }
        NodeValue::FootnoteReference(reference) => {
            out.page = true;
            return out.push(&format!("[{}]", reference.ref_num), Style { link: true, ..style });
        }
        NodeValue::Image(_) => {
            out.page = true;
            out.push("\u{1F5BC} ", style);
            inner = Style { muted: true, ..style };
        }
        NodeValue::Emph(_) => inner.italic = true,
        NodeValue::Strong(_) => inner.bold = true,
        NodeValue::Strikethrough(_) => inner.strike = true,
        NodeValue::Link(link) => {
            inner.link = true;
            let start = out.units.len();
            for child in node.children() {
                inline(child, inner, out);
            }
            let length = out.units.len() - start;
            return out.links.push((start as u32, length as u32, link.url.clone()));
        }
        _ => {}
    }
    for child in node.children() {
        inline(child, inner, out);
    }
}

/// The link at a point of a laid out text, the point given from the layout's corner.
fn link_in<'t>(layout: &IDWriteTextLayout, text: &'t Text, x: f32, y: f32) -> Option<&'t str> {
    let (mut trailing, mut inside) = (BOOL::default(), BOOL::default());
    let mut metrics = DWRITE_HIT_TEST_METRICS::default();
    unsafe { layout.HitTestPoint(x, y, &mut trailing, &mut inside, &mut metrics).ok()? };
    if !inside.as_bool() {
        return None;
    }
    let at = metrics.textPosition;
    let link = text.links.iter().find(|(start, length, _)| at >= *start && at < start + length)?;
    Some(&link.2)
}

fn colour(rgb: u32, alpha: f32) -> D2D1_COLOR_F {
    let part = |shift: u32| ((rgb >> shift) & 0xff) as f32 / 255.0;
    D2D1_COLOR_F { r: part(16), g: part(8), b: part(0), a: alpha }
}

fn rect(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F { left, top, right, bottom }
}

fn rounded(rect: D2D_RECT_F, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT { rect, radiusX: radius, radiusY: radius }
}

fn heading_size(level: u8) -> f32 {
    BODY * [2.0, 1.5, 1.25, 1.0, 0.875, 0.85][level.clamp(1, 6) as usize - 1]
}

/// The document as shown in the window.
struct Doc {
    hwnd: HWND,
    theme: &'static Theme,
    /// The Markdown, kept to lay it out again in other colours.
    source: String,
    blocks: Vec<Block>,
    anchors: Vec<(String, usize)>,
    /// The document holds something only the page can show.
    needs_page: bool,
    /// The file can be edited: the page's Edit button is drawn, and works.
    editable: bool,
    button: D2D_RECT_F,
    signal: Box<dyn Fn(Signal)>,
    /// Where the mouse button went down, and the link there.
    press: Option<(f32, f32, Option<String>)>,
    direct2d: ID2D1Factory,
    write: IDWriteFactory,
    body: IDWriteTextFormat,
    mono: IDWriteTextFormat,
    target: Option<(ID2D1HwndRenderTarget, [ID2D1SolidColorBrush; 3])>,
    /// Sizes in device-independent pixels, which are the page's CSS pixels.
    width: f32,
    view: f32,
    height: f32,
    scroll: f32,
    /// Where the scrolling is heading; `scroll` follows over a few frames.
    goal: f32,
    /// Left edge and width of the content column.
    column: (f32, f32),
}

type Fallible<T = ()> = windows::core::Result<T>;

impl Doc {
    fn scale(&self) -> f32 {
        unsafe { GetDpiForWindow(self.hwnd) }.max(96) as f32 / 96.0
    }

    /// The render target with its brushes: one recoloured for each fill, and the two that
    /// text layouts hold on to for links and muted runs.
    fn target(&mut self) -> Fallible<(ID2D1HwndRenderTarget, [ID2D1SolidColorBrush; 3])> {
        if let Some(target) = &self.target {
            return Ok(target.clone());
        }
        let mut client = RECT::default();
        unsafe { GetClientRect(self.hwnd, &mut client)? };
        let size = D2D_SIZE_U { width: client.right.max(1) as u32, height: client.bottom.max(1) as u32 };
        let target = unsafe {
            let target = self.direct2d.CreateHwndRenderTarget(
                &D2D1_RENDER_TARGET_PROPERTIES::default(),
                &D2D1_HWND_RENDER_TARGET_PROPERTIES { hwnd: self.hwnd, pixelSize: size, ..Default::default() },
            )?;
            let dpi = 96.0 * self.scale();
            target.SetDpi(dpi, dpi);
            let brush = |rgb| target.CreateSolidColorBrush(&colour(rgb, 1.0), None);
            let brushes = [brush(self.theme.text)?, brush(self.theme.link)?, brush(self.theme.muted)?];
            (target, brushes)
        };
        // Layouts refer to the old target's brushes.
        for block in &mut self.blocks {
            block.layouts.clear();
        }
        self.target = Some(target.clone());
        Ok(target)
    }

    fn text_layout(&self, text: &Text, size: f32, width: f32, brushes: &[ID2D1SolidColorBrush; 3]) -> Fallible<IDWriteTextLayout> {
        unsafe {
            let layout = self.write.CreateTextLayout(&text.units, &self.body, width.max(1.0), 100_000.0)?;
            let all = DWRITE_TEXT_RANGE { startPosition: 0, length: text.units.len() as u32 };
            layout.SetFontSize(size, all)?;
            let line = size * if size > BODY { 1.25 } else { 1.5 };
            layout.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, line, line * 0.78)?;
            for &(start, length, style) in &text.spans {
                let range = DWRITE_TEXT_RANGE { startPosition: start, length };
                if style.bold {
                    layout.SetFontWeight(DWRITE_FONT_WEIGHT_SEMI_BOLD, range)?;
                }
                if style.italic {
                    layout.SetFontStyle(DWRITE_FONT_STYLE_ITALIC, range)?;
                }
                if style.strike {
                    layout.SetStrikethrough(true, range)?;
                }
                if style.code {
                    layout.SetFontFamilyName(w!("Consolas"), range)?;
                    layout.SetFontSize(size * 0.85, range)?;
                }
                if style.link || style.muted {
                    layout.SetDrawingEffect(&brushes[if style.link { 1 } else { 2 }], range)?;
                }
            }
            Ok(layout)
        }
    }

    fn code_layout(&self, text: &Text) -> Fallible<IDWriteTextLayout> {
        unsafe {
            let layout = self.write.CreateTextLayout(&text.units, &self.mono, 100_000.0, 100_000.0)?;
            layout.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            layout.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, MONO * 1.45, MONO * 1.45 * 0.78)?;
            Ok(layout)
        }
    }

    /// Positions every block for the window's current width.
    fn layout(&mut self) -> Fallible {
        let (_, brushes) = self.target()?;
        let mut client = RECT::default();
        unsafe { GetClientRect(self.hwnd, &mut client)? };
        let scale = self.scale();
        self.width = client.right as f32 / scale;
        self.view = client.bottom as f32 / scale;
        // As the page's style sheet has it: a column of at most 980, padded 45 (16 when narrow).
        let pad = if self.width < 768.0 { 16.0 } else { 45.0 };
        let outer = self.width.min(980.0);
        self.column = ((self.width - outer) / 2.0 + pad, (outer - 2.0 * pad).max(50.0));

        let metrics = |layout: &IDWriteTextLayout| -> Fallible<DWRITE_TEXT_METRICS> {
            let mut metrics = DWRITE_TEXT_METRICS::default();
            unsafe { layout.GetMetrics(&mut metrics)? };
            Ok(metrics)
        };
        let mut blocks = std::mem::take(&mut self.blocks);
        let mut y = 32.0f32;
        let mut gap = 0.0f32;
        for (index, block) in blocks.iter_mut().enumerate() {
            let width = (self.column.1 - block.indent).max(50.0);
            block.layouts.clear();
            block.height = match &block.kind {
                Kind::Text(text) => {
                    let size = if block.heading > 0 { heading_size(block.heading) } else { BODY };
                    let layout = self.text_layout(text, size, width, &brushes)?;
                    if block.heading > 0 {
                        let all = DWRITE_TEXT_RANGE { startPosition: 0, length: text.units.len() as u32 };
                        unsafe { layout.SetFontWeight(DWRITE_FONT_WEIGHT_SEMI_BOLD, all)? };
                    }
                    let height = metrics(&layout)?.height;
                    block.layouts.push(layout);
                    // Headings 1 and 2 are underlined, with room above the line.
                    height + if matches!(block.heading, 1 | 2) { size * 0.3 + 1.0 } else { 0.0 }
                }
                Kind::Code(text) => {
                    let layout = self.code_layout(text)?;
                    let height = metrics(&layout)?.height;
                    block.layouts.push(layout);
                    height + 32.0
                }
                Kind::Rule => 4.0,
                Kind::Placeholder(_) => 72.0,
                Kind::Table { columns, align, cells } => {
                    // Columns as wide as their widest cell; squeezed to fit when too wide.
                    let mut natural = vec![0f32; *columns];
                    for (index, cell) in cells.iter().enumerate() {
                        let layout = self.text_layout(cell, BODY, 100_000.0, &brushes)?;
                        let wide = metrics(&layout)?.widthIncludingTrailingWhitespace + 27.0;
                        natural[index % columns] = natural[index % columns].max(wide);
                        block.layouts.push(layout);
                    }
                    let total: f32 = natural.iter().sum();
                    let squeeze = if total > width { width / total } else { 1.0 };
                    block.columns = natural.iter().map(|w| (w * squeeze).max(40.0)).collect();
                    block.rows.clear();
                    for row in block.layouts.chunks(*columns) {
                        let mut tall = 0f32;
                        for (index, (cell, column)) in row.iter().zip(&block.columns).enumerate() {
                            unsafe {
                                cell.SetMaxWidth((column - 27.0).max(10.0))?;
                                cell.SetTextAlignment([DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_TRAILING][align[index] as usize])?;
                            }
                            tall = tall.max(metrics(cell)?.height);
                        }
                        block.rows.push(tall + 13.0);
                    }
                    block.rows.iter().sum()
                }
            };
            if index > 0 {
                y += gap.max(block.above);
            }
            block.y = y;
            y += block.height;
            gap = block.below;
        }
        self.blocks = blocks;
        self.height = y + 64.0;
        self.goal = self.limit(self.goal);
        self.scroll = self.limit(self.scroll);
        self.show_scroll();
        Ok(())
    }

    /// Shows other Markdown: another document, or (`keep` the place) the same one changed.
    fn set(&mut self, markdown: &str, keep: bool) {
        let parsed = parse(markdown, self.theme);
        self.source = markdown.to_owned();
        self.blocks = parsed.blocks;
        self.anchors = parsed.anchors;
        self.needs_page = parsed.page;
        self.press = None;
        if !keep {
            self.scroll = 0.0;
            self.goal = 0.0;
        }
        let _ = self.layout();
    }

    fn limit(&self, y: f32) -> f32 {
        y.min(self.height - self.view).max(0.0)
    }

    /// Scrolls there at once.
    fn jump(&mut self, y: f32) {
        self.goal = self.limit(y);
        self.scroll = self.goal;
        self.show_scroll();
    }

    /// Scrolls there over a few frames, as the page does for the wheel and the keys.
    fn glide(&mut self, y: f32) {
        self.goal = self.limit(y);
        if self.goal != self.scroll {
            unsafe { SetTimer(Some(self.hwnd), 1, 10, None) };
        }
    }

    /// One step of a glide.
    fn tick(&mut self) {
        let rest = self.goal - self.scroll;
        if rest.abs() < 1.0 {
            self.scroll = self.goal;
            let _ = unsafe { KillTimer(Some(self.hwnd), 1) };
        } else {
            self.scroll += rest * 0.3;
        }
        self.show_scroll();
    }

    /// The link under a point of the window.
    fn link_at(&self, x: f32, y: f32) -> Option<&str> {
        let at = y + self.scroll;
        let block = self.blocks.iter().find(|b| at >= b.y && at < b.y + b.height)?;
        let (left, top) = (self.column.0 + block.indent, block.y - self.scroll);
        match &block.kind {
            Kind::Text(text) => link_in(block.layouts.first()?, text, x - left, y - top),
            Kind::Table { columns, cells, .. } => {
                let mut cell_top = top;
                for (row, layouts) in block.layouts.chunks(*columns).enumerate() {
                    let mut cell_left = left;
                    for (index, (layout, wide)) in layouts.iter().zip(&block.columns).enumerate() {
                        let text = &cells[row * columns + index];
                        if let Some(url) = link_in(layout, text, x - cell_left - 13.5, y - cell_top - 6.5) {
                            return Some(url);
                        }
                        cell_left += wide;
                    }
                    cell_top += block.rows[row];
                }
                None
            }
            _ => None,
        }
    }

    fn on_button(&self, x: f32, y: f32) -> bool {
        let b = &self.button;
        self.editable && x >= b.left && x < b.right && y >= b.top && y < b.bottom
    }

    /// A clicked link: to a heading of this document, or else for the owner to follow.
    fn follow(&mut self, url: &str) {
        match url.strip_prefix('#') {
            Some(name) => {
                let name = crate::page::percent_decode(name);
                let found = self.anchors.iter().find(|(anchor, _)| *anchor == name);
                if let Some(y) = found.and_then(|(_, block)| self.blocks.get(*block)).map(|b| b.y) {
                    self.glide(y);
                } else if name.is_empty() {
                    self.glide(0.0);
                }
            }
            None => (self.signal)(Signal::Link(url.to_owned())),
        }
    }

    fn show_scroll(&mut self) {
        let info = SCROLLINFO {
            cbSize: size_of::<SCROLLINFO>() as u32,
            fMask: SIF_RANGE | SIF_PAGE | SIF_POS,
            nMin: 0,
            nMax: self.height as i32,
            nPage: self.view as u32 + 1,
            nPos: self.scroll as i32,
            nTrackPos: 0,
        };
        unsafe {
            SetScrollInfo(self.hwnd, SB_VERT, &info, true);
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn paint(&mut self) -> Fallible {
        let (target, brushes) = self.target()?;
        if self.blocks.iter().any(|b| b.layouts.is_empty() && !matches!(b.kind, Kind::Rule | Kind::Placeholder(_))) {
            self.layout()?;
        }
        let theme = self.theme;
        let fill = &brushes[0];
        let paint = |rgb: u32, alpha: f32| unsafe { fill.SetColor(&colour(rgb, alpha)) };
        unsafe {
            target.BeginDraw();
            target.Clear(Some(&colour(theme.background, 1.0)));
            let mut button = None;
            if self.editable {
                // The page's Edit button, where the page has it.
                let units: Vec<u16> = "Edit".encode_utf16().collect();
                let layout = self.write.CreateTextLayout(&units, &self.body, 200.0, 30.0)?;
                layout.SetFontSize(12.0, DWRITE_TEXT_RANGE { startPosition: 0, length: 4 })?;
                layout.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, 20.0, 15.0)?;
                let mut metrics = DWRITE_TEXT_METRICS::default();
                layout.GetMetrics(&mut metrics)?;
                let right = self.width - 18.0;
                self.button = rect(right - metrics.width - 26.0, 10.0, right, 40.0);
                button = Some(layout);
            }
            for (index, block) in self.blocks.iter().enumerate() {
                let top = block.y - self.scroll;
                let below = self.blocks.get(index + 1).map_or(top + block.height, |next| next.y - self.scroll);
                if below < 0.0 {
                    continue;
                }
                if top > self.view {
                    break;
                }
                let left = self.column.0 + block.indent;
                let right = self.column.0 + self.column.1;
                let next_bars = self.blocks.get(index + 1).map_or(&[][..], |next| &next.bars[..]);
                for bar in &block.bars {
                    // The bar runs on to the next block when that one is inside it too.
                    let bottom = if next_bars.contains(bar) { below } else { top + block.height };
                    paint(bar.1, 1.0);
                    target.FillRectangle(&rect(self.column.0 + bar.0, top, self.column.0 + bar.0 + 4.0, bottom), fill);
                }
                match &block.marker {
                    Some(Marker::Label(label)) => {
                        let units: Vec<u16> = label.encode_utf16().collect();
                        let layout = self.write.CreateTextLayout(&units, &self.body, 100.0, 100.0)?;
                        layout.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, 24.0, 24.0 * 0.78)?;
                        let mut metrics = DWRITE_TEXT_METRICS::default();
                        layout.GetMetrics(&mut metrics)?;
                        paint(if block.muted { theme.muted } else { theme.text }, 1.0);
                        let origin = Vector2 { X: left - 8.0 - metrics.width, Y: top };
                        target.DrawTextLayout(origin, &layout, fill, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
                    }
                    Some(Marker::Check(checked)) => {
                        let tick = rounded(rect(left - 22.0, top + 5.5, left - 9.0, top + 18.5), 2.5);
                        if *checked {
                            paint(theme.link, 1.0);
                            target.FillRoundedRectangle(&tick, fill);
                        } else {
                            paint(theme.muted, 1.0);
                            target.DrawRoundedRectangle(&tick, fill, 1.0, None);
                        }
                    }
                    None => {}
                }
                match &block.kind {
                    Kind::Text(text) => {
                        let Some(layout) = block.layouts.first() else { continue };
                        // Inline code sits on a tinted patch.
                        for &(start, length, style) in &text.spans {
                            if !style.code {
                                continue;
                            }
                            let mut hits = [DWRITE_HIT_TEST_METRICS::default(); 16];
                            let mut count = 0;
                            if layout.HitTestTextRange(start, length, left, top, Some(&mut hits), &mut count).is_ok() {
                                paint(theme.inline, INLINE_ALPHA);
                                for hit in &hits[..count as usize] {
                                    let patch = rect(hit.left - 3.0, hit.top + 1.5, hit.left + hit.width + 3.0, hit.top + hit.height - 1.5);
                                    target.FillRoundedRectangle(&rounded(patch, 4.0), fill);
                                }
                            }
                        }
                        paint(block.colour.unwrap_or(if block.muted { theme.muted } else { theme.text }), 1.0);
                        target.DrawTextLayout(Vector2 { X: left, Y: top }, layout, fill, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
                        if matches!(block.heading, 1 | 2) {
                            paint(theme.border, 0.7);
                            target.FillRectangle(&rect(left, top + block.height - 1.0, right, top + block.height), fill);
                        }
                    }
                    Kind::Code(_) => {
                        let Some(layout) = block.layouts.first() else { continue };
                        let frame = rect(left, top, right, top + block.height);
                        paint(theme.code, 1.0);
                        target.FillRoundedRectangle(&rounded(frame, 6.0), fill);
                        target.PushAxisAlignedClip(&rect(left, top, right - 16.0, top + block.height), D2D1_ANTIALIAS_MODE_ALIASED);
                        paint(theme.text, 1.0);
                        target.DrawTextLayout(Vector2 { X: left + 16.0, Y: top + 16.0 }, layout, fill, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
                        target.PopAxisAlignedClip();
                    }
                    Kind::Rule => {
                        paint(theme.border, 1.0);
                        target.FillRectangle(&rect(left, top, right, top + 4.0), fill);
                    }
                    Kind::Placeholder(what) => {
                        let frame = rect(left + 0.5, top + 0.5, right - 0.5, top + block.height - 0.5);
                        paint(theme.code, 1.0);
                        target.FillRoundedRectangle(&rounded(frame, 6.0), fill);
                        paint(theme.border, 1.0);
                        target.DrawRoundedRectangle(&rounded(frame, 6.0), fill, 1.0, None);
                        let units: Vec<u16> = format!("{what}: loading\u{2026}").encode_utf16().collect();
                        let layout = self.write.CreateTextLayout(&units, &self.body, 400.0, 30.0)?;
                        paint(theme.muted, 1.0);
                        target.DrawTextLayout(Vector2 { X: left + 16.0, Y: top + 25.0 }, &layout, fill, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
                    }
                    Kind::Table { columns, .. } => {
                        let mut y = top;
                        for (row, cells) in block.layouts.chunks(*columns).enumerate() {
                            let tall = block.rows[row];
                            let mut x = left;
                            for (cell, wide) in cells.iter().zip(&block.columns) {
                                let frame = rect(x + 0.5, y + 0.5, x + wide + 0.5, y + tall + 0.5);
                                if row > 0 && row % 2 == 0 {
                                    paint(theme.code, 1.0);
                                    target.FillRectangle(&frame, fill);
                                }
                                paint(theme.border, 1.0);
                                target.DrawRectangle(&frame, fill, 1.0, None);
                                paint(theme.text, 1.0);
                                target.DrawTextLayout(Vector2 { X: x + 13.5, Y: y + 6.5 }, cell, fill, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
                                x += wide;
                            }
                            y += tall;
                        }
                    }
                }
            }
            if let Some(layout) = button {
                let b = self.button;
                let frame = rounded(rect(b.left + 0.5, b.top + 0.5, b.right - 0.5, b.bottom - 0.5), 6.0);
                paint(theme.code, 0.75);
                target.FillRoundedRectangle(&frame, fill);
                paint(theme.border, 0.75);
                target.DrawRoundedRectangle(&frame, fill, 1.0, None);
                paint(theme.muted, 0.75);
                target.DrawTextLayout(Vector2 { X: b.left + 13.0, Y: b.top + 5.0 }, &layout, fill, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
            }
            if target.EndDraw(None, None).is_err() {
                // The device was lost: start over with a new target at the next paint.
                self.target = None;
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
        Ok(())
    }

    /// The source line a quarter of the way down the window, and how far through that
    /// line's block the point lies (0 to 1). `None` while the document is unscrolled.
    fn anchor(&self) -> Option<(u32, f32)> {
        if self.goal < 1.0 {
            return None;
        }
        let at = self.goal + self.view * 0.25;
        let block = self.blocks.iter().rev().find(|b| b.y <= at)?;
        Some((block.line, ((at - block.y) / block.height.max(1.0)).clamp(0.0, 1.0)))
    }
}

unsafe fn doc<'a>(hwnd: HWND) -> Option<&'a mut Doc> {
    unsafe { (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Doc).as_mut() }
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let Some(doc) = (unsafe { doc(hwnd) }) else {
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    };
    let page = doc.view * 0.875;
    // Where the mouse is, in the units the document is laid out in.
    let scale = doc.scale();
    let mouse = (((lparam.0 & 0xffff) as i16) as f32 / scale, (((lparam.0 >> 16) & 0xffff) as i16) as f32 / scale);
    match message {
        WM_PAINT => {
            let _ = doc.paint();
            let _ = unsafe { ValidateRect(Some(hwnd), None) };
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_SIZE => {
            if let Some((target, _)) = &doc.target {
                let size = D2D_SIZE_U { width: (lparam.0 & 0xffff) as u32, height: ((lparam.0 >> 16) & 0xffff) as u32 };
                unsafe {
                    let _ = target.Resize(&size);
                    target.SetDpi(96.0 * scale, 96.0 * scale);
                }
            }
            let _ = doc.layout();
        }
        WM_TIMER => doc.tick(),
        WM_MOUSEWHEEL => {
            let turned = ((wparam.0 >> 16) as i16) as f32;
            let to = doc.goal - turned / 120.0 * 100.0;
            // A wheel turns in notches and glides; a touchpad sends many small moves.
            if turned.abs() < 120.0 { doc.jump(to) } else { doc.glide(to) }
        }
        WM_LBUTTONDOWN => {
            let _ = unsafe { SetFocus(Some(hwnd)) };
            let link = doc.link_at(mouse.0, mouse.1).map(str::to_owned);
            doc.press = Some((mouse.0, mouse.1, link));
        }
        WM_MOUSEMOVE => {
            // Dragging over the text is the start of a selection, which the page can make.
            if let (1, Some((x, y, None))) = (wparam.0 & 1, &doc.press) {
                if (mouse.0 - x).abs() + (mouse.1 - y).abs() > 6.0 && !doc.on_button(*x, *y) {
                    doc.press = None;
                    (doc.signal)(Signal::Page(Want::Read));
                }
            }
        }
        WM_LBUTTONUP => match doc.press.take() {
            Some((x, y, _)) if doc.on_button(x, y) => {
                if doc.on_button(mouse.0, mouse.1) {
                    (doc.signal)(Signal::Page(Want::Edit));
                }
            }
            Some((_, _, Some(link))) => {
                if doc.link_at(mouse.0, mouse.1) == Some(link.as_str()) {
                    doc.follow(&link);
                }
            }
            _ => {}
        },
        WM_LBUTTONDBLCLK | WM_RBUTTONUP => (doc.signal)(Signal::Page(Want::Read)),
        WM_SETCURSOR => {
            let mut point = POINT::default();
            let over = unsafe { GetCursorPos(&mut point).is_ok() && ScreenToClient(hwnd, &mut point).as_bool() };
            let (x, y) = (point.x as f32 / scale, point.y as f32 / scale);
            // 1: the client area, not the scroll bar.
            if (lparam.0 & 0xffff) == 1 && over && (doc.on_button(x, y) || doc.link_at(x, y).is_some()) {
                unsafe { SetCursor(LoadCursorW(None, IDC_HAND).ok()) };
                return LRESULT(1);
            }
            return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
        }
        WM_KEYDOWN => {
            let key = wparam.0 as u16;
            let is = |k: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY| key == k.0;
            if unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0 {
                match key {
                    0x4F => (doc.signal)(Signal::Pick),
                    0x45 if doc.editable => (doc.signal)(Signal::Page(Want::Edit)),
                    _ if is(VK_HOME) => doc.glide(0.0),
                    _ if is(VK_END) => doc.glide(doc.height),
                    _ if is(VK_CONTROL) || is(VK_SHIFT) || is(VK_MENU) => {}
                    // Copy, find, print, zoom and the rest are the page's.
                    _ => (doc.signal)(Signal::Page(Want::Read)),
                }
                return LRESULT(0);
            }
            let to = match key {
                _ if is(VK_DOWN) => doc.goal + 40.0,
                _ if is(VK_UP) => doc.goal - 40.0,
                _ if is(VK_NEXT) || is(VK_SPACE) => doc.goal + page,
                _ if is(VK_PRIOR) => doc.goal - page,
                _ if is(VK_HOME) => 0.0,
                _ if is(VK_END) => doc.height,
                _ => {
                    if is(VK_TAB) || is(VK_F3) {
                        (doc.signal)(Signal::Page(Want::Read));
                    }
                    return LRESULT(0);
                }
            };
            doc.glide(to);
        }
        WM_VSCROLL => {
            let mut info = SCROLLINFO { cbSize: size_of::<SCROLLINFO>() as u32, fMask: SIF_TRACKPOS, ..Default::default() };
            let _ = unsafe { GetScrollInfo(hwnd, SB_VERT, &mut info) };
            let to = match windows::Win32::UI::WindowsAndMessaging::SCROLLBAR_COMMAND((wparam.0 & 0xffff) as i32) {
                SB_LINEUP => doc.goal - 40.0,
                SB_LINEDOWN => doc.goal + 40.0,
                SB_PAGEUP => doc.goal - page,
                SB_PAGEDOWN => doc.goal + page,
                SB_TOP => 0.0,
                SB_BOTTOM => doc.height,
                SB_THUMBTRACK | SB_THUMBPOSITION => info.nTrackPos as f32,
                _ => doc.goal,
            };
            doc.jump(to);
        }
        WM_NCDESTROY => unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(doc as *mut Doc));
            return DefWindowProcW(hwnd, message, wparam, lparam);
        },
        _ => return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
    LRESULT(0)
}

/// Keeps the layer the size of its parent's client area, and the web view out of sight.
unsafe extern "system" fn parent_proc(parent: HWND, message: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, layer: usize) -> LRESULT {
    // First the others: the web view's own handler puts it back over the whole window.
    let result = unsafe { DefSubclassProc(parent, message, wparam, lparam) };
    if message == WM_SIZE {
        let (wide, tall) = ((lparam.0 & 0xffff) as i32, ((lparam.0 >> 16) & 0xffff) as i32);
        let layer = HWND(layer as *mut _);
        let _ = unsafe { SetWindowPos(layer, None, 0, 0, wide, tall, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE) };
        park(parent, true);
    }
    // The web view's window is made over the whole of this one, and its start-up takes a
    // while from there: out of the way with it at once, or it would cover the picture.
    if message == WM_PARENTNOTIFY && (wparam.0 & 0xffff) as u32 == WM_CREATE {
        let child = HWND(lparam.0 as *mut _);
        let mut name = [0u16; 16];
        let length = unsafe { GetClassNameW(child, &mut name) } as usize;
        if String::from_utf16_lossy(&name[..length]) == "WRY_WEBVIEW" {
            park_window(parent, child, true);
        }
    }
    // The keyboard is the picture's while it shows, not the web view's behind it.
    if message == WM_SETFOCUS {
        let _ = unsafe { SetFocus(Some(HWND(layer as *mut _))) };
    }
    result
}

/// A web view draws over any window laid on top of it. So while the native picture is up,
/// the web view is parked beside the window: same size, loading and painting as usual, but
/// clipped away. `false` brings it back.
fn park(parent: HWND, away: bool) {
    if let Ok(webview) = unsafe { FindWindowExW(Some(parent), None, w!("WRY_WEBVIEW"), PCWSTR::null()) } {
        park_window(parent, webview, away);
    }
}

fn park_window(parent: HWND, webview: HWND, away: bool) {
    unsafe {
        let mut client = RECT::default();
        let _ = GetClientRect(parent, &mut client);
        let x = if away { client.right } else { 0 };
        let _ = SetWindowPos(webview, None, x, 0, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

const SUBCLASS: usize = 0x6d64;

/// The native picture of a document, covering its parent window until it is dropped.
pub struct Layer {
    hwnd: HWND,
    parent: HWND,
}

impl Layer {
    /// Draws `markdown` over the whole of `parent`. `None` if Direct2D is not to be had;
    /// the window then simply stays blank until the web view shows.
    /// `editable` draws the page's Edit button. `signal` is told what the picture cannot
    /// do itself; it is called from the window's thread.
    pub fn new(
        parent: isize,
        markdown: &str,
        dark: bool,
        editable: bool,
        signal: impl Fn(Signal) + 'static,
    ) -> Option<Layer> {
        let parent = HWND(parent as *mut _);
        let theme = if dark { &DARK } else { &LIGHT };
        unsafe {
            static CLASS: Once = Once::new();
            let instance = GetModuleHandleW(None).ok()?;
            CLASS.call_once(|| {
                RegisterClassW(&WNDCLASSW {
                    style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
                    lpfnWndProc: Some(window_proc),
                    hInstance: instance.into(),
                    hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                    lpszClassName: w!("mdview-native"),
                    ..Default::default()
                });
            });
            let mut client = RECT::default();
            GetClientRect(parent, &mut client).ok()?;
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("mdview-native"),
                PCWSTR::null(),
                WS_CHILD | WS_VISIBLE | WS_VSCROLL,
                0,
                0,
                client.right,
                client.bottom,
                Some(parent),
                None,
                Some(instance.into()),
                None,
            )
            .ok()?;
            let layer = Layer { hwnd, parent };
            let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok()?;
            let format = |family: PCWSTR, size: f32| {
                write.CreateTextFormat(family, None, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!(""))
            };
            let parsed = parse(markdown, theme);
            let doc = Box::new(Doc {
                hwnd,
                theme,
                source: markdown.to_owned(),
                blocks: parsed.blocks,
                anchors: parsed.anchors,
                needs_page: parsed.page,
                editable,
                button: D2D_RECT_F::default(),
                signal: Box::new(signal),
                press: None,
                direct2d: D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).ok()?,
                body: format(w!("Segoe UI"), BODY).ok()?,
                mono: format(w!("Consolas"), MONO).ok()?,
                write,
                target: None,
                width: 0.0,
                view: 0.0,
                height: 0.0,
                scroll: 0.0,
                goal: 0.0,
                column: (0.0, 0.0),
            });
            let doc = Box::into_raw(doc);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, doc as isize);
            (*doc).layout().ok()?;
            let _ = (*doc).paint();
            let _ = ValidateRect(Some(hwnd), None);
            let _ = SetWindowSubclass(parent, Some(parent_proc), SUBCLASS, hwnd.0 as usize);
            let _ = SetFocus(Some(hwnd));
            Some(layer)
        }
    }

    /// To be called once the web view exists: moves it out of the picture's way, and
    /// keeps it there when the window is resized.
    pub fn cover(&self) {
        unsafe {
            // Again, so that this handler runs after the web view's, which was added since.
            let _ = RemoveWindowSubclass(self.parent, Some(parent_proc), SUBCLASS);
            let _ = SetWindowSubclass(self.parent, Some(parent_proc), SUBCLASS, self.hwnd.0 as usize);
        }
        park(self.parent, true);
    }

    /// Where the reader is: see `Doc::anchor`.
    pub fn anchor(&self) -> Option<(u32, f32)> {
        unsafe { doc(self.hwnd) }.and_then(|doc| doc.anchor())
    }

    /// Shows other Markdown: another document, or (`keep` the place) the same one changed.
    pub fn set(&self, markdown: &str, keep: bool, editable: bool) {
        if let Some(doc) = unsafe { doc(self.hwnd) } {
            doc.editable = editable;
            doc.set(markdown, keep);
        }
    }

    /// The document holds something only the page can show.
    pub fn needs_page(&self) -> bool {
        unsafe { doc(self.hwnd) }.is_none_or(|doc| doc.needs_page)
    }

    /// Follows the system's light or dark setting.
    pub fn set_dark(&self, dark: bool) {
        if let Some(doc) = unsafe { doc(self.hwnd) } {
            doc.theme = if dark { &DARK } else { &LIGHT };
            doc.target = None;
            let source = std::mem::take(&mut doc.source);
            doc.set(&source, true);
        }
    }

    /// Takes the keyboard, and paints now instead of when the thread next has time.
    pub fn show(&self) {
        unsafe {
            let _ = SetFocus(Some(self.hwnd));
            let _ = InvalidateRect(Some(self.hwnd), None, false);
            let _ = UpdateWindow(self.hwnd);
        }
    }
}

impl Drop for Layer {
    fn drop(&mut self) {
        unsafe {
            let _ = RemoveWindowSubclass(self.parent, Some(parent_proc), SUBCLASS);
            park(self.parent, false);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_follow_the_source() {
        let parsed = parse(
            "# Title\n\nSome *text* with `code`.\n\n- one\n- [x] two\n\n> [!TIP]\n> hint\n\n\
             ```mermaid\ngraph TD; A-->B\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n",
            &LIGHT,
        );
        assert!(parsed.page);
        assert_eq!(parsed.anchors, [("title".to_owned(), 0)]);
        let blocks = parsed.blocks;
        let lines: Vec<u32> = blocks.iter().map(|b| b.line).collect();
        assert_eq!(lines, [1, 3, 5, 6, 8, 9, 11, 15], "{blocks:#?}");
        assert_eq!(blocks[0].heading, 1);
        assert!(matches!(&blocks[1].kind, Kind::Text(t) if t.spans.len() == 2));
        assert!(matches!(blocks[2].marker, Some(Marker::Label(_))));
        assert!(matches!(blocks[3].marker, Some(Marker::Check(true))));
        assert_eq!(blocks[5].bars, [(0.0, LIGHT.alerts[1])]);
        assert!(matches!(blocks[6].kind, Kind::Placeholder("Diagram")));
        assert!(matches!(&blocks[7].kind, Kind::Table { columns: 2, cells, .. } if cells.len() == 4));
    }

    #[test]
    fn plain_markdown_needs_no_page() {
        let plain = "# A\n\nText, **bold**, `code`, [link](other.md) and <!-- a note -->.\n\n\
                     - [ ] one\n\n> quote\n\n| a |\n|---|\n| 1 |\n\n```\nplain\n```\n\n```text\nplain\n```\n";
        let parsed = parse(plain, &LIGHT);
        assert!(!parsed.page, "{:#?}", parsed.blocks);
        let Kind::Text(text) = &parsed.blocks[1].kind else { panic!() };
        assert_eq!(text.links.len(), 1);
        assert_eq!(text.links[0].2, "other.md");
        for needs in ["```rust\nfn a() {}\n```", "![a](a.png)", "$x$", "a <kbd>b</kbd>", "<div>x</div>", "a[^1]\n\n[^1]: b", "```mermaid\ngraph TD; A-->B\n```"] {
            assert!(parse(needs, &LIGHT).page, "{needs}");
        }
    }
}
