# mdview

A fast, small Markdown viewer for Windows. It renders the way GitHub and Claude do:
GitHub Flavored Markdown with tables, task lists, alerts, footnotes, emoji, syntax-coloured
code, math and mermaid diagrams, in light or dark to match the system.

```
mdview README.md
```

Or start it empty and drop a file on the window, or press <kbd>Ctrl</kbd>+<kbd>O</kbd>.
The view refreshes when the file changes on disk, keeping your scroll position.

## Install, and preview in Explorer

`mdview.exe` runs as it is, from anywhere. `mdview-setup.exe` installs it for your account
(no administrator rights) and adds:

- a **preview of Markdown files in Explorer's preview pane**: turn the pane on with
  <kbd>Alt</kbd>+<kbd>P</kbd> (Windows 11: View > Show > Preview pane) and select a `.md` file.
  It is the same rendering as the viewer, read-only;
- mdview in the Start menu and under "Open with" for `.md`, `.markdown`, `.mdown` and `.mkd`.
  Your default app for these files is not changed.

Files go to `%LOCALAPPDATA%\Programs\mdview`. Remove it from "Installed apps" in Windows
Settings; that takes the files and every registry entry away again. `mdview-setup --quiet`
installs without dialogs.

The preview is a standard Windows preview handler (`mdview_preview.dll`), so it also shows up
wherever Windows uses those, such as file-open dialogs with a preview pane.

### With PowerToys

PowerToys has two separate Markdown previews, and they behave differently.

**Preview pane** (File Explorer add-ons > Preview Pane > Markdown). PowerToys and mdview both
want the pane for `.md` files, and only one can have it. While its Markdown toggle is on,
PowerToys puts its own preview back every time it starts. To use mdview there:

1. In PowerToys Settings > File Explorer add-ons, turn off **Markdown** under Preview Pane.
2. Run `mdview-setup.exe` (again, if you had already installed: turning the toggle off removes
   the entry both programs share).

The setup tells you when this applies. A PowerToys that was installed for all users registers
elsewhere, and mdview's preview simply takes precedence. Turning the PowerToys toggle back on
gives the pane back to PowerToys.

**Peek** (the <kbd>Space</kbd> or <kbd>Ctrl</kbd>+<kbd>Space</kbd> preview). Peek draws
Markdown with its own built-in renderer and does not ask installed preview handlers about
`.md` files; there is no setting for it (PowerToys 0.102). So Peek shows its own view, and
mdview cannot replace it. Press <kbd>Enter</kbd> in Peek to open the file in your default
app; make mdview that app (right-click a `.md` file > Open with > Choose another app > Always)
and Space, Enter lands in mdview.

Windows itself has no "press Space to preview"; that key belongs to Peek, QuickLook and
similar add-ons.

## Why it is small and fast

- The executable is under 2 MB. It uses the WebView2 runtime that ships with Windows 10 and 11
  instead of bundling a browser.
