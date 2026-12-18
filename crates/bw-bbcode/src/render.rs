//! AST-to-HTML renderer for clean-room SMF BBCode with strict ownership and URL checks.

use std::collections::HashMap;
use std::fmt::Write as _;

use chrono::{DateTime, Utc};

use crate::parser::Node;
use crate::sanitize::{is_safe_color, is_safe_font_family, is_safe_font_size, is_safe_list_style};

#[derive(Debug, Clone, Default)]
pub struct AttachmentRef {
    pub id: i64,
    pub filename: String,
    pub is_image: bool,
    pub is_video: bool,
    pub is_audio: bool,
    pub mime_type: String,
    pub has_thumbnail: bool,
}

#[derive(Debug, Clone)]
pub struct SmileyDef {
    pub code: String,
    pub filename: String,
    pub description: String,
}

#[derive(Debug, Clone)]
pub struct CustomTagDef {
    pub name: &'static str,
}

pub type CustomTagRenderer<'a> =
    &'a dyn Fn(&str, Option<&str>, &[(String, String)], &str) -> Option<String>;

pub struct RenderContext<'a> {
    pub base_path: &'a str,
    pub allow_http_images: bool,
    pub smileys: &'a [SmileyDef],
    pub post_attachments: &'a HashMap<i64, AttachmentRef>,
    pub custom_renderer: Option<CustomTagRenderer<'a>>,
}

impl Default for RenderContext<'_> {
    fn default() -> Self {
        static EMPTY_SMILEYS: &[SmileyDef] = &[];
        Self {
            base_path: "",
            allow_http_images: false,
            smileys: EMPTY_SMILEYS,
            post_attachments: &EMPTY_ATTACHMENTS,
            custom_renderer: None,
        }
    }
}

static EMPTY_ATTACHMENTS: std::sync::LazyLock<HashMap<i64, AttachmentRef>> =
    std::sync::LazyLock::new(HashMap::new);

#[derive(Debug, Default, Clone, Copy)]
pub struct RenderStats {
    pub http_external_img_count: u64,
}

pub fn render_nodes(nodes: &[Node], ctx: &RenderContext<'_>) -> (String, RenderStats) {
    let mut out = String::new();
    let mut stats = RenderStats::default();
    for node in nodes {
        render_node(node, ctx, &mut out, &mut stats, false);
    }
    (out, stats)
}

fn render_node(
    node: &Node,
    ctx: &RenderContext<'_>,
    out: &mut String,
    stats: &mut RenderStats,
    inside_link: bool,
) {
    match node {
        Node::Text(t) => render_text_with_autolink_and_smileys(t, ctx, out, inside_link),
        Node::SelfClosing { name } => match name.as_str() {
            "hr" => out.push_str("<hr>"),
            "br" => out.push_str("<br>"),
            _ => {}
        },
        Node::Verbatim {
            name,
            default_attr,
            attrs,
            content,
        } => match name.as_str() {
            "nobbc" => push_escaped_with_br(content, out),
            "html" => {
                out.push_str("<div class=\"bw-code-block\" data-lang=\"html\"><div class=\"bw-code-header\"><span>html</span></div><pre class=\"bw-code\"><code>");
                push_html_escaped(content, out);
                out.push_str("</code></pre></div>");
            }
            "code" => {
                let lang_raw = default_attr
                    .as_deref()
                    .or_else(|| find_attr(attrs, "lang"))
                    .unwrap_or("");
                let lang = sanitize_lang_token(lang_raw);
                if lang.is_empty() {
                    out.push_str("<div class=\"bw-code-block\"><div class=\"bw-code-header\"><span>code</span></div><pre class=\"bw-code\"><code>");
                } else {
                    let _ = write!(
                        out,
                        "<div class=\"bw-code-block\" data-lang=\"{lang}\"><div class=\"bw-code-header\"><span>{lang}</span></div><pre class=\"bw-code\"><code>"
                    );
                }
                push_html_escaped(content.trim_matches('\n'), out);
                out.push_str("</code></pre></div>");
            }
            _ => {}
        },
        Node::Element {
            name,
            default_attr,
            attrs,
            children,
        } => {
            if let Some(custom) = ctx.custom_renderer {
                let inner = render_children_str(children, ctx, stats, inside_link);
                if let Some(html) = custom(name, default_attr.as_deref(), attrs, &inner) {
                    out.push_str(&html);
                    return;
                }
            }
            render_element(
                name,
                default_attr.as_deref(),
                attrs,
                children,
                ctx,
                out,
                stats,
                inside_link,
            );
        }
    }
}

fn render_children_str(
    children: &[Node],
    ctx: &RenderContext<'_>,
    stats: &mut RenderStats,
    inside_link: bool,
) -> String {
    let mut buf = String::new();
    for c in children {
        render_node(c, ctx, &mut buf, stats, inside_link);
    }
    buf
}

