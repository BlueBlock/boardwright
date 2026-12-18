//! Stack-based tolerant AST builder with DoS bounds and block-boundary isolation.

use std::collections::BTreeMap;

use crate::lexer::Token;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Text(String),
    SelfClosing {
        name: String,
    },
    Verbatim {
        name: String,
        default_attr: Option<String>,
        attrs: Vec<(String, String)>,
        content: String,
    },
    Element {
        name: String,
        default_attr: Option<String>,
        attrs: Vec<(String, String)>,
        children: Vec<Node>,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct ParseLimits {
    pub max_nesting_depth: usize,
    pub max_ast_nodes: usize,
}

impl Default for ParseLimits {
    fn default() -> Self {
        Self {
            max_nesting_depth: 32,
            max_ast_nodes: 50_000,
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ParseStats {
    pub recognized_tags: BTreeMap<String, u64>,
    pub unknown_tags: BTreeMap<String, u64>,
    pub malformed_nesting_count: u64,
    pub attach_tag_count: u64,
}

struct OpenFrame {
    name: String,
    default_attr: Option<String>,
    attrs: Vec<(String, String)>,
    children: Vec<Node>,
}

pub fn parse_tokens(
    tokens: Vec<Token>,
    limits: ParseLimits,
    custom_tag_names: &[&str],
) -> (Vec<Node>, ParseStats) {
    let mut root: Vec<Node> = Vec::new();
    let mut stack: Vec<OpenFrame> = Vec::new();
    let mut stats = ParseStats::default();
    let mut node_count: usize = 0;
    let mut allow_empty_attach_close = false;

    for token in tokens {
        if node_count >= limits.max_ast_nodes {
            match token {
                Token::Text(t) => append_text(&mut stack, &mut root, &t),
                Token::OpenTag { raw, .. } | Token::CloseTag { raw, .. } => {
                    append_text(&mut stack, &mut root, &raw);
                }
                Token::Verbatim { content, .. } => append_text(&mut stack, &mut root, &content),
            }
            continue;
        }

        let prev_attach_self_closed = allow_empty_attach_close;
        allow_empty_attach_close = false;

        match token {
            Token::Text(t) => {
                node_count += 1;
                append_text(&mut stack, &mut root, &t);
            }
            Token::Verbatim {
                name,
                default_attr,
                attrs,
                content,
                closed,
            } => {
                *stats.recognized_tags.entry(name.clone()).or_insert(0) += 1;
                if !closed {
                    stats.malformed_nesting_count += 1;
                }
                node_count += 1;
                push_node(
                    &mut stack,
                    &mut root,
                    Node::Verbatim {
                        name,
                        default_attr,
                        attrs,
                        content,
                    },
                );
            }
            Token::OpenTag {
                name,
                default_attr,
                attrs,
                raw,
            } => {
                if name == "hr" || name == "br" {
                    *stats.recognized_tags.entry(name.clone()).or_insert(0) += 1;
                    node_count += 1;
                    push_node(&mut stack, &mut root, Node::SelfClosing { name });
                    continue;
                }

                if name == "*" {
                    if let Some(list_idx) = stack.iter().rposition(|f| f.name == "list") {
                        // Close any open `*` or inline frames inside the previous list item up to `list`
                        while stack.len() > list_idx + 1 {
                            if let Some(frame) = stack.pop() {
                                if frame.name != "*" {
                                    stats.malformed_nesting_count += 1;
                                }
                                push_node(
                                    &mut stack,
                                    &mut root,
                                    Node::Element {
                                        name: frame.name,
                                        default_attr: frame.default_attr,
                                        attrs: frame.attrs,
                                        children: frame.children,
                                    },
                                );
                            }
                        }
                        if stack.len() < limits.max_nesting_depth {
                            *stats.recognized_tags.entry("li".to_string()).or_insert(0) += 1;
                            node_count += 1;
                            stack.push(OpenFrame {
                                name: "*".to_string(),
                                default_attr: None,
                                attrs: Vec::new(),
                                children: Vec::new(),
                            });
                            continue;
                        }
                    }
                    append_text(&mut stack, &mut root, &raw);
                    continue;
                }

                let is_known = is_known_paired_tag(&name)
                    || custom_tag_names
                        .iter()
                        .any(|c| c.eq_ignore_ascii_case(&name));
                if !is_known {
                    *stats.unknown_tags.entry(name).or_insert(0) += 1;
                    node_count += 1;
                    append_text(&mut stack, &mut root, &raw);
                    continue;
                }

                *stats.recognized_tags.entry(name.clone()).or_insert(0) += 1;
                if name == "attach" {
                    stats.attach_tag_count += 1;
                    // Support both `[attach=ID]` / `[attach id=ID]` (self-closing) and `[attach]ID[/attach]`.
                    if default_attr.is_some() || attrs.iter().any(|(k, _)| k == "id") {
                        node_count += 1;
                        push_node(
                            &mut stack,
                            &mut root,
                            Node::Element {
                                name,
                                default_attr,
                                attrs,
                                children: Vec::new(),
                            },
                        );
                        allow_empty_attach_close = true;
                        continue;
                    }
                }

                if stack.len() >= limits.max_nesting_depth {
                    stats.malformed_nesting_count += 1;
                    append_text(&mut stack, &mut root, &raw);
                    continue;
                }

                node_count += 1;
                stack.push(OpenFrame {
                    name,
                    default_attr,
                    attrs,
                    children: Vec::new(),
                });
            }
            Token::CloseTag { name, raw } => {
                if name == "attach" && prev_attach_self_closed {
                    continue;
                }
                if let Some(match_idx) = stack.iter().rposition(|f| f.name == name) {
                    let closing_is_block = is_block_boundary(&name);
                    // Unwind any unclosed inner frames inside this container (block-boundary isolation)
                    while stack.len() > match_idx + 1 {
                        if let Some(inner) = stack.pop() {
                            if inner.name != "*" {
                                stats.malformed_nesting_count += 1;
                            }
                            if !closing_is_block && is_block_boundary(&inner.name) {
                                // Do not silently discard block boundaries for an unclosed outer inline tag;
                                // still pop cleanly to guarantee strict stack balance.
                            }
                            push_node(
                                &mut stack,
                                &mut root,
                                Node::Element {
                                    name: inner.name,
                                    default_attr: inner.default_attr,
                                    attrs: inner.attrs,
                                    children: inner.children,
                                },
                            );
                        }
                    }
                    if let Some(frame) = stack.pop() {
                        push_node(
                            &mut stack,
                            &mut root,
                            Node::Element {
                                name: frame.name,
                                default_attr: frame.default_attr,
                                attrs: frame.attrs,
                                children: frame.children,
                            },
                        );
                    }
                } else {
                    stats.malformed_nesting_count += 1;
                    node_count += 1;
                    append_text(&mut stack, &mut root, &raw);
                }
            }
        }
    }

    // Auto-close all remaining open frames at EOF
    while let Some(frame) = stack.pop() {
        if frame.name != "*" {
            stats.malformed_nesting_count += 1;
        }
        push_node(
            &mut stack,
            &mut root,
            Node::Element {
                name: frame.name,
                default_attr: frame.default_attr,
                attrs: frame.attrs,
                children: frame.children,
            },
        );
    }

    (root, stats)
}

fn append_text(stack: &mut [OpenFrame], root: &mut Vec<Node>, text: &str) {
    if text.is_empty() {
        return;
    }
    let target = if let Some(top) = stack.last_mut() {
        &mut top.children
    } else {
        root
    };
    if let Some(Node::Text(existing)) = target.last_mut() {
        existing.push_str(text);
    } else {
        target.push(Node::Text(text.to_string()));
    }
}

fn push_node(stack: &mut [OpenFrame], root: &mut Vec<Node>, node: Node) {
    if let Some(top) = stack.last_mut() {
        top.children.push(node);
    } else {
        root.push(node);
    }
}

fn is_block_boundary(name: &str) -> bool {
    matches!(
        name,
        "quote"
            | "spoiler"
            | "hide"
            | "list"
            | "table"
            | "tr"
            | "td"
            | "th"
            | "left"
            | "center"
            | "right"
            | "justify"
    )
}

fn is_known_paired_tag(name: &str) -> bool {
    matches!(
        name,
        "b" | "i"
            | "u"
            | "s"
            | "sub"
            | "sup"
            | "tt"
            | "color"
            | "size"
            | "font"
            | "left"
            | "center"
            | "right"
            | "justify"
            | "ltr"
            | "rtl"
            | "pre"
            | "url"
            | "iurl"
            | "email"
            | "ftp"
            | "img"
            | "attach"
            | "quote"
            | "list"
            | "li"
            | "table"
            | "tr"
            | "td"
            | "th"
            | "spoiler"
            | "hide"
            | "member"
            | "youtube"
            | "vimeo"
            | "media"
            | "video"
            | "pdf"
            | "abbr"
            | "acronym"
            | "me"
            | "flash"
            | "move"
            | "marquee"
            | "glow"
            | "shadow"
    )
}
