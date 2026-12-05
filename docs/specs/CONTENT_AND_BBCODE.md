# 04 — Content Rendering, Clean-Room `bw-bbcode` & Media Specification

This specification defines Boardwright's dual-format content rendering pipelines (`smf_bbcode` and `markdown`), the clean-room `bw-bbcode` parser (a core **Wave 0** deliverable), `ammonia` HTML sanitization rules, plaintext extraction for PostgreSQL FTS, `@mention` extraction, and attachment/avatar storage via `BlobStore`.

---

## 1. Content Pipeline Overview & Caching

### 1.1 Dual Formats & Lossless Preservation
Every post, PM message, and user signature records:
- `body_raw` (`TEXT`): Stored verbatim as submitted or imported. Never silently mutated.
- `body_format` (`'smf_bbcode'` | `'markdown'`): Explicitly governs how `body_raw` is parsed. Editing a post keeps its existing `body_format`.
- `body_html_cache` (`TEXT`) + `render_version` (`INTEGER`): Sanitized HTML cached in PostgreSQL.

**Rendering & Re-Render Lifecycle:**
1. On post/PM creation, edit, or live preview (`POST /composer/preview`), the content pipeline produces sanitized HTML and stores `(body_html_cache, render_version = CURRENT_RENDER_VERSION)`.
2. On post read, if `post.render_version < CURRENT_RENDER_VERSION`, the handler renders on the fly (or serves stale cache while enqueueing/updating lazily) and updates `body_html_cache` + `render_version` without altering `body_raw`.
3. `boardwright maintain rerender-posts` (and Admin Maintenance UI) batch re-renders all posts whose `render_version < CURRENT_RENDER_VERSION`.
4. **Plugin Hook Stage (`on_post_rendered`):** Safe link/media embed enrichment (`bw-embeds`) runs as a bounded post-sanitization / re-sanitized transform over link cards, keeping core rendering pure in `bw-bbcode` and `bw-core`.

### 1.2 SMF Historical Storage Quirks (`<br />` & HTML Entities)
When SMF stores posts in `{prefix}messages.body`, line breaks are commonly serialized as literal `<br />` / `<br>` tags and characters such as `"`, `'`, `&`, `<`, `>`, and non-breaking spaces are stored as HTML entities (`&quot;`, `&#039;`, `&#39;`, `&amp;`, `&lt;`, `&gt;`, `&nbsp;`).

To render imported SMF posts faithfully without double-escaping or double-decoding XSS:
1. **Normalize SMF storage artifacts *before* BBCode tokenization** (when `smf_entity_decode = true`, enabled for `smf_bbcode` content):
   - Convert literal `<br />`, `<br/>`, and `<br>` sequences (case-insensitive) to `\n`.
   - Decode standard HTML character references **once** in a single pass (`&quot;` → `"`, `&#039;` / `&#39;` / `&apos;` → `'`, `&nbsp;` → U+00A0, `&lt;` → `<`, `&gt;` → `>`, `&amp;` → `&`, numeric `&#DEC;` / `&#xHEX;` within valid Unicode scalar values excluding control chars other than `\t`, `\n`, `\r`).
   - Do **not** re-decode entities after tokenization!
2. **Escape all literal text nodes during HTML emission:** Any `<`, `>`, `&`, `"`, `'` inside text nodes or `[code]`/`[html]`/`[nobbc]` blocks is HTML-escaped cleanly (`&lt;`, `&gt;`, `&amp;`, `&quot;`, `&#39;`).
3. **Final `ammonia` pass:** Every rendered HTML document still passes through `ammonia` as defense-in-depth.

---

## 2. Clean-Room `bw-bbcode` Specification (Wave 0 Deliverable)

`bw-bbcode` is an independent, clean-room Rust crate with zero PHP lineage. It compiles standalone (no database or web framework dependencies) so it can be unit-tested, fuzzed, and invoked directly by `boardwright audit smf` in Wave 0.