#[allow(clippy::too_many_arguments)]
fn render_element(
    name: &str,
    default_attr: Option<&str>,
    attrs: &[(String, String)],
    children: &[Node],
    ctx: &RenderContext<'_>,
    out: &mut String,
    stats: &mut RenderStats,
    inside_link: bool,
) {
    match name {
        "b" => wrap_simple("strong", children, ctx, out, stats, inside_link),
        "i" => wrap_simple("em", children, ctx, out, stats, inside_link),
        "u" => wrap_simple("u", children, ctx, out, stats, inside_link),
        "s" => wrap_simple("s", children, ctx, out, stats, inside_link),
        "sub" => wrap_simple("sub", children, ctx, out, stats, inside_link),
        "sup" => wrap_simple("sup", children, ctx, out, stats, inside_link),
        "tt" => wrap_simple("code", children, ctx, out, stats, inside_link),
        "pre" => {
            out.push_str("<pre class=\"bw-pre\">");
            for c in children {
                render_node(c, ctx, out, stats, inside_link);
            }
            out.push_str("</pre>");
        }
        "left" | "center" | "right" | "justify" => {
            let _ = write!(out, "<div class=\"bw-align-{name}\">");
            for c in children {
                render_node(c, ctx, out, stats, inside_link);
            }
            out.push_str("</div>");
        }
        "ltr" | "rtl" => {
            let _ = write!(out, "<div dir=\"{name}\">");
            for c in children {
                render_node(c, ctx, out, stats, inside_link);
            }
            out.push_str("</div>");
        }
        "color" => {
            let val = default_attr.unwrap_or("").trim();
            if is_safe_color(val) {
                let _ = write!(out, "<span style=\"color: {val}\">");
                for c in children {
                    render_node(c, ctx, out, stats, inside_link);
                }
                out.push_str("</span>");
            } else {
                for c in children {
                    render_node(c, ctx, out, stats, inside_link);
                }
            }
        }
        "size" => {
            if let Some(css) = normalize_size_attr(default_attr.unwrap_or("")) {
                let _ = write!(out, "<span style=\"font-size: {css}\">");
                for c in children {
                    render_node(c, ctx, out, stats, inside_link);
                }
                out.push_str("</span>");
            } else {
                for c in children {
                    render_node(c, ctx, out, stats, inside_link);
                }
            }
        }
        "font" => {
            let val = default_attr.unwrap_or("").trim();
            if is_safe_font_family(val) {
                out.push_str("<span style=\"font-family: ");
                push_html_escaped(val, out);
                out.push_str("\">");
                for c in children {
                    render_node(c, ctx, out, stats, inside_link);
                }
                out.push_str("</span>");
            } else {
                for c in children {
                    render_node(c, ctx, out, stats, inside_link);
                }
            }
        }
        "url" | "iurl" => {
            let plain_inner = collect_raw_text(children);
            let target = default_attr.unwrap_or(plain_inner.trim()).trim();
            if let Some(safe_url) = sanitize_href(target) {
                out.push_str("<a href=\"");
                push_html_escaped(&safe_url, out);
                if name == "url"
                    && (safe_url.starts_with("http://") || safe_url.starts_with("https://"))
                {
                    out.push_str("\" target=\"_blank\" rel=\"noopener noreferrer ugc\">");
                } else {
                    out.push_str("\">");
                }
                for c in children {
                    render_node(c, ctx, out, stats, true);
                }
                out.push_str("</a>");
            } else {
                for c in children {
                    render_node(c, ctx, out, stats, true);
                }
            }
        }
        "email" => {
            let plain_inner = collect_raw_text(children);
            let addr = default_attr.unwrap_or(plain_inner.trim()).trim();
            if is_safe_email(addr) {
                out.push_str("<a href=\"mailto:");
                push_html_escaped(addr, out);
                out.push_str("\">");
                for c in children {
                    render_node(c, ctx, out, stats, true);
                }
                out.push_str("</a>");
            } else {
                push_html_escaped(addr, out);
            }
        }
        "ftp" => {
            let plain_inner = collect_raw_text(children);
            let target = default_attr.unwrap_or(plain_inner.trim()).trim();
            if target.to_ascii_lowercase().starts_with("ftp://")
                && !target.chars().any(char::is_control)
            {
                out.push_str("<a href=\"");
                push_html_escaped(target, out);
                out.push_str("\" rel=\"noopener noreferrer ugc\">");
                for c in children {
                    render_node(c, ctx, out, stats, true);
                }
                out.push_str("</a>");
            } else {
                for c in children {
                    render_node(c, ctx, out, stats, true);
                }
            }
        }
        "img" => render_img(attrs, children, ctx, out, stats),
        "attach" => render_attach(default_attr, attrs, children, ctx, out),
        "quote" => render_quote(default_attr, attrs, children, ctx, out, stats),
        "list" => render_list(attrs, children, ctx, out, stats, inside_link),
        "li" | "*" => {
            out.push_str("<li>");
            for c in children {
                render_node(c, ctx, out, stats, inside_link);
            }
            out.push_str("</li>");
        }
        "table" => {
            out.push_str("<div class=\"bw-table-wrap\"><table class=\"bw-table\">");
            for c in children {
                render_node(c, ctx, out, stats, inside_link);
            }
            out.push_str("</table></div>");
        }
        "tr" => wrap_simple("tr", children, ctx, out, stats, inside_link),
        "td" | "th" => render_table_cell(name, attrs, children, ctx, out, stats, inside_link),
        "spoiler" | "hide" => {
            out.push_str("<details class=\"bw-spoiler\" data-bw-spoiler=\"1\"><summary>");
            let prefix = if name == "hide" { "Hidden" } else { "Spoiler" };
            if let Some(title) = default_attr.filter(|s| !s.trim().is_empty()) {
                let _ = write!(out, "{prefix}: ");
                push_html_escaped(title.trim(), out);
            } else {
                out.push_str(prefix);
            }
            out.push_str("</summary><div class=\"bw-spoiler-body\">");
            for c in children {
                render_node(c, ctx, out, stats, inside_link);
            }
            out.push_str("</div></details>");
        }
        "member" => render_member(default_attr, children, ctx, out, inside_link),
        "youtube" => render_youtube(default_attr, children, out),
        "vimeo" => render_vimeo(default_attr, children, out),
        "media" => render_media_tag(default_attr, children, out),
        "video" => render_media_link("Video", default_attr, children, out),
        "pdf" => render_media_link("PDF", default_attr, children, out),
        "abbr" | "acronym" => {
            let title = default_attr.unwrap_or("").trim();
            out.push_str("<abbr title=\"");
            push_html_escaped(title, out);
            out.push_str("\">");
            for c in children {
                render_node(c, ctx, out, stats, inside_link);
            }
            out.push_str("</abbr>");
        }
        "me" => {
            let author = default_attr.unwrap_or("Someone").trim();
            out.push_str("<div class=\"bw-action-me\">* <strong>");
            push_html_escaped(author, out);
            out.push_str("</strong> ");
            for c in children {
                render_node(c, ctx, out, stats, inside_link);
            }
            out.push_str("</div>");
        }
        "flash" => {
            let raw = collect_raw_text(children);
            if let Some(url) = sanitize_href(raw.trim()) {
                out.push_str("<a href=\"");
                push_html_escaped(&url, out);
                out.push_str("\" rel=\"noopener noreferrer ugc\">[Embedded media: ");
                push_html_escaped(&url, out);
                out.push_str("]</a>");
            } else {
                out.push_str("[Removed legacy Flash embed]");
            }
        }
        // Safe degradation for deprecated visual effects (`move`, `marquee`, `glow`, `shadow`)
        "move" | "marquee" | "glow" | "shadow" => {
            for c in children {
                render_node(c, ctx, out, stats, inside_link);
            }
        }
        _ => {
            for c in children {
                render_node(c, ctx, out, stats, inside_link);
            }
        }
    }
}

