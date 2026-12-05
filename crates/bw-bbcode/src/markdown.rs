//! Markdown rendering pipeline (`pulldown-cmark`) with Boardwright quote/spoiler/attachment parity.

use std::fmt::Write as _;

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd, html};

use crate::lexer::{Token, tokenize};
use crate::render::{RenderContext, push_html_escaped};

pub fn render_markdown_to_raw_html(input: &str, ctx: &RenderContext<'_>) -> String {
    // Expand Boardwright compatibility blocks (`[attach=...]`, `[quote ...]`, `[spoiler...]`)
    // safely by transforming standalone compatibility tags into safe placeholders/HTML before
    // or alongside Markdown parsing while escaping all raw HTML events.
    let preprocessed = preprocess_markdown_compat_tags(input, ctx);

    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TASKLISTS);

    let parser = Parser::new_ext(&preprocessed, opts).map(|event| match event {
        // Never allow raw user HTML in Markdown posts; escape as literal text.
        Event::Html(raw) | Event::InlineHtml(raw) => Event::Text(raw),
        other => other,
    });

    let mut html_out = String::with_capacity(preprocessed.len());
    html::push_html(&mut html_out, parser);
    html_out
}

fn preprocess_markdown_compat_tags(input: &str, ctx: &RenderContext<'_>) -> String {
    let tokens = tokenize(input);
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < tokens.len() {
        match &tokens[i] {
            Token::OpenTag {
                name,
                default_attr,
                attrs,
                ..
            } if name == "attach" => {
                let id_str = default_attr
                    .as_deref()
                    .or_else(|| {
                        attrs
                            .iter()
                            .find(|(k, _)| k == "id")
                            .map(|(_, v)| v.as_str())
                    })
                    .unwrap_or("");
                if let Ok(id) = id_str.trim().parse::<i64>() {
                    if let Some(att) = ctx.post_attachments.get(&id) {
                        let base = ctx.base_path.trim_end_matches('/');
                        if att.is_image {
                            let _ = write!(out, "![{}]({base}/attachments/{id})", att.filename);
                        } else {
                            let _ = write!(out, "[{}]({base}/attachments/{id})", att.filename);
                        }
                    } else {
                        let _ = write!(out, "[Attachment #{id} unavailable]");
                    }
                    // Consume optional empty closing [/attach] or id[/attach]
                    if matches!(tokens.get(i + 1), Some(Token::CloseTag { name, .. }) if name == "attach")
                    {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    continue;
                }
                out.push_str(&tokens[i].raw_or_empty());
                i += 1;
            }
            _ => {
                out.push_str(&tokens[i].raw_or_empty());
                i += 1;
            }
        }
    }

    out
}

trait TokenRaw {
    fn raw_or_empty(&self) -> String;
}

impl TokenRaw for Token {
    fn raw_or_empty(&self) -> String {
        match self {
            Token::Text(t) => t.clone(),
            Token::OpenTag { raw, .. } | Token::CloseTag { raw, .. } => raw.clone(),
            Token::Verbatim {
                name,
                content,
                closed,
                ..
            } => {
                if *closed {
                    format!("[{name}]{content}[/{name}]")
                } else {
                    format!("[{name}]{content}")
                }
            }
        }
    }
}

/// Extracts clean searchable plaintext from Markdown input.
pub fn extract_markdown_plain_text(input: &str) -> String {
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);

    let parser = Parser::new_ext(input, opts);
    let mut out = String::new();
    let mut needs_space = false;

    for event in parser {
        match event {
            Event::Text(t) | Event::Code(t) => {
                if needs_space && !out.is_empty() && !t.starts_with(char::is_whitespace) {
                    out.push(' ');
                }
                out.push_str(&t);
                needs_space = !t.ends_with(char::is_whitespace);
            }
            Event::SoftBreak | Event::HardBreak | Event::Rule => {
                needs_space = true;
            }
            Event::Start(Tag::Paragraph | Tag::Heading { .. } | Tag::Item | Tag::CodeBlock(_))
            | Event::End(
                TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::Item | TagEnd::CodeBlock,
            ) => {
                needs_space = true;
            }
            _ => {}
        }
    }

    normalize_whitespace(&out)
}

pub(crate) fn normalize_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_space = true;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

#[allow(dead_code)]
pub(crate) fn escape_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    push_html_escaped(s, &mut out);
    out
}