### 2.1 Hard Safety & Performance Guarantees
- **Zero Panics:** Must never panic on arbitrary UTF-8 strings, broken surrogate/numeric entities, truncated tags, or invalid attributes.
- **O(n) Single-Pass Lexing / Parsing:** Zero backtracking regular expressions.
- **DoS Bounds (Configurable, Safe Defaults):**
  - `max_input_bytes`: `512 KiB` default for new posts (audit mode can inspect larger historical posts up to `4 MiB` cleanly).
  - `max_nesting_depth`: `32` open tag frames; deeper opening tags degrade to literal escaped text instead of growing the stack.
  - `max_ast_nodes`: `50_000` nodes per document; once exceeded, remaining content emits as escaped literal text.
- **Corpus Diagnostics Mode (`parse_with_diagnostics`):**
  - Used by `boardwright audit smf` in Wave 0 to stream hundreds of thousands of posts and emit:
    - `tag_counts: BTreeMap<String, u64>` (frequency of recognized tags)
    - `unknown_tags: BTreeMap<String, u64>` (unrecognized `[foo]` tags seen in corpus)
    - `malformed_nesting_count: u64` (unclosed tags, mismatched closes, orphan closing tags)
    - `html_br_count: u64` & `html_entity_count: u64`
    - `external_http_img_count: u64` & `attach_tag_count: u64`

### 2.2 Complete SMF 2.0 / 2.1 BBCode Tag Catalog

Tag names are matched **case-insensitively** (`[B]`, `[Quote]`, `[URL=...]`). Attribute values may be unquoted (`[color=red]`), double-quoted (`[quote author="Ada Lovelace"]`), or single-quoted (`[font='Courier New']`).

#### Inline Formatting
| Tag | Syntax Variants | Validation / Rules | HTML Output |
|---|---|---|---|
| `b`, `i`, `u`, `s` | `[b]...[/b]`, `[i]...[/i]`, `[u]...[/u]`, `[s]...[/s]` | Standard inline | `<strong>`, `<em>`, `<u>`, `<s>` |
| `sub`, `sup`, `tt` | `[sub]...[/sub]`, `[sup]...[/sup]`, `[tt]...[/tt]` | Standard inline | `<sub>`, `<sup>`, `<code>` |
| `color` | `[color=red]`, `[color=#ff00aa]` | Accept CSS named colors (`[a-zA-Z]{3,20}`) or `#rgb` / `#rrggbb` / `#rrggbbaa`. Reject invalid values as plain span. | `<span style="color: ...">` |
| `size` | `[size=1..7]`, `[size=12pt]`, `[size=14px]`, `[size=120%]` | Map legacy SMF `1..7` scale (`1→0.7em`, `2→0.85em`, `3→1em`, `4→1.15em`, `5→1.4em`, `6→1.8em`, `7→2.2em`). Clamp explicit `pt` (`8..36`), `px` (`10..48`), `%` (`70..250`), `em` (`0.7..2.5`). Reject arbitrary CSS. | `<span style="font-size: ...">` |
| `font` | `[font=monospace]`, `[font=Georgia, serif]` | Allow only `[A-Za-z0-9 ,'-]{1,64}` (no `;`, `:`, `(`, `)`, `url(...)`). | `<span style="font-family: ...">` |

#### Alignment & Layout
| Tag | Syntax Variants | Validation / Rules | HTML Output |
|---|---|---|---|
| `left`, `center`, `right`, `justify` | `[center]...[/center]` | Block wrapper | `<div class="bw-align-left\|center\|right\|justify">...</div>` |
| `ltr`, `rtl` | `[rtl]...[/rtl]` | Directional block/span | `<div dir="ltr\|rtl">...</div>` |
| `hr` | `[hr]` (self-closing) | No closing tag required | `<hr>` |
| `br` | `[br]` (self-closing) | No closing tag required | `<br>` |
| `pre` | `[pre]...[/pre]` | Preserves whitespace, allows safe inline formatting | `<pre class="bw-pre">...</pre>` |