fn wrap_simple(
    tag: &str,
    children: &[Node],
    ctx: &RenderContext<'_>,
    out: &mut String,
    stats: &mut RenderStats,
    inside_link: bool,
) {
    let _ = write!(out, "<{tag}>");
    for c in children {
        render_node(c, ctx, out, stats, inside_link);
    }
    let _ = write!(out, "</{tag}>");
}

fn render_member(
    default_attr: Option<&str>,
    children: &[Node],
    ctx: &RenderContext<'_>,
    out: &mut String,
    inside_link: bool,
) {
    let raw_name = collect_raw_text(children);
    let trimmed_name = raw_name.trim();
    let display = trimmed_name.strip_prefix('@').unwrap_or(trimmed_name);
    let member_id = default_attr
        .map(str::trim)
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|&id| id > 0);

    if let Some(id) = member_id
        && !inside_link
    {
        let base = ctx.base_path.trim_end_matches('/');
        let _ = write!(out, "<a class=\"bw-mention\" href=\"{base}/users/{id}\">@");
        if display.is_empty() {
            let _ = write!(out, "user{id}");
        } else {
            push_html_escaped(display, out);
        }
        out.push_str("</a>");
    } else {
        out.push_str("<span class=\"bw-mention\">@");
        if display.is_empty() {
            out.push_str("member");
        } else {
            push_html_escaped(display, out);
        }
        out.push_str("</span>");
    }
}

fn render_youtube(default_attr: Option<&str>, children: &[Node], out: &mut String) {
    let inner = collect_raw_text(children);
    let inner_trimmed = inner.trim();
    let source = default_attr
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(inner_trimmed);

    if let Some(video_id) = extract_youtube_id(source) {
        let start = extract_timestamp_seconds(source);
        let canonical = match start {
            Some(s) if s > 0 => format!("https://www.youtube.com/watch?v={video_id}&t={s}s"),
            _ => format!("https://www.youtube.com/watch?v={video_id}"),
        };
        let label = if default_attr.is_some() && !inner_trimmed.is_empty() {
            inner_trimmed
        } else {
            "YouTube Video"
        };
        out.push_str(
            "<div class=\"bw-embed-card bw-embed-yt bw-embed-video\" data-bw-embed=\"youtube\" data-bw-yt-id=\"",
        );
        push_html_escaped(&video_id, out);
        out.push('"');
        if let Some(s) = start
            && s > 0
        {
            let _ = write!(out, " data-bw-start=\"{s}\"");
        }
        out.push_str(
            " data-bw-embed-host=\"youtube-nocookie.com\" data-bw-embed-kind=\"video\">\
             <div class=\"bw-embed-header\"><span class=\"bw-embed-badge\">YouTube</span><span class=\"bw-embed-author\">",
        );
        push_html_escaped(label, out);
        out.push_str(
            "</span></div>\
             <div class=\"bw-embed-play\" role=\"button\" tabindex=\"0\">&#9654; Click to load player from youtube-nocookie.com</div>\
             <div class=\"bw-embed-footer\"><a class=\"bw-embed-link\" href=\"",
        );
        push_html_escaped(&canonical, out);
        out.push_str(
            "\" target=\"_blank\" rel=\"noopener noreferrer ugc\">Watch on YouTube</a></div></div>",
        );
    } else if let Some(safe_url) = sanitize_href(source)
        && (safe_url.starts_with("https://") || safe_url.starts_with("http://"))
    {
        let label = if default_attr.is_some() && !inner_trimmed.is_empty() {
            inner_trimmed
        } else {
            safe_url.as_str()
        };
        out.push_str("<a class=\"bw-embed-link\" href=\"");
        push_html_escaped(&safe_url, out);
        out.push_str("\" target=\"_blank\" rel=\"noopener noreferrer ugc\">[YouTube: ");
        push_html_escaped(label, out);
        out.push_str("]</a>");
    } else {
        push_html_escaped(source, out);
    }
}

