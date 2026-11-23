---
title: front matter is hidden
---

# mdview showcase

A tour of what renders. Edit this file while it is open: the view follows.

## Text

**Bold**, *italic*, ~~strikethrough~~, `inline code`, <kbd>Ctrl</kbd>+<kbd>O</kbd>, H<sub>2</sub>O,
x<sup>2</sup>, an autolink https://github.com, an emoji :rocket:, and a footnote[^1].

> [!NOTE]
> Alerts work the way they do on GitHub.

> [!WARNING]
> So do warnings.

- [x] Task lists
- [ ] With open items
  1. Nested
  2. Ordered

<details>
<summary>Raw HTML: a collapsed section</summary>

Hidden until opened.

</details>

## Table

| Feature | Where it runs | Loaded |
| :-- | :-: | --: |
| Markdown parsing | Rust (comrak) | always |
| Syntax colours | highlight.js | on demand |
| Math | KaTeX | on demand |
| Diagrams | mermaid | on demand |

## Code

```rust
fn main() {
    let greeting = "hello";
    println!("{greeting}, world: {}", 6 * 7);
}
```

```json
{ "name": "mdview", "small": true, "fast": true }
```

## Math

Inline $e^{i\pi} + 1 = 0$ and $`\sqrt{a^2 + b^2}`$, and a block:

$$
\int_{-\infty}^{\infty} e^{-x^2}\,dx = \sqrt{\pi}
$$

```math
\sum_{k=1}^{n} k = \frac{n(n+1)}{2}
```

## Diagrams

```mermaid
flowchart LR
    A[file.md] -->|comrak| B(HTML)
    B --> C{needs extras?}
    C -->|no| D[shown]
    C -->|yes| E[fetch provider] --> D
```

```mermaid
sequenceDiagram
    participant U as You
    participant V as mdview
    U->>V: save file
    V-->>U: view refreshes
```

## Images and links

![logo](logo.svg)

Jump to [the table](#table), open [the readme](../README.md) in this window, or
[a web page](https://github.github.com/gfm/) in your browser.

[^1]: Footnotes link back to where they came from.
