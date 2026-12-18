# Boardwright Theme Authoring Guide

Boardwright themes are pure server-rendered **MiniJinja** templates paired with self-hosted CSS/JS assets. Every custom theme can inherit from the built-in `default` theme so you only override the CSS tokens or specific templates you want to change.

---

## 1. Quick Start

Scaffold a child theme extending `default`:

```bash
boardwright theme init my-theme --out-dir ./themes --extends default
boardwright theme validate ./themes/my-theme
```

Directory layout:

```text
themes/
  my-theme/
    theme.toml         # Manifest (id, color_schemes, assets)
    assets/
      theme.css        # Semantic --bw-* token overrides (zero CDNs)
    macros/            # Optional: override macros/icons.html
    pages/             # Optional: override specific pages (e.g. board_index.html)
    partials/          # Optional: override partials (e.g. post_card.html)
    AGENTS.md          # Generated contract for AI coding assistants
```

> **Admin Safety Guarantee:** `/admin/*` routes always render using the built-in `default` theme. A broken custom theme can never lock administrators out of `/admin/themes`.

---

## 2. Manifest (`theme.toml`)

Inspect the authoritative JSON Schema anytime with `boardwright schema theme`.

```toml
id = "my-theme"
name = "My Community Theme"
version = "0.1.0"
author = "Forum Owner"
description = "Custom colors extending Boardwright Classic"
extends = "default"
engine_compat = "1"

color_schemes = ["midnight", "light", "dark"]
default_color_scheme = "midnight"

[assets]
stylesheets = ["assets/theme.css"]
scripts = []
```

- The directory name under `themes/` **must** match `id`.
- Stylesheets and scripts are loaded in inheritance order (`[parent -> child]`), so your `assets/theme.css` overrides `themes/default/assets/theme.css` automatically.
- **Zero third-party CDNs:** Never reference `https://` or `http://` scripts, stylesheets, or web fonts. Bundle all assets locally under `assets/`.

---

## 3. Core Semantic CSS Custom Properties (`--bw-*`)

Override these variables per `html[data-color-scheme="..."]` in `assets/theme.css` before copying HTML templates:

| Token | Purpose |
|---|---|
| `--bw-bg-page`, `--bw-bg-surface`, `--bw-bg-subtle`, `--bw-bg-elevated` | Page canvas, cards, and layered surfaces |
| `--bw-bg-header`, `--bw-bg-header-sub` | Top navigation bar and sub-bar |
| `--bw-bg-unread-tint`, `--bw-bg-row-hover` | Unread topic/board row tint and hover state |
| `--bw-border-subtle`, `--bw-border-strong` | Hairline dividers and control outlines |
| `--bw-text-primary`, `--bw-text-secondary`, `--bw-text-muted`, `--bw-text-header` | Body and header typography hierarchy |
| `--bw-accent`, `--bw-accent-hover`, `--bw-accent-soft` | Primary links, buttons, and focus/unread accents |
| `--bw-danger`, `--bw-warning`, `--bw-success`, `--bw-info` | Status badges and alert tones |
| `--bw-quote-bg`, `--bw-quote-border`, `--bw-code-bg`, `--bw-code-border` | Quoted blocks and syntax/code blocks |
| `--bw-font-sans`, `--bw-font-mono` | Self-hosted or system font stacks |
| `--bw-container-max`, `--bw-author-col-width`, `--bw-radius-sm`, `--bw-radius-md` | Layout geometry |

---

## 4. Template Helpers & Progressive-Enhancement Hooks

When overriding MiniJinja templates, always use the built-in URL helpers so subpath deployments (`site.base_path = "/forum"`) work transparently:

- `{{ url_for('/topics/' ~ topic.id) }}` — application routes
- `{{ asset_url('theme.css') }}` — default theme assets
- `{{ theme_asset_url('my-theme', 'assets/logo.svg') }}` — theme-scoped assets

Preserve `data-bw-*` attributes from `themes/default/` (such as `data-bw-composer`, `data-bw-collapse-toggle`, `data-bw-sse-url`, `data-bw-local-time`, `data-bw-live-pill`) so Boardwright's progressive-enhancement JS continues working.

---

## 5. Validation & Live Reload

Run the deterministic validator locally before deploying:

```bash
boardwright theme validate ./themes/my-theme --themes-dir ./themes
```

The validator checks `theme.toml`, inheritance chains, MiniJinja compilation, forbidden external CDN URLs, and missing `data-bw-*` hooks. In a running instance, reload disk themes without restarting via **Admin → Themes → Reload Themes from Disk**.