fn render_vimeo(default_attr: Option<&str>, children: &[Node], out: &mut String) {
    let inner = collect_raw_text(children);
    let inner_trimmed = inner.trim();
    let source = default_attr
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(inner_trimmed);

    if let Some(vimeo_id) = extract_vimeo_id(source) {
        let start = extract_timestamp_seconds(source);
        let canonical = match start {
            Some(s) if s > 0 => format!("https://vimeo.com/{vimeo_id}#t={s}s"),
            _ => format!("https://vimeo.com/{vimeo_id}"),
        };
        let label = if default_attr.is_some() && !inner_trimmed.is_empty() {
            inner_trimmed
        } else {
            "Vimeo Video"
        };
        out.push_str(
            "<div class=\"bw-embed-card bw-embed-vimeo bw-embed-video\" data-bw-embed=\"vimeo\" data-bw-vimeo-id=\"",
        );
        push_html_escaped(&vimeo_id, out);
        out.push('"');
        if let Some(s) = start
            && s > 0
        {
            let _ = write!(out, " data-bw-start=\"{s}\"");
        }
        out.push_str(
            " data-bw-embed-host=\"player.vimeo.com\" data-bw-embed-kind=\"video\">\
             <div class=\"bw-embed-header\"><span class=\"bw-embed-badge\">Vimeo</span><span class=\"bw-embed-author\">",
        );
        push_html_escaped(label, out);
        out.push_str(
            "</span></div>\
             <div class=\"bw-embed-play\" role=\"button\" tabindex=\"0\">&#9654; Click to load player from player.vimeo.com</div>\
             <div class=\"bw-embed-footer\"><a class=\"bw-embed-link\" href=\"",
        );
        push_html_escaped(&canonical, out);
        out.push_str(
            "\" target=\"_blank\" rel=\"noopener noreferrer ugc\">Watch on Vimeo</a></div></div>",
        );
    } else {
        render_media_link("Vimeo", default_attr, children, out);
    }
}

fn render_media_tag(default_attr: Option<&str>, children: &[Node], out: &mut String) {
    let inner = collect_raw_text(children);
    let inner_trimmed = inner.trim();
    let provider_hint = default_attr
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();

    if provider_hint == "youtube"
        || provider_hint == "yt"
        || extract_youtube_id(inner_trimmed).is_some()
    {
        render_youtube(None, children, out);
        return;
    }
    if provider_hint == "vimeo" || extract_vimeo_id(inner_trimmed).is_some() {
        render_vimeo(None, children, out);
        return;
    }
    if provider_hint == "streamable"
        && (4..=16).contains(&inner_trimmed.len())
        && inner_trimmed.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        let canonical = format!("https://streamable.com/{inner_trimmed}");
        let embed_url = format!("https://streamable.com/e/{inner_trimmed}");
        out.push_str(
            "<div class=\"bw-embed-card bw-embed-video\" data-bw-embed=\"streamable\" data-bw-embed-url=\"",
        );
        push_html_escaped(&embed_url, out);
        out.push_str(
            "\" data-bw-embed-host=\"streamable.com\" data-bw-embed-kind=\"video\">\
             <div class=\"bw-embed-header\"><span class=\"bw-embed-badge\">Streamable</span><span class=\"bw-embed-author\">Streamable Video</span></div>\
             <div class=\"bw-embed-play\" role=\"button\" tabindex=\"0\">&#9654; Click to load player from streamable.com</div>\
             <div class=\"bw-embed-footer\"><a class=\"bw-embed-link\" href=\"",
        );
        push_html_escaped(&canonical, out);
        out.push_str(
            "\" target=\"_blank\" rel=\"noopener noreferrer ugc\">Watch on Streamable</a></div></div>",
        );
        return;
    }
    if let Some(safe_url) = sanitize_href(inner_trimmed)
        && (safe_url.starts_with("https://") || safe_url.starts_with("http://"))
    {
        let label = if provider_hint.is_empty() {
            "Media".to_string()
        } else {
            provider_hint
        };
        out.push_str("<p><a class=\"bw-embed-link\" href=\"");
        push_html_escaped(&safe_url, out);
        out.push_str("\" target=\"_blank\" rel=\"noopener noreferrer ugc\">");
        push_html_escaped(&safe_url, out);
        let _ = write!(out, "</a></p><!-- bw-media:{label} -->");
    } else {
        push_html_escaped(inner_trimmed, out);
    }
}

