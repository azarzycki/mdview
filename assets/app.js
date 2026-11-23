// Page-side logic. Heavy renderers (mermaid, KaTeX, highlight.js) are not part of the
// executable: each is fetched from the CDN the first time a document needs it.
(() => {
  const CDN = 'https://cdn.jsdelivr.net/npm/';
  const PROVIDERS = {
    mermaid: () => import(CDN + 'mermaid@11/dist/mermaid.esm.min.mjs').then(m => m.default),
    hljs: () => {
      style('@highlightjs/cdn-assets@11/styles/github.min.css', '(prefers-color-scheme: light)');
      style('@highlightjs/cdn-assets@11/styles/github-dark.min.css', '(prefers-color-scheme: dark)');
      return import(CDN + '@highlightjs/cdn-assets@11/es/highlight.min.js').then(m => m.default);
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
    if (!a) return;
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
})();
