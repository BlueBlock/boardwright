//! `ammonia` HTML sanitizer configuration with strict CSS style & URL scheme validation.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use ammonia::UrlRelative;

pub fn sanitize_html(raw_html: &str) -> String {
    let tags: HashSet<&'static str> = [
        "a",
        "abbr",
        "b",
        "blockquote",
        "br",
        "code",
        "del",
        "details",
        "div",
        "em",
        "figure",
        "figcaption",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "header",
        "hr",
        "i",
        "img",
        "li",
        "ol",
        "p",
        "pre",
        "s",
        "span",
        "strong",
        "sub",
        "summary",
        "sup",
        "table",
        "tbody",
        "td",
        "th",
        "thead",
        "tr",
        "u",
        "ul",
    ]
    .into_iter()
    .collect();

    let mut tag_attrs: HashMap<&'static str, HashSet<&'static str>> = HashMap::new();
    tag_attrs.insert("a", ["href", "title", "target"].into_iter().collect());
    tag_attrs.insert("abbr", ["title"].into_iter().collect());
    tag_attrs.insert(
        "blockquote",
        ["data-quote-author", "data-quote-post-id"]
            .into_iter()
            .collect(),
    );
    tag_attrs.insert("details", ["data-bw-spoiler"].into_iter().collect());
    tag_attrs.insert(
        "div",
        [
            "dir",
            "data-lang",
            "data-bw-embed",
            "data-bw-yt-id",
            "data-bw-vimeo-id",
        ]
        .into_iter()
        .collect(),
    );
    tag_attrs.insert("figure", ["data-bw-lightbox"].into_iter().collect());
    tag_attrs.insert(
        "img",
        [
            "src",
            "alt",
            "title",
            "width",
            "height",
            "loading",
            "referrerpolicy",
        ]
        .into_iter()
        .collect(),
    );
    tag_attrs.insert("ol", ["style"].into_iter().collect());
    tag_attrs.insert("span", ["style", "dir"].into_iter().collect());
    tag_attrs.insert("td", ["colspan", "rowspan", "align"].into_iter().collect());
    tag_attrs.insert("th", ["colspan", "rowspan", "align"].into_iter().collect());

    let mut builder = ammonia::Builder::empty();
    builder
        .tags(tags)
        .tag_attributes(tag_attrs)
        .url_schemes(["https", "http", "mailto", "ftp"].into_iter().collect())
        .url_relative(UrlRelative::PassThrough)
        .link_rel(Some("noopener noreferrer ugc"))
        .add_allowed_classes("blockquote", &["bw-quote"])
        .add_allowed_classes("header", &["bw-quote-header"])
        .add_allowed_classes(
            "div",
            &[
                "bw-align-left",
                "bw-align-center",
                "bw-align-right",
                "bw-align-justify",
                "bw-quote-body",
                "bw-code-block",
                "bw-code-header",
                "bw-table-wrap",
                "bw-spoiler-body",
                "bw-action-me",
                "bw-attach-card",
                "bw-embed-card",
                "bw-embed-yt",
                "bw-embed-vimeo",
                "bw-embed-x",
                "bw-embed-header",
                "bw-embed-meta",
                "bw-embed-body",
                "bw-embed-quote",
                "bw-embed-footer",
                "bw-embed-play",
            ],
        )
        .add_allowed_classes("pre", &["bw-pre", "bw-code"])
        .add_allowed_classes("table", &["bw-table"])
        .add_allowed_classes("details", &["bw-spoiler"])
        .add_allowed_classes("figure", &["bw-inline-attach"])
        .add_allowed_classes("img", &["bw-smiley"])
        .add_allowed_classes(
            "a",
            &[
                "bw-attach-link",
                "bw-external-img-link",
                "bw-mention",
                "bw-embed-link",
            ],
        )
        .add_allowed_classes(
            "span",
            &[
                "bw-mention",
                "bw-embed-badge",
                "bw-embed-author",
                "bw-embed-handle",
                "bw-embed-time",
            ],
        )
        .attribute_filter(|element, attribute, value| {
            if attribute == "style" {
                return filter_safe_style(element, value).map(Cow::Owned);
            }
            if (attribute == "href" || attribute == "src") && value.starts_with("//") {
                return None;
            }
            if attribute == "data-bw-yt-id"
                && !((6..=32).contains(&value.len())
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
            {
                return None;
            }
            if attribute == "data-bw-vimeo-id"
                && !((4..=16).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_digit()))
            {
                return None;
            }
            Some(Cow::Borrowed(value))
        });

    builder.clean(raw_html).to_string()
}

fn filter_safe_style(element: &str, value: &str) -> Option<String> {
    let mut safe_decls = Vec::new();

    for decl in value.split(';') {
        let decl = decl.trim();
        if decl.is_empty() {
            continue;
        }
        let Some((prop_raw, val_raw)) = decl.split_once(':') else {
            continue;
        };
        let prop = prop_raw.trim().to_ascii_lowercase();
        let val = val_raw.trim();

        match (element, prop.as_str()) {
            ("span", "color") if is_safe_color(val) => {
                safe_decls.push(format!("color: {val}"));
            }
            ("span", "font-size") if is_safe_font_size(val) => {
                safe_decls.push(format!("font-size: {val}"));
            }
            ("span", "font-family") if is_safe_font_family(val) => {
                safe_decls.push(format!("font-family: {val}"));
            }
            ("ol", "list-style-type") if is_safe_list_style(val) => {
                safe_decls.push(format!("list-style-type: {val}"));
            }
            _ => {}
        }
    }

    if safe_decls.is_empty() {
        None
    } else {
        Some(safe_decls.join("; "))
    }
}

pub(crate) fn is_safe_color(val: &str) -> bool {
    if let Some(hex) = val.strip_prefix('#') {
        return matches!(hex.len(), 3 | 4 | 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    (3..=24).contains(&val.len()) && val.bytes().all(|b| b.is_ascii_alphabetic())
}

pub(crate) fn is_safe_font_size(val: &str) -> bool {
    if let Some(num) = val.strip_suffix("em") {
        return num.parse::<f32>().is_ok_and(|n| (0.6..=2.5).contains(&n));
    }
    if let Some(num) = val.strip_suffix("px") {
        return num.parse::<u32>().is_ok_and(|n| (10..=48).contains(&n));
    }
    if let Some(num) = val.strip_suffix("pt") {
        return num.parse::<u32>().is_ok_and(|n| (8..=36).contains(&n));
    }
    if let Some(num) = val.strip_suffix('%') {
        return num.parse::<u32>().is_ok_and(|n| (70..=250).contains(&n));
    }
    false
}

pub(crate) fn is_safe_font_family(val: &str) -> bool {
    !val.is_empty()
        && val.len() <= 64
        && val
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b',' | b'-' | b'\''))
}

pub(crate) fn is_safe_list_style(val: &str) -> bool {
    matches!(
        val,
        "decimal"
            | "upper-roman"
            | "lower-roman"
            | "upper-alpha"
            | "lower-alpha"
            | "disc"
            | "circle"
            | "square"
    )
}