fn extract_vimeo_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if (4..=16).contains(&trimmed.len()) && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Some(trimmed.to_string());
    }
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let without_www = without_scheme
        .strip_prefix("www.")
        .unwrap_or(without_scheme);
    let rest = without_www
        .strip_prefix("vimeo.com/")
        .or_else(|| without_www.strip_prefix("player.vimeo.com/video/"))?;
    let rest = rest.strip_prefix("video/").unwrap_or(rest);
    let id = rest.split(['?', '&', '/', '#']).next().unwrap_or("");
    if (4..=16).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit()) {
        Some(id.to_string())
    } else {
        None
    }
}

pub fn extract_timestamp_seconds(raw: &str) -> Option<u32> {
    let query_or_frag = raw
        .split_once('?')
        .map(|(_, q)| q)
        .or_else(|| raw.split_once('#').map(|(_, f)| f))?;
    for part in query_or_frag.split(['&', '#']) {
        if let Some(val) = part
            .strip_prefix("t=")
            .or_else(|| part.strip_prefix("start="))
            && let Some(secs) = parse_hms_duration(val)
        {
            return Some(secs);
        }
    }
    None
}

fn parse_hms_duration(raw: &str) -> Option<u32> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return None;
    }
    if let Ok(n) = s.parse::<u32>() {
        return Some(n);
    }
    let mut total: u32 = 0;
    let mut cur: u32 = 0;
    let mut any_unit = false;
    for ch in s.chars() {
        if let Some(d) = ch.to_digit(10) {
            cur = cur.saturating_mul(10).saturating_add(d);
        } else {
            match ch {
                'h' => {
                    total = total.saturating_add(cur.saturating_mul(3600));
                    cur = 0;
                    any_unit = true;
                }
                'm' => {
                    total = total.saturating_add(cur.saturating_mul(60));
                    cur = 0;
                    any_unit = true;
                }
                's' => {
                    total = total.saturating_add(cur);
                    cur = 0;
                    any_unit = true;
                }
                _ => return None,
            }
        }
    }
    if any_unit {
        Some(total.saturating_add(cur))
    } else {
        None
    }
}

fn render_media_link(kind: &str, default_attr: Option<&str>, children: &[Node], out: &mut String) {
    let inner = collect_raw_text(children);
    let inner_trimmed = inner.trim();
    let target = default_attr
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(inner_trimmed);

    if let Some(safe_url) = sanitize_href(target)
        && (safe_url.starts_with("https://") || safe_url.starts_with("http://"))
    {
        let label = if default_attr.is_some() && !inner_trimmed.is_empty() {
            inner_trimmed
        } else {
            safe_url.as_str()
        };
        out.push_str("<a class=\"bw-embed-link\" href=\"");
        push_html_escaped(&safe_url, out);
        let _ = write!(
            out,
            "\" target=\"_blank\" rel=\"noopener noreferrer ugc\">[{kind}: "
        );
        push_html_escaped(label, out);
        out.push_str("]</a>");
    } else {
        push_html_escaped(target, out);
    }
}

fn is_youtube_video_id(candidate: &str) -> bool {
    candidate.len() == 11
        && candidate
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn extract_youtube_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if is_youtube_video_id(trimmed) {
        return Some(trimmed.to_string());
    }
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let without_www = without_scheme
        .strip_prefix("www.")
        .or_else(|| without_scheme.strip_prefix("m."))
        .unwrap_or(without_scheme);

    if let Some(rest) = without_www.strip_prefix("youtu.be/") {
        let id = rest.split(['?', '&', '/', '#']).next().unwrap_or("");
        if is_youtube_video_id(id) {
            return Some(id.to_string());
        }
    }
    let yt_path = without_www
        .strip_prefix("youtube.com/")
        .or_else(|| without_www.strip_prefix("youtube-nocookie.com/"))?;

    if let Some((_, query)) = yt_path.split_once('?') {
        for pair in query.split('&') {
            if let Some(val) = pair.strip_prefix("v=") {
                let id = val.split('#').next().unwrap_or("");
                if is_youtube_video_id(id) {
                    return Some(id.to_string());
                }
            }
        }
    }
    for prefix in ["embed/", "shorts/", "v/", "live/"] {
        if let Some(rest) = yt_path.strip_prefix(prefix) {
            let id = rest.split(['?', '&', '/', '#']).next().unwrap_or("");
            if is_youtube_video_id(id) {
                return Some(id.to_string());
            }
        }
    }
    None
}

