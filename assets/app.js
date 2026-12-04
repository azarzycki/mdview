// Page-side logic. Heavy renderers (mermaid, KaTeX, highlight.js) are not part of the
// executable: each is fetched from the CDN the first time a document needs it. The same
// goes for the editor, which is fetched when edit mode is first switched on.
(() => {
  const CDN = 'https://cdn.jsdelivr.net/npm/';
  const PROVIDERS = {
    mermaid: () => import(CDN + 'mermaid@11/dist/mermaid.esm.min.mjs').then(m => m.default),
    hljs: () => {
      style('@highlightjs/cdn-assets@11/styles/github.min.css', '(prefers-color-scheme: light)');
      style('@highlightjs/cdn-assets@11/styles/github-dark.min.css', '(prefers-color-scheme: dark)');
      return import(CDN + '@highlightjs/cdn-assets@11/es/highlight.min.js').then(m => m.default);
    },
    editor: () => {
      const theme = '@milkdown/crepe@7.23.0/lib/theme/';
      style(theme + 'common/style.css');
      style(theme + 'frame/style.css', '(prefers-color-scheme: light)');
      style(theme + 'frame-dark/style.css', '(prefers-color-scheme: dark)');
      // From esm.sh, which serves one shared copy of each dependency. jsDelivr's module
      // build loads ProseMirror twice, and the editor then refuses to start.
      const from = 'https://esm.sh/@milkdown/';
      return Promise.all([import(from + 'crepe@7.23.0'), import(from + 'kit@7.23.0/core')])
        .then(([crepe, core]) => ({ Crepe: crepe.Crepe, options: core.remarkStringifyOptionsCtx }));
    },
    katex: () => {
      style('katex@0.16/dist/katex.min.css');
      return script('katex@0.16/dist/katex.min.js').then(() => window.katex);
    },
  };

  const root = document.getElementById('content');
  const dark = matchMedia('(prefers-color-scheme: dark)');
  const pending = {};
  const diagrams = new Map(); // theme + source -> rendered SVG, so live reloads do not flicker
  let source = root.innerHTML;
  let generation = 0;
  let diagramId = 0;

  function style(path, media) {
    const link = document.createElement('link');
    link.rel = 'stylesheet';
    link.href = CDN + path;
    if (media) link.media = media;
    document.head.append(link);
  }

  function script(path) {
    return new Promise((resolve, reject) => {
      const el = document.createElement('script');
      el.src = CDN + path;
      el.onload = resolve;
      el.onerror = () => reject(new Error('failed to load ' + path));
      document.head.append(el);
    });
  }

  // Loads a provider once; a failed load (offline) is retried on the next render.
  function provider(name) {
    return (pending[name] ??= PROVIDERS[name]().catch(err => {
      delete pending[name];
      throw err;
    }));
  }

  function fail(el, err) {
    el.classList.add('render-error');
    el.title = String((err && err.message) || err);
  }

  async function highlight(blocks, gen) {
    if (!blocks.length) return;
    const hljs = await provider('hljs');
    if (gen !== generation) return;
    for (const pre of blocks) {
      const code = pre.firstElementChild;
      const lang = pre.getAttribute('lang').toLowerCase();
      if (!code || !hljs.getLanguage(lang)) continue;
      code.classList.add('language-' + lang);
      hljs.highlightElement(code);
    }
  }

  async function math(nodes, gen) {
    if (!nodes.length) return;
    const katex = await provider('katex');
    if (gen !== generation) return;
    for (const el of nodes) {
      const display = el.dataset.mathStyle === 'display';
      const target = el.tagName === 'PRE' ? document.createElement('div') : el;
      try {
        katex.render(el.textContent, target, { displayMode: display, throwOnError: false });
        if (target !== el) el.replaceWith(target);
      } catch (err) {
        fail(el, err);
      }
    }
  }

  function showDiagram(pre, svg) {
    const box = document.createElement('div');
    box.className = 'mermaid';
    box.innerHTML = svg;
    pre.replaceWith(box);
  }

  async function diagram(blocks, gen) {
    const theme = dark.matches ? 'dark' : 'default';
    const todo = [];
    for (const pre of blocks) {
      const svg = diagrams.get(theme + pre.textContent);
      if (svg) showDiagram(pre, svg);
      else todo.push(pre);
    }
    if (!todo.length) return;
    const mermaid = await provider('mermaid');
    mermaid.initialize({ startOnLoad: false, securityLevel: 'strict', theme });
    for (const pre of todo) {
      if (gen !== generation) return;
      const text = pre.textContent;
      const id = 'mmd' + diagramId++;
      try {
        const { svg } = await mermaid.render(id, text);
        diagrams.set(theme + text, svg);
        if (gen === generation) showDiagram(pre, svg);
      } catch (err) {
        fail(pre, err);
        document.getElementById('d' + id)?.remove();
        document.getElementById(id)?.remove();
      }
    }
  }

  function enhance() {
    const gen = ++generation;
    const code = [], charts = [];
    const formulas = [...root.querySelectorAll('span[data-math-style], code[data-math-style]')];
    for (const pre of root.querySelectorAll('pre[lang]')) {
      const lang = pre.getAttribute('lang').toLowerCase();
      if (lang === 'mermaid') charts.push(pre);
      else if (lang === 'math') formulas.push(pre);
      else code.push(pre);
    }
    for (const job of [highlight(code, gen), math(formulas, gen), diagram(charts, gen)]) {
      job.catch(err => console.warn('mdview:', err));
    }
  }

  // Called by the host when the file on disk changes.
  window.mdviewUpdate = html => {
    source = html;
    root.innerHTML = html;
    enhance();
  };

  dark.addEventListener('change', () => window.mdviewUpdate(source));

  document.addEventListener('click', e => {
    const a = e.target.closest && e.target.closest('a[href]');
    if (!a || !root.contains(a)) return;
    e.preventDefault();
    const href = a.getAttribute('href');
    if (href.startsWith('#')) {
      let id = href.slice(1);
      try { id = decodeURIComponent(id); } catch {}
      const target = document.getElementById(id) || document.getElementsByName(id)[0];
      if (target) target.scrollIntoView();
      else if (!id) scrollTo(0, 0);
    } else {
      window.ipc.postMessage('open:' + a.href);
    }
  });

  document.addEventListener('keydown', e => {
    if (e.ctrlKey && !e.altKey && !e.shiftKey && e.key.toLowerCase() === 'o') {
      e.preventDefault();
      window.ipc.postMessage('pick');
    }
  });

  enhance();

  // ---- Edit mode -------------------------------------------------------------------
  // Off until the user switches it on; only then is the editor fetched. It is a
  // WYSIWYG Markdown editor: typed syntax turns into formatting and stays rendered.
  const toggle = document.getElementById('toggle');
  const editorRoot = document.getElementById('editor');
  const edit = {
    on: false,       // edit mode is showing
    crepe: null,     // the editor instance, kept while the page lives
    frontMatter: '', // YAML front matter, kept aside because the editor would mangle it
    baseline: '',    // editor output that matches what is on disk
    disk: '',        // file text the editor was loaded from or last saved
    saving: null,    // { baseline, disk } of a save the host has not confirmed yet
    dirty: false,
    timer: 0,
  };
  const unix = text => text.replace(/\r\n/g, '\n');

  // The editor escapes the brackets of GitHub alerts ("> [!NOTE]"); put them back.
  function editorText() {
    const body = edit.crepe.getMarkdown()
      .replace(/^((?:>\s*)+)\\?\[!(NOTE|TIP|IMPORTANT|WARNING|CAUTION)\\?\]/gim, '$1[!$2]');
    return edit.frontMatter + body;
  }

  function label(text) {
    if (!toggle) return;
    toggle.textContent = text || (edit.on ? 'View' : 'Edit');
    toggle.classList.toggle('dirty', edit.dirty);
  }

  function setDirty(dirty) {
    clearTimeout(edit.timer);
    if (dirty) {
      // Hand the text to the host shortly after typing stops, so it can offer to save on close.
      edit.timer = setTimeout(() => window.ipc.postMessage('draft:' + editorText()), 400);
    } else if (edit.dirty) {
      window.ipc.postMessage('clean');
    }
    edit.dirty = dirty;
    label();
  }

  // Mermaid blocks get a live preview under their source, drawn by the same provider.
  function previewDiagram(language, text) {
    if (language !== 'mermaid' || !text.trim()) return null;
    const box = document.createElement('div');
    box.className = 'mermaid';
    const theme = dark.matches ? 'dark' : 'default';
    const cached = diagrams.get(theme + text);
    if (cached) {
      box.innerHTML = cached;
    } else {
      provider('mermaid').then(async mermaid => {
        mermaid.initialize({ startOnLoad: false, securityLevel: 'strict', theme });
        const id = 'mmd' + diagramId++;
        try {
          const { svg } = await mermaid.render(id, text);
          diagrams.set(theme + text, svg);
          box.innerHTML = svg;
        } catch (err) {
          box.textContent = String((err && err.message) || err);
          document.getElementById('d' + id)?.remove();
          document.getElementById(id)?.remove();
        }
      }).catch(err => { box.textContent = String(err.message || err); });
    }
    return box;
  }

  async function mount({ Crepe, options }, text) {
    if (edit.crepe) {
      const old = edit.crepe;
      edit.crepe = null;
      await old.destroy();
    }
    editorRoot.textContent = '';
    const front = text.match(/^---[ \t]*\r?\n[\s\S]*?\r?\n---[ \t]*(?:\r?\n)*/);
    edit.frontMatter = front ? front[0] : '';
    edit.disk = text;
    const crepe = new Crepe({
      root: editorRoot,
      defaultValue: text.slice(edit.frontMatter.length),
      // No image blocks: they overwrite an image's alt text with its display size.
      features: {
        [Crepe.Feature.AI]: false,
        [Crepe.Feature.TopBar]: false,
        [Crepe.Feature.ImageBlock]: false,
      },
      featureConfigs: { [Crepe.Feature.CodeMirror]: { renderPreview: previewDiagram } },
    });
    // Write lists and rules the way GitHub documents usually have them.
    crepe.editor.config(ctx => ctx.update(options, o => ({ ...o, bullet: '-', rule: '-' })));
    crepe.on(listener => listener.markdownUpdated((_, markdown) => {
      if (edit.crepe === crepe) setDirty(markdown !== edit.baseline);
    }));
    await crepe.create();
    edit.baseline = crepe.getMarkdown();
    edit.crepe = crepe;
    setDirty(false);
  }

  const readFile = () => fetch('/raw', { cache: 'no-store' }).then(r => {
    if (!r.ok) throw new Error('cannot read the file');
    return r.text();
  });

  async function setMode(on) {
    if (!toggle || on === edit.on) return;
    if (on && !edit.crepe) {
      label('Loading…');
      toggle.disabled = true;
      try {
        const [editor, text] = await Promise.all([provider('editor'), readFile()]);
        await mount(editor, text);
      } catch (err) {
        console.warn('mdview:', err);
        toggle.title = 'The editor could not be loaded: ' + ((err && err.message) || err);
        label('Edit unavailable');
        setTimeout(label, 4000);
        return;
      } finally {
        toggle.disabled = false;
      }
    }
    edit.on = on;
    toggle.title = 'Ctrl+E';
    document.body.classList.toggle('editing', on);
    // Back in the view: show the edits even though they are not saved yet.
    if (!on && edit.dirty) window.ipc.postMessage('preview:' + editorText());
    label();
    scrollTo(0, 0);
  }

  function save() {
    if (!edit.crepe || !edit.dirty || edit.saving) return;
    const disk = editorText();
    edit.saving = { baseline: edit.crepe.getMarkdown(), disk };
    label('Saving…');
    window.ipc.postMessage('save:' + disk);
  }

  // The host reports whether the save reached the disk.
  window.mdviewSaved = ok => {
    const saving = edit.saving;
    edit.saving = null;
    if (!saving || !edit.crepe) return;
    if (ok) {
      edit.baseline = saving.baseline;
      edit.disk = saving.disk;
      edit.dirty = false; // the host already dropped its draft
      setDirty(edit.crepe.getMarkdown() !== edit.baseline);
    } else {
      label();
    }
  };

  // The file changed on disk: the view is already updated; bring an untouched editor along.
  const showUpdate = window.mdviewUpdate;
  window.mdviewUpdate = html => {
    showUpdate(html);
    if (!edit.crepe || edit.dirty || edit.saving) return;
    readFile().then(text => {
      if (edit.crepe && !edit.dirty && unix(text) !== unix(edit.disk)) {
        return provider('editor').then(editor => mount(editor, text));
      }
    }).catch(err => console.warn('mdview:', err));
  };

  if (toggle) toggle.addEventListener('click', () => setMode(!edit.on));

  document.addEventListener('keydown', e => {
    const key = e.key.toLowerCase();
    const ctrl = e.ctrlKey && !e.altKey && !e.shiftKey;
    if (ctrl && key === 'e') {
      e.preventDefault();
      setMode(!edit.on);
    } else if (ctrl && key === 's') {
      e.preventDefault();
      save();
    } else if (edit.dirty && (key === 'f5' || (e.ctrlKey && key === 'r'))) {
      e.preventDefault(); // a reload would throw the unsaved edits away
    }
  }, true);

  // A fresh page holds no edits; tell the host in case the last one did.
  window.ipc.postMessage('clean');

  // Which load of the page this is: the host numbers them, and ignores word from old ones.
  const serial = location.search.slice(1);

  // The host shows the document drawn natively over this page, and the reader may have
  // scrolled there. When the page is to take over, put the element that starts on source
  // line `line` (or the nearest one before it) where they were reading: the point `part` of
  // the way through it comes a quarter of the way down the window. Line 0: stay at the top.
  // `edit` goes on to edit mode. The host uncovers the page when it hears `anchored`.
  window.mdviewAnchor = (line, part, edit) => {
    if (line) {
      let best = null, bestLine = 0, leaf = false;
      for (const el of document.querySelectorAll('.markdown-body [data-sourcepos]')) {
        const at = parseInt(el.dataset.sourcepos, 10);
        const isLeaf = /^(P|H[1-6]|PRE|TABLE|HR)$/.test(el.tagName);
        if (at <= line && (at > bestLine || (at === bestLine && isLeaf && !leaf))) {
          best = el; bestLine = at; leaf = isLeaf;
        }
      }
      if (best) {
        const box = best.getBoundingClientRect();
        window.scrollTo({ top: window.scrollY + box.top + box.height * part - window.innerHeight / 4, behavior: 'instant' });
      }
    }
    // Not before the scrolled page is on the screen. A frame is not started while the one
    // before it waits to be drawn, so by the third the first is out. The timer is for a
    // page that gets no frames.
    let frames = 3, told = false;
    const tell = () => {
      if (told) return;
      told = true;
      window.ipc.postMessage('anchored:' + serial);
      if (edit) setMode(true);
    };
    const frame = () => (--frames > 0 ? requestAnimationFrame(frame) : tell());
    requestAnimationFrame(frame);
    setTimeout(tell, 400);
  };

  // Report the first paint: the host waits for it to show the page, and times the launch
  // (`mdview --timing`).
  new PerformanceObserver((list, observer) => {
    const paint = list.getEntriesByName('first-contentful-paint')[0];
    if (!paint) return;
    observer.disconnect();
    const ready = performance.getEntriesByType('navigation')[0].domContentLoadedEventEnd;
    window.ipc.postMessage(`painted:${serial}:ready ${Math.round(ready)}, painted ${Math.round(paint.startTime)}`);
  }).observe({ type: 'paint', buffered: true });
})();