#### Links, Attachments & Media
| Tag | Syntax Variants | Validation / Rules | HTML Output |
|---|---|---|---|
| `url` | `[url]https://...[/url]`, `[url=https://...]label[/url]` | Allow `https://`, `http://`, or safe relative `/...` paths only. Reject `javascript:`, `data:`, `vbscript:` (render as escaped text). External links add `target="_blank" rel="noopener noreferrer ugc"`. | `<a href="..." ...>...</a>` |
| `iurl` | `[iurl]...[/iurl]`, `[iurl=...]label[/iurl]` | Same URL scheme safety as `[url]`; opens in same tab (no `target="_blank"`). | `<a href="...">...</a>` |
| `email` | `[email]a@b.com[/email]`, `[email=a@b.com]Name[/email]` | Validate basic email syntax (no whitespace, newlines, or control chars). | `<a href="mailto:...">...</a>` |
| `ftp` | `[ftp]ftp://...[/ftp]`, `[ftp=...]label[/ftp]` | Allow `ftp://` scheme only. | `<a href="ftp://..." rel="noopener noreferrer ugc">...</a>` |
| `img` | `[img]https://...[/img]`, `[img width=400 height=300 alt=desc]url[/img]` | Clamp `width`/`height` (`1..=4096`). **Scheme policy:** `https://` renders `<img src="..." loading="lazy" referrerpolicy="no-referrer" alt="...">`. Legacy `http://` renders as `<a href="..." rel="noopener noreferrer ugc">[External Image: url]</a>` by default (configurable via `content.allow_http_images`). | `<img>` (or safe `<a>` link) |
| `attach` | `[attach]42[/attach]`, `[attach=42]`, `[attach id=42 type=thumb\|image\|file width=300 align=left\|center\|right]` | **Strict Post-Ownership Check:** Verify `id` belongs to the current post's attached `attachments` rows (passed in `RenderContext`). If missing or owned by another post, render `[Attachment #42 unavailable]`—never allow cross-post IDOR! Valid images emit `<figure class="bw-inline-attach">...<img src="{base_path}/attachments/{id}" ...></figure>` with `data-bw-lightbox`. Non-images emit a clean file card link. | `<figure>` / `<a>` |

#### Quotes
| Tag | Syntax Variants | Validation / Rules | HTML Output |
|---|---|---|---|
| `quote` | `[quote]...[/quote]`, `[quote=Author]...[/quote]`, `[quote author="Name" link=topic=12.msg34#msg34 date=1700000000]...[/quote]`, `[quote author=Name link=msg=34 date=...]...[/quote]`, `[quote author=Name post=34 date=...]...[/quote]` | Parse `author`, `link`, and `date` (Unix epoch integer or ISO-8601). Extract post ID from `link=msg=34`, `link=topic=X.msg34...`, `link=/posts/34`, or `post=34` to resolve internal `/posts/{id}` link. Emit `data-quote-author="{escaped_author}"` (and `data-quote-post-id="{id}"` when resolved) for User Ignore quote collapsing and styling. | `<blockquote class="bw-quote" data-quote-author="..." data-quote-post-id="..."><header class="bw-quote-header">...</header><div class="bw-quote-body">...</div></blockquote>` |

#### Code & Verbatim Blocks
| Tag | Syntax Variants | Validation / Rules | HTML Output |
|---|---|---|---|
| `code` | `[code]...[/code]`, `[code=rust]...[/code]`, `[code lang=sql]...[/code]` | **Verbatim scanner:** Inside `[code]`, BBCode tags, `[url]`, autolinks, and smileys are **not** parsed; text is HTML-escaped verbatim until matching `[/code]`. Language token sanitized to `[a-z0-9_+-]{1,24}`. | `<div class="bw-code-block" data-lang="..."><div class="bw-code-header"><span>lang</span><button type="button" data-bw-copy-code>Copy</button></div><pre class="bw-code"><code>...</code></pre></div>` |
| `nobbc` | `[nobbc]...[/nobbc]` | **Verbatim scanner:** Emits inner content as escaped literal text without parsing inner tags or smileys. | Escaped literal text |
| `html` | `[html]...[/html]` | **Verbatim scanner:** By default (`content.html_bbcode_mode = "escape"`), emits as `<pre class="bw-code" data-lang="html"><code>...</code></pre>`. Never renders raw `<script>` or un-sanitized HTML. | `<pre><code>...</code></pre>` |