fn render_img(
    attrs: &[(String, String)],
    children: &[Node],
    ctx: &RenderContext<'_>,
    out: &mut String,
    stats: &mut RenderStats,
) {
    let raw_url = collect_raw_text(children);
    let url = raw_url.trim();
    let lower = url.to_ascii_lowercase();

    let is_https = lower.starts_with("https://");
    let is_http = lower.starts_with("http://");
    if is_http {
        stats.http_external_img_count += 1;
    }

    if (is_https || (is_http && ctx.allow_http_images)) && !url.chars().any(char::is_control) {
        out.push_str("<img src=\"");
        push_html_escaped(url, out);
        out.push_str("\" loading=\"lazy\" referrerpolicy=\"no-referrer\" alt=\"");
        push_html_escaped(find_attr(attrs, "alt").unwrap_or("Posted image"), out);
        out.push('"');
        if let Some(w) = find_attr(attrs, "width").and_then(|v| v.parse::<u16>().ok())
            && (1..=4096).contains(&w)
        {
            let _ = write!(out, " width=\"{w}\"");
        }
        if let Some(h) = find_attr(attrs, "height").and_then(|v| v.parse::<u16>().ok())
            && (1..=4096).contains(&h)
        {
            let _ = write!(out, " height=\"{h}\"");
        }
        out.push('>');
    } else if is_http && !url.chars().any(char::is_control) {
        out.push_str("<a class=\"bw-external-img-link\" href=\"");
        push_html_escaped(url, out);
        out.push_str("\" target=\"_blank\" rel=\"noopener noreferrer ugc\">[External Image: ");
        push_html_escaped(url, out);
        out.push_str("]</a>");
    } else {
        push_html_escaped(url, out);
    }
}

fn render_attach(
    default_attr: Option<&str>,
    attrs: &[(String, String)],
    children: &[Node],
    ctx: &RenderContext<'_>,
    out: &mut String,
) {
    let inner = collect_raw_text(children);
    let id_str = default_attr
        .or_else(|| find_attr(attrs, "id"))
        .unwrap_or(inner.trim())
        .trim();
    let Ok(attach_id) = id_str.parse::<i64>() else {
        out.push_str("[Attachment unavailable]");
        return;
    };

    // Strict post-ownership verification: prevent cross-post attachment IDOR.
    let Some(att) = ctx.post_attachments.get(&attach_id) else {
        let _ = write!(out, "[Attachment #{attach_id} unavailable]");
        return;
    };

    let base = ctx.base_path.trim_end_matches('/');
    let attach_type = find_attr(attrs, "type").unwrap_or("thumb");

    if att.is_image && attach_type != "file" {
        let thumb_q = if att.has_thumbnail && attach_type == "thumb" {
            "?thumb=1"
        } else {
            ""
        };
        out.push_str("<figure class=\"bw-inline-attach\" data-bw-lightbox=\"1\"><img src=\"");
        push_html_escaped(&format!("{base}/attachments/{attach_id}{thumb_q}"), out);
        out.push_str("\" alt=\"");
        push_html_escaped(&att.filename, out);
        out.push_str("\" loading=\"lazy\"></figure>");
    } else if att.is_video && attach_type != "file" {
        out.push_str("<figure class=\"bw-inline-attach bw-inline-video\"><video controls playsinline preload=\"metadata\"");
        if att.has_thumbnail {
            out.push_str(" poster=\"");
            push_html_escaped(&format!("{base}/attachments/{attach_id}?thumb=1"), out);
            out.push('"');
        }
        out.push_str(" src=\"");
        push_html_escaped(&format!("{base}/attachments/{attach_id}"), out);
        out.push_str("\"></video><figcaption><a class=\"bw-attach-link\" href=\"");
        push_html_escaped(&format!("{base}/attachments/{attach_id}"), out);
        out.push_str("\">");
        push_html_escaped(&att.filename, out);
        out.push_str("</a></figcaption></figure>");
    } else if att.is_audio && attach_type != "file" {
        out.push_str("<figure class=\"bw-inline-attach bw-inline-audio\"><audio controls preload=\"metadata\" src=\"");
        push_html_escaped(&format!("{base}/attachments/{attach_id}"), out);
        out.push_str("\"></audio><figcaption><a class=\"bw-attach-link\" href=\"");
        push_html_escaped(&format!("{base}/attachments/{attach_id}"), out);
        out.push_str("\">");
        push_html_escaped(&att.filename, out);
        out.push_str("</a></figcaption></figure>");
    } else {
        out.push_str("<div class=\"bw-attach-card\"><a class=\"bw-attach-link\" href=\"");
        push_html_escaped(&format!("{base}/attachments/{attach_id}"), out);
        out.push_str("\">");
        push_html_escaped(&att.filename, out);
        out.push_str("</a></div>");
    }
}