- Markdown is parsed in Rust by [comrak](https://github.com/kivikakk/comrak), a port of
  GitHub's own parser, and the page arrives already rendered.
- The heavy renderers are **not** in the executable. The page links to them and loads them
  asynchronously, each one only when a document needs it, and the WebView caches them:

  | Used for | Provider | Loaded when the document has |
  | --- | --- | --- |
  | Diagrams | [mermaid](https://mermaid.js.org) | a `mermaid` code block |
  | Math | [KaTeX](https://katex.org) | `$...$`, `$$...$$` or a `math` code block |
  | Code colours | [highlight.js](https://highlightjs.org) | a code block with a language |

  | Editing | [Milkdown Crepe](https://milkdown.dev) | you switch to edit mode |

  They come from the jsDelivr CDN (the editor from esm.sh). Without a network connection the
  document still renders; those blocks stay as plain text and edit mode is unavailable. To add
  a provider, see `PROVIDERS` in [`assets/app.js`](assets/app.js).

### Fast to open

Starting the web view is what takes time when a file opens: about half a second on an idle
PC, several seconds on a busy one. mdview does not make you wait for it.

**It draws the document itself, at once.** The window opens with the document already in
it, drawn natively (Direct2D), and you can read and scroll while the web view starts behind
it. The page loads there, out of sight.

**Plain Markdown stays that way.** Headings, text, lists, task lists, tables, quotes, alerts,
links and code blocks without a language need nothing a web page offers, so the native view
is the view: there is no switch-over at all. Links work in it, and so do the wheel, the
scroll bar and the keys.

**The page takes over when it is needed**, at the place you are reading:

- when the document has something only the page can show: a diagram, math, a code block
  with a language to colour, an image, raw HTML, a footnote. Until the page is ready these
  are boxes or plain text;
- when you do something only the page can do: drag to select text, double-click,
  right-click, press <kbd>Ctrl</kbd>+<kbd>E</kbd> or the Edit button, or another
  <kbd>Ctrl</kbd> key such as find, copy, print or zoom. That first press or drag brings the
  page; do it again to act on it.

The hand-over waits until the page has drawn itself at that place, so you never look at an
empty window. The two views are close, not identical: after a long scroll the text can land
a few pixels off.

### One process, a thread per window

The first launch stays as the one mdview process; later launches hand their file to it and
exit. That process keeps a hidden window ready, web view running, and shows the next file in
it. Every window runs on a thread of its own, so nothing one window does, starting its web
view above all, holds up scrolling, saving or opening in another.

Opening another file inside a window (a link, <kbd>Ctrl</kbd>+<kbd>O</kbd>, a dropped file)
reuses that window's web view the same way: the new document is drawn at once, and the page
follows if it is needed.

After the last window closes the process stays for two minutes, then exits. Nothing runs
when you are not using mdview, and nothing starts with Windows.

### Measuring startup

`mdview --timing` turns on a startup log: from then on every launch appends one line to
`%LOCALAPPDATA%\mdview\timing.log` with the milliseconds from process start to each step.
Delete the file to turn it off. Lines say `cold` (this launch started the process), `warm`
(it used the running process), `switch` (another file in the same window) or `spare` (how
long preparing the next hidden window took). `native` is when the document was drawn,
`painted` when the page behind it was ready, and then either `stays native` or `uncovered`,
when the page took over.

## Editing

mdview always opens in view mode. Press <kbd>Ctrl</kbd>+<kbd>E</kbd> or the **Edit** button
to switch; the editor is downloaded at that moment, not before.

You type Markdown and it turns into formatting as you go: `## ` starts a heading, `**bold**`
becomes bold, `- ` starts a list, <code>```</code> a code block. What has been rendered stays
rendered: a table is edited as a table, cell by cell, and never falls back to pipes and dashes.
Type `/` on an empty line for a menu of blocks, including tables.

<kbd>Ctrl</kbd>+<kbd>S</kbd> saves. Nothing is written until then; a dot on the button and in
the title marks unsaved changes, and closing the window or opening another file asks first.
Switching back to the view shows your edits, saved or not.

Saving writes the document back as Markdown in the editor's own consistent style, so the first
save of a hand-written file can reformat it without changing what it means: table columns are
padded, bare links become `<https://...>`. Front matter, alerts, footnotes, math and raw HTML
are kept. Raw HTML shows as its source text while editing.

## Keys

| Key | Action |
| --- | --- |
| <kbd>Ctrl</kbd>+<kbd>O</kbd> | Open a file |
| <kbd>Ctrl</kbd>+<kbd>E</kbd> | Switch between view and edit |
| <kbd>Ctrl</kbd>+<kbd>S</kbd> | Save (edit mode) |
| <kbd>Ctrl</kbd>+<kbd>F</kbd> | Find in page |
| <kbd>Ctrl</kbd>+<kbd>P</kbd> | Print or save as PDF |
| <kbd>Ctrl</kbd>+<kbd>+</kbd> / <kbd>-</kbd> / <kbd>0</kbd> | Zoom |
| <kbd>F5</kbd> | Reload |

Links to other Markdown files open in the same window; web links open in your browser.

## Safety

Raw HTML in a document is rendered, as on GitHub, but it cannot run scripts: the page's
content security policy admits only the viewer's own script. Documents can display local
images and media, and no other local files.

## Build

Needs Rust (MSVC toolchain).

```
cargo build --release
```

The result is `target\release\mdview.exe`, a single file with nothing to install, and
`mdview_preview.dll`, the preview handler. The installer embeds both, so it is built after them:

```
cargo build --release -p mdview-setup
```

GitHub Actions runs the same build on every push ([workflow](.github/workflows/build.yml)) and
keeps `mdview-setup.exe` and `mdview.exe` as the run's artifact. Pushing a tag such as `v0.3.0`
also publishes them as a release.
Try it on [`examples/showcase.md`](examples/showcase.md).

## Licence

[MIT](LICENSE). The bundled stylesheet is
[github-markdown-css](https://github.com/sindresorhus/github-markdown-css), also MIT
(see [`assets/THIRD-PARTY.md`](assets/THIRD-PARTY.md)).