#### Lists & Tables
| Tag | Syntax Variants | Validation / Rules | HTML Output |
|---|---|---|---|
| `list` | `[list]...[/list]`, `[list type=decimal\|upper-roman\|lower-alpha\|circle\|square]` | Validate `type` against safe CSS `list-style-type` allowlist. Emit `<ol>` for ordered types, `<ul>` otherwise. | `<ul>` or `<ol>` |
| `li`, `*` | `[li]...[/li]`, `[*]item text` (both SMF `[li]` and classic `[*]` until next `[*]` or `[/list]`) | Normalize implicit `[*]` items cleanly without breaking unclosed list items. | `<li>...</li>` |
| `table`, `tr`, `td`, `th` | `[table]`, `[tr]`, `[td]`, `[th]` (with optional `colspan`/`rowspan` clamped `1..=50`) | Tables automatically wrap in `<div class="bw-table-wrap"><table class="bw-table">...</table></div>`. Orphan `td`/`tr` outside `[table]` degrade cleanly without corrupting page layout! | Wrapped `<table class="bw-table">` |

#### Spoilers, Semantic & Legacy Tags
| Tag | Syntax Variants | Validation / Rules | HTML Output |
|---|---|---|---|
| `spoiler` | `[spoiler]...[/spoiler]`, `[spoiler=Title]...[/spoiler]` | Semantic, accessible, works with zero JS! | `<details class="bw-spoiler" data-bw-spoiler><summary>Spoiler[: Title]</summary><div class="bw-spoiler-body">...</div></details>` |
| `abbr`, `acronym` | `[abbr=Full Text]Short[/abbr]` | Escaped `title` attribute | `<abbr title="...">...</abbr>` |
| `me` | `[me=Author]waves[/me]` | Action line styling | `<div class="bw-action-me">* <strong>Author</strong> waves</div>` |
| `flash`, `move`, `marquee`, `glow`, `shadow` | Deprecated SMF 2.0/2.1 tags | `[flash]` degrades to safe link (or `[Removed Flash embed]`); `[move]`/`[marquee]`/`[glow]`/`[shadow]` unwrap inner text safely without `<marquee>` or weird CSS filters. | Safe text / link |
| **Unknown tags** | `[custom_mod]...[/custom_mod]` | **Never drop text silently.** Emit literal escaped `[custom_mod]...[/custom_mod]` and record `"custom_mod"` in `CorpusDiagnostics.unknown_tags`. | Escaped literal text |

### 2.3 Malformed Nesting & Unclosed Tag Recovery
Real multi-year forum corpora contain plenty of broken BBCode (`[b][i]hello[/b]`, unclosed `[color=red]`, unclosed `[quote]`, `[/b]` with no opener). `bw-bbcode` handles them deterministically via a typed tag-frame stack:
1. **Unclosed tags at EOF:** Auto-close any open frames cleanly in LIFO order before returning HTML.
2. **Crossed inline tags (`[b][i]text[/b]`):** Close inner inline frames (`[/i]`) up to `[b]`, close `[b]`, and optionally re-open `[i]` if safe inline—or cleanly unwind up to the matching frame without emitting broken HTML.
3. **Block-Boundary Isolation:** Closing a block container (`[/quote]`, `[/td]`, `[/th]`, `[/tr]`, `[/table]`, `[/list]`, `[/spoiler]`) automatically closes any unclosed inline formatting frames (`[b]`, `[color]`, `[size]`, `[url]`) opened inside that block so a stray `[color=red]` inside a quote can **never** bleed into the rest of the post or page!
4. **Orphan closing tags (`[/quote]` with no matching open `[quote]`):** Emit as literal escaped text `[/quote]` and increment `malformed_nesting_count`.
5. **Unclosed `[code]` / `[nobbc]`:** If `[code]` reaches EOF without `[/code]`, treat up to EOF as the code block (or fall back safely) and record `malformed_nesting_count`.