fn render_quote(
    default_attr: Option<&str>,
    attrs: &[(String, String)],
    children: &[Node],
    ctx: &RenderContext<'_>,
    out: &mut String,
    stats: &mut RenderStats,
) {
    let author = find_attr(attrs, "author")
        .or(default_attr)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let post_id = find_attr(attrs, "post")
        .and_then(|s| s.parse::<i64>().ok())
        .or_else(|| find_attr(attrs, "link").and_then(extract_smf_msg_id));

    let date_formatted = find_attr(attrs, "date").and_then(format_quote_date);

    out.push_str("<blockquote class=\"bw-quote\"");
    if let Some(a) = author {
        out.push_str(" data-quote-author=\"");
        push_html_escaped(a, out);
        out.push('"');
    }
    if let Some(pid) = post_id {
        let _ = write!(out, " data-quote-post-id=\"{pid}\"");
    }
    out.push('>');

    if author.is_some() || post_id.is_some() || date_formatted.is_some() {
        out.push_str("<header class=\"bw-quote-header\">");
        match (author, post_id) {
            (Some(a), Some(pid)) => {
                let base = ctx.base_path.trim_end_matches('/');
                let _ = write!(out, "Quote from <a href=\"{base}/posts/{pid}\">");
                push_html_escaped(a, out);
                out.push_str("</a>");
            }
            (Some(a), None) => {
                out.push_str("Quote from ");
                push_html_escaped(a, out);
            }
            (None, Some(pid)) => {
                let base = ctx.base_path.trim_end_matches('/');
                let _ = write!(out, "<a href=\"{base}/posts/{pid}\">Quote (#{pid})</a>");
            }
            (None, None) => out.push_str("Quote"),
        }
        if let Some(d) = date_formatted {
            out.push_str(" on ");
            push_html_escaped(&d, out);
        }
        out.push(':');
        out.push_str("</header>");
    }

    out.push_str("<div class=\"bw-quote-body\">");
    for c in children {
        render_node(c, ctx, out, stats, false);
    }
    out.push_str("</div></blockquote>");
}

fn render_list(
    attrs: &[(String, String)],
    children: &[Node],
    ctx: &RenderContext<'_>,
    out: &mut String,
    stats: &mut RenderStats,
    inside_link: bool,
) {
    let list_type = find_attr(attrs, "type").unwrap_or("").trim();
    let ordered = matches!(
        list_type,
        "decimal" | "upper-roman" | "lower-roman" | "upper-alpha" | "lower-alpha"
    );
    if ordered && is_safe_list_style(list_type) {
        let _ = write!(out, "<ol style=\"list-style-type: {list_type}\">");
    } else {
        out.push_str("<ul>");
    }
    for c in children {
        match c {
            Node::Element { name, .. } if name == "li" || name == "*" => {
                render_node(c, ctx, out, stats, inside_link);
            }
            Node::Text(t) if t.trim().is_empty() => {}
            other => render_node(other, ctx, out, stats, inside_link),
        }
    }
    out.push_str(if ordered { "</ol>" } else { "</ul>" });
}

fn render_table_cell(
    tag: &str,
    attrs: &[(String, String)],
    children: &[Node],
    ctx: &RenderContext<'_>,
    out: &mut String,
    stats: &mut RenderStats,
    inside_link: bool,
) {
    let _ = write!(out, "<{tag}");
    if let Some(cs) = find_attr(attrs, "colspan").and_then(|v| v.parse::<u8>().ok())
        && (1..=50).contains(&cs)
    {
        let _ = write!(out, " colspan=\"{cs}\"");
    }
    if let Some(rs) = find_attr(attrs, "rowspan").and_then(|v| v.parse::<u8>().ok())
        && (1..=50).contains(&rs)
    {
        let _ = write!(out, " rowspan=\"{rs}\"");
    }
    if let Some(align) = find_attr(attrs, "align")
        && matches!(align, "left" | "center" | "right")
    {
        let _ = write!(out, " align=\"{align}\"");
    }
    out.push('>');
    for c in children {
        render_node(c, ctx, out, stats, inside_link);
    }
    let _ = write!(out, "</{tag}>");
}

fn render_text_with_autolink_and_smileys(
    text: &str,
    ctx: &RenderContext<'_>,
    out: &mut String,
    inside_link: bool,
) {
    let mut i = 0;
    let bytes = text.as_bytes();
    while i < bytes.len() {
        if !inside_link
            && (text[i..].starts_with("https://") || text[i..].starts_with("http://"))
            && (i == 0 || is_word_boundary_before(text[..i].chars().next_back()))
        {
            let url_end = find_autolink_end(&text[i..]);
            let url = &text[i..i + url_end];
            if url.len() > 8 {
                out.push_str("<a href=\"");
                push_html_escaped(url, out);
                out.push_str("\" target=\"_blank\" rel=\"noopener noreferrer ugc\">");
                push_html_escaped(url, out);
                out.push_str("</a>");
                i += url_end;
                continue;
            }
        }

        if !ctx.smileys.is_empty()
            && is_smiley_boundary(text, i)
            && let Some((smiley, len)) = match_longest_smiley(&text[i..], ctx.smileys)
        {
            let base = ctx.base_path.trim_end_matches('/');
            out.push_str("<img class=\"bw-smiley\" src=\"");
            push_html_escaped(&format!("{base}/assets/smileys/{}", smiley.filename), out);
            out.push_str("\" alt=\"");
            push_html_escaped(&smiley.code, out);
            out.push_str("\" title=\"");
            push_html_escaped(&smiley.description, out);
            out.push_str("\">");
            i += len;
            continue;
        }

        let Some(ch) = text[i..].chars().next() else {
            break;
        };
        if ch == '\n' {
            out.push_str("<br>");
        } else {
            push_escaped_char(ch, out);
        }
        i += ch.len_utf8();
    }
}

fn is_word_boundary_before(prev: Option<char>) -> bool {
    prev.is_none_or(|c| c.is_whitespace() || matches!(c, '(' | '[' | '<' | '"' | '\''))
}

fn is_smiley_boundary(full: &str, idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    full[..idx]
        .chars()
        .next_back()
        .is_some_and(|c| c.is_whitespace() || matches!(c, '(' | '[' | '>'))
}

fn match_longest_smiley<'a>(
    slice: &str,
    smileys: &'a [SmileyDef],
) -> Option<(&'a SmileyDef, usize)> {
    let mut best: Option<(&SmileyDef, usize)> = None;
    for s in smileys {
        if !s.code.is_empty() && slice.starts_with(&s.code) {
            let after = &slice[s.code.len()..];
            let end_ok = after.chars().next().is_none_or(|c| {
                c.is_whitespace() || matches!(c, '.' | ',' | '!' | '?' | ')' | '<')
            });
            if end_ok && best.is_none_or(|(_, len)| s.code.len() > len) {
                best = Some((s, s.code.len()));
            }
        }
    }
    best
}

fn find_autolink_end(slice: &str) -> usize {
    let mut end = 0;
    for (idx, ch) in slice.char_indices() {
        if ch.is_whitespace() || matches!(ch, '<' | '>' | '"' | '\'' | '`') {
            break;
        }
        end = idx + ch.len_utf8();
    }
    let mut trimmed = &slice[..end];
    while let Some(last) = trimmed.chars().next_back() {
        if matches!(last, '.' | ',' | ';' | ':' | '!' | '?') {
            trimmed = &trimmed[..trimmed.len() - last.len_utf8()];
        } else if last == ')' {
            let opens = trimmed.bytes().filter(|&b| b == b'(').count();
            let closes = trimmed.bytes().filter(|&b| b == b')').count();
            if closes > opens {
                trimmed = &trimmed[..trimmed.len() - 1];
            } else {
                break;
            }
        } else {
            break;
        }
    }
    trimmed.len()
}

pub(crate) fn extract_smf_msg_id(link: &str) -> Option<i64> {
    if let Some(idx) = link.find("msg=") {
        let digits: String = link[idx + 4..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        if let Ok(id) = digits.parse::<i64>() {
            return Some(id);
        }
    }
    if let Some(idx) = link.find(".msg") {
        let digits: String = link[idx + 4..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        if let Ok(id) = digits.parse::<i64>() {
            return Some(id);
        }
    }
    if let Some(idx) = link.find("/posts/") {
        let digits: String = link[idx + 7..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        if let Ok(id) = digits.parse::<i64>() {
            return Some(id);
        }
    }
    None
}

fn format_quote_date(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if let Ok(epoch) = trimmed.parse::<i64>()
        && let Some(dt) = DateTime::<Utc>::from_timestamp(epoch, 0)
    {
        return Some(dt.format("%Y-%m-%d %H:%M UTC").to_string());
    }
    if !trimmed.is_empty() && trimmed.len() <= 32 && !trimmed.chars().any(char::is_control) {
        return Some(trimmed.to_string());
    }
    None
}

fn normalize_size_attr(raw: &str) -> Option<String> {
    let val = raw.trim();
    if let Some(step) = val.parse::<u8>().ok().filter(|n| (1..=7).contains(n)) {
        let em = match step {
            1 => "0.7em",
            2 => "0.85em",
            3 => "1em",
            4 => "1.15em",
            5 => "1.4em",
            6 => "1.8em",
            _ => "2.2em",
        };
        return Some(em.to_string());
    }
    let lower = val.to_ascii_lowercase();
    if is_safe_font_size(&lower) {
        Some(lower)
    } else {
        None
    }
}

fn sanitize_lang_token(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-'))
        .take(24)
        .collect::<String>()
        .to_ascii_lowercase()
}

pub(crate) fn sanitize_href(raw: &str) -> Option<String> {
    let val = raw.trim();
    if val.is_empty() || val.chars().any(char::is_control) {
        return None;
    }
    let lower = val.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") {
        return Some(val.to_string());
    }
    if val.starts_with('/') && !val.starts_with("//") {
        return Some(val.to_string());
    }
    None
}

fn is_safe_email(val: &str) -> bool {
    !val.is_empty()
        && val.len() <= 254
        && val.contains('@')
        && !val
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '"'))
}

fn find_attr<'a>(attrs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

pub(crate) fn collect_raw_text(nodes: &[Node]) -> String {
    let mut buf = String::new();
    for n in nodes {
        match n {
            Node::Text(t) => buf.push_str(t),
            Node::Verbatim { content, .. } => buf.push_str(content),
            Node::Element { children, .. } => buf.push_str(&collect_raw_text(children)),
            Node::SelfClosing { name } if name == "br" => buf.push('\n'),
            Node::SelfClosing { .. } => {}
        }
    }
    buf
}

fn push_escaped_with_br(text: &str, out: &mut String) {
    for ch in text.chars() {
        if ch == '\n' {
            out.push_str("<br>");
        } else {
            push_escaped_char(ch, out);
        }
    }
}

pub(crate) fn push_html_escaped(text: &str, out: &mut String) {
    for ch in text.chars() {
        push_escaped_char(ch, out);
    }
}

fn push_escaped_char(ch: char, out: &mut String) {
    match ch {
        '&' => out.push_str("&amp;"),
        '<' => out.push_str("&lt;"),
        '>' => out.push_str("&gt;"),
        '"' => out.push_str("&quot;"),
        '\'' => out.push_str("&#39;"),
        _ => out.push(ch),
    }
}