### 2.4 Auto-Linkification & Smileys
- **Auto-Linkification:** Scan plain text nodes (strictly skipping inside `[url]`, `[iurl]`, `[img]`, `[code]`, `[nobbc]`, `[html]`) for `https://` and `http://` URLs. Trim trailing sentence punctuation (`.`, `,`, `;`, `:`, `!`, `?`, unmatched `)`) cleanly and wrap as `<a href="..." target="_blank" rel="noopener noreferrer ugc">`.
- **Smileys:** Longest-match replacement against active `smileys` table entries (`code` → `<img class="bw-smiley" src="{base_path}/assets/smileys/{filename}" alt="{escaped_code}" title="{escaped_desc}">` or theme smiley override). Require whitespace/start-of-line boundary before smiley codes when alphanumeric/colon-less so URLs (`https://`), timestamps (`12:30`), and code paths (`C:\`) are never mangled. Skipped inside `[code]`, `[nobbc]`, `[html]`, and `[url]` attributes.

---

## 3. Markdown Pipeline (`body_format = 'markdown'`)

New posts default to `markdown` (configurable site-wide and per-user when allowed).
- **Parser:** `pulldown-cmark` with `ENABLE_TABLES`, `ENABLE_STRIKETHROUGH`, `ENABLE_TASKLISTS`, and `ENABLE_AUTOLINK` enabled.
- **Raw HTML Events:** `Event::Html(...)` and `Event::InlineHtml(...)` are **escaped as literal text**, never passed through as raw HTML (consistent with our zero-raw-HTML XSS rule).
- **Boardwright Compatibility Extensions (Pre/Post-Pass):**
  - Attributed quote blocks: Support `[quote author="..." link="/posts/123" date="..."]...[/quote]` alongside standard Markdown `> ...` blockquotes so Multi-Quote works seamlessly across mixed BBCode/Markdown threads and emits consistent `<blockquote class="bw-quote" data-quote-author="..." data-quote-post-id="...">`.
  - Spoilers: Support `[spoiler=Title]...[/spoiler]` (or `:::spoiler Title ... :::`) mapping to `<details class="bw-spoiler" data-bw-spoiler>`.
  - Inline attachments: Support `[attach=ID]` / `[attach=ID type=thumb]` verified with the exact same post-ownership check as BBCode.
  - Smileys & external `https://` / `http://` image policy: Same boundary-aware smiley substitution (skipping fenced/inline code) and `[img]` mixed-content policy applied to Markdown `![alt](url)` image nodes.
- **Final Pass:** Output runs through `ammonia` with the exact same allowlist.

---

## 4. `ammonia` HTML Sanitization Contract

Both pipelines pass their final HTML through a shared `ammonia::Builder` configuration before caching or returning preview HTML:

- **Allowed Tags:**
  `a`, `abbr`, `b`, `blockquote`, `br`, `code`, `del`, `details`, `div`, `em`, `figure`, `figcaption`, `h1`, `h2`, `h3`, `h4`, `h5`, `h6`, `header`, `hr`, `i`, `img`, `input` (disabled checkboxes in tasklists only, or converted to static glyphs), `li`, `ol`, `p`, `pre`, `s`, `span`, `strong`, `sub`, `summary`, `sup`, `table`, `tbody`, `td`, `th`, `thead`, `tr`, `u`, `ul`, `button` (strictly for code copy button `data-bw-copy-code` injected after sanitization or with `type="button"`).
- **Allowed Attributes (Per-Tag):**
  - `*`: `class` (filtered to allowlisted `bw-*` class names only), `dir` (`ltr` | `rtl`)
  - `a`: `href`, `title`, `target`, `rel` (`ammonia` `link_rel(Some("noopener noreferrer ugc"))` for external links; internal relative links may omit `ugc` if desired)
  - `img`: `src`, `alt`, `title`, `width`, `height`, `loading`, `referrerpolicy`
  - `blockquote`: `data-quote-author`, `data-quote-post-id`
  - `div`: `data-lang`, `data-bw-embed` (for `bw-embeds` cards)
  - `details`: `data-bw-spoiler`
  - `figure`: `data-bw-lightbox`
  - `td`, `th`: `colspan`, `rowspan`, `align`
  - `span`: `style` (strictly filtered via `ammonia::attribute_filter` to safe validated `color`, `font-size`, and `font-family` declarations only—all other CSS properties, `url(...)`, `expression(...)`, and `var(...)` rejected!)
  - `abbr`: `title`
- **Allowed URL Schemes:** `https`, `http`, `mailto`, `ftp`, and relative paths starting with `/` (verified not starting with `//`). `javascript:`, `vbscript:`, and `data:` are unconditionally stripped by `ammonia`.
- **Note on UI Copy Button:** Attach the `<button type="button" data-bw-copy-code>` UI control cleanly in a post-`ammonia` wrapper or render via template/JS enhancement on `.bw-code-block` so `ammonia` never needs `<button>` in its general HTML allowlist.

---

## 5. Plaintext Extraction for PostgreSQL FTS (`extract_plain_text`)

To prevent search noise (e.g., searching `"quote"`, `"author"`, `"https"`, or `"color"` matching BBCode tag names and URLs), both `bw-bbcode` and the Markdown walker provide `extract_plain_text(body_raw, body_format) -> String`:
- Emits visible text content of tags, code blocks (the code itself, not tag attributes), link labels (plus domain/path tokens if label equals URL), and `[spoiler]` text.
- Strips BBCode tag names, `[quote author=... link=... date=...]`, `[color=...]`, `[size=...]`, `[attach=...]`, HTML tags, and Markdown syntax punctuation.
- Normalizes consecutive whitespace into single spaces and truncates cleanly if needed before feeding PostgreSQL `to_tsvector`.

---

## 6. `@mention` Extraction Rules

When a post is created (or edited to add new mentions):
1. Walk the parsed AST and extract `@username` tokens **only** from non-quoted, non-`[code]`, non-`[nobbc]`, non-`[html]`, non-`[url]` text nodes.
   - **Critical rule:** Never notify users merely because someone quoted an older post containing `@username`.
2. Match `@([A-Za-z0-9._-]{3,32})` bounded by start-of-text/whitespace/punctuation before `@`.
3. Look up active users by `LOWER(username) = ANY($candidates)` (excluding the post author themselves and users who have `user_ignores` blocking the author).
4. **Private-Board Security Check:** Filter out any mentioned user who does **not** have `board.view` permission on `post.board_id` (so mentioning someone in a staff/private board never leaks a notification).
5. Cap mention notifications at **`10` unique recipients per post** to prevent mass-ping abuse.

---

## 7. Attachments, Avatars & `BlobStore` Specification

### 7.1 `BlobStore` Trait (`bw-core`)
```rust
#[async_trait]
pub trait BlobStore: Send + Sync {
    async fn put(&self, key: &str, data: Bytes) -> Result<(), BlobError>;
    async fn get(&self, key: &str) -> Result<Option<Bytes>, BlobError>; // or streaming AsyncRead
    async fn delete(&self, key: &str) -> Result<(), BlobError>;
    async fn exists(&self, key: &str) -> Result<bool, BlobError>;
    /// Optional short-lived presigned URL for CDN / S3 / R2 offloading (Wave 3).
    /// Returns Ok(None) for local disk storage.
    async fn presign_get(
        &self,
        key: &str,
        ttl: std::time::Duration,
        content_disposition: Option<&str>,
    ) -> Result<Option<String>, BlobError>;
}
```
- **v1.0 Implementation (`LocalBlobStore`):**
  - Sharded directory layout under `storage.data_dir`:
    - Post attachments: `attachments/{sha256_hex[0..2]}/{sha256_hex[2..4]}/{attachment_id}_{sha256_hex[0..16]}`
    - Thumbnails: `thumbnails/{sha256_hex[0..2]}/{sha256_hex[2..4]}/{attachment_id}_{sha256_hex[0..16]}.webp`
    - Avatars: `avatars/{sha256_hex[0..2]}/{sha256_hex[2..4]}/u{user_id}_{sha256_hex[0..16]}.webp`
  - **Zero user-supplied filenames on disk:** Original `filename` lives only in PostgreSQL `attachments.filename` (sanitized for `Content-Disposition`).
  - **Atomic writes:** Write to a temp file in `storage.data_dir/tmp/` (`fsync`), then atomically `rename` to the final sharded path.

### 7.2 Upload Validation, EXIF Stripping & Thumbnails
For **new user uploads** (composer uploads and clipboard pastes):
1. **Size & Extension Limits:** Enforce configurable `attachments.max_file_bytes` (default `10 MiB`), `attachments.max_per_post` (default `10`), and allowlisted extensions (`png`, `jpg`, `jpeg`, `webp`, `gif`, `pdf`, `txt`, `log`, `csv`, `zip`, `tar.gz`).
2. **Magic-Byte MIME Sniffing:** Inspect file header bytes via the `infer` crate rather than trusting client `Content-Type` or filename extension; reject mismatched/executable binaries (`application/x-executable`, `.exe`, `.html`, `.svg`, etc. unless explicitly allowed as downloadable archive/doc).
3. **Image Processing (`image` crate):**
   - Check header dimensions **before** full pixel decode (`<= 8192 x 8192` and `<= 32_000_000` total pixels) to block decompression-bomb OOMs.
   - Apply EXIF orientation rotation, then re-encode raster images (`JPEG`, `PNG`, `WebP`) to strip all EXIF/GPS/camera metadata! (Animated `GIF` frames preserved or validated safely.)
   - Generate a WebP (or JPEG) thumbnail (`max 400 x 400`, preserving aspect ratio) stored under `thumbnail_key` when the image exceeds thumbnail dimensions.
4. **SMF Import Preservation:** During `boardwright import smf`, imported historical attachment files and thumbnails are hashed (`SHA-256`) and copied byte-for-byte without re-encoding so legacy checksums/dimensions stay intact.

### 7.3 Avatar Pipeline
- Accepts `PNG`, `JPEG`, `WebP`, and static/animated `GIF` only (strictly rejects `SVG` and HTML).
- Center-crops / resizes down to `<= 256 x 256` WebP/PNG with EXIF stripped.

### 7.4 HTTP Serving Headers (`/attachments/{id}` & `/avatars/{id}`)
- **Safe Inline Raster Types (`image/png`, `image/jpeg`, `image/webp`, `image/gif`):**
  - Served with `Content-Type: <verified_mime>`, `Content-Disposition: inline; filename="..."`, `X-Content-Type-Options: nosniff`.
  - Thumbnails served via `?thumb=1`.
- **All Other Types (PDF, ZIP, TXT, CSV, or any legacy SVG/XML/HTML):**
  - Forced download sandbox: `Content-Disposition: attachment; filename="<sanitized_ascii_rfc5987>"`, `X-Content-Type-Options: nosniff`, `Content-Security-Policy: default-src 'none'; sandbox`.
- **Caching:**
  - Public forum: `Cache-Control: public, max-age=86400` + `ETag: "{sha256}"`.
  - Private forum (`allow_guest_access = false`): `Cache-Control: private, max-age=3600, must-revalidate` + `Vary: Cookie`.
- **Download Counter:** Increment `attachments.download_count` asynchronously/non-blockingly on full-file downloads (not thumbnails or `Range` probe requests).

### 7.5 CDN & Media Offloading Contract
Boardwright supports offloading static assets and media to a CDN without compromising private-forum or board-level RBAC:

1. **Static Assets (`storage.static_cdn_url` — Wave 1):**
   - Optional origin/base URL (unset by default so Boardwright never introduces external CDN dependencies out of the box).
   - When configured, MiniJinja `asset_url()` and `theme_asset_url()` emit `{static_cdn_url}/assets/...` and `{static_cdn_url}/themes/{theme_id}/assets/...` with `?v={version}` cache-busting, and `Content-Security-Policy` automatically allowlists that origin.
2. **Public Board Media (`storage.media_cdn_url` / Pull-Zone CDN — Wave 1):**
   - For attachments/thumbnails belonging to boards where `site.allow_guest_access = true` **and** `Guests` have `attachment.download` / `attachment.view_inline`, operators can put a caching pull-zone CDN in front of `/attachments/*` and `/avatars/*` (honoring `Cache-Control: public, max-age=86400` + `ETag`) or configure `storage.media_cdn_url` for direct immutable-key offloading.
3. **Private Forum & Restricted Board Media (RBAC-Preserving Offload — Wave 1 / Wave 3):**
   - Boardwright **never** exposes permanent unauthenticated public CDN URLs for private forums (`allow_guest_access = false`) or boards where `Guests` lack attachment permissions.
   - `/attachments/{id}` always authenticates the session and enforces `board.view` + `attachment.download` (or `attachment.view_inline` for thumbnails) first, then:
     - **Wave 1 (`LocalBlobStore`):** Streams from disk or emits `X-Accel-Redirect` / `X-Sendfile` headers when `storage.x_accel_prefix` is configured behind nginx/Caddy for zero-copy static file serving.
     - **Wave 3 (`S3BlobStore` / R2):** Responds with `302 Found` (`Cache-Control: private, no-store`) redirecting to a short-lived (`<= 300s`) `BlobStore::presign_get(...)` URL carrying the forced `Content-Disposition` (preserving SVG/HTML download sandboxing while offloading 100% of binary egress).

---

## 8. Security, Property & Fuzz Testing Matrix (`bw-bbcode`)

Required before Wave 0 exit criteria are met:
1. **XSS & Attribute Injection Suite (100% synthetic vectors):**
   - `<script>`, `<img onerror=...>`, `<svg onload=...>`, `[url=javascript:alert(1)]`, `[url=JaVaScRiPt:...]`, `[img]data:text/html,...[/img]`, `[color=red;background:url(...)]`, `[size=99999px]`, `[font=Arial;}body{display:none]`, `[html]<script>alert(1)</script>[/html]`.
2. **Double-Decode Entity Attacks:**
   - Inputs like `&amp;lt;script&amp;gt;`, `&#x3C;script&#x3E;`, `[url=&#106;&#97;vascript:alert(1)]` must **never** become executable HTML or `javascript:` links after SMF entity normalization + BBCode rendering + `ammonia`.
3. **Malformed Nesting & Block Isolation:**
   - Unclosed `[b]`, `[quote]`, `[code]`, `[table]`; crossed `[b][i]x[/b][/i]`; runaway `[color=red]` inside `[quote]` must never leak outside the `<blockquote>`.
4. **DoS & Bounds Tests:**
   - 1,000 nested `[b]` tags, 100k `[br]` tags, huge attribute strings, invalid UTF-8 boundaries, and `cargo-fuzz` target (`fuzz_bbcode_parse`) verifying zero panics and bounded runtime/memory.
5. **Cross-Post Attachment IDOR Test:**
   - `[attach=999]` referencing an attachment belonging to another post/board renders `[Attachment #999 unavailable]` and never exposes metadata or image tags.
