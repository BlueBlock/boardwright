//! Plaintext extraction for PostgreSQL FTS (`search_tsv`) from BBCode ASTs.

use crate::markdown::normalize_whitespace;
use crate::parser::Node;

pub fn extract_bbcode_plain_text(nodes: &[Node]) -> String {
    let mut out = String::new();
    for node in nodes {
        walk_plain(node, &mut out);
    }
    normalize_whitespace(&out)
}

fn walk_plain(node: &Node, out: &mut String) {
    match node {
        Node::Text(t) => {
            out.push_str(t);
            out.push(' ');
        }
        Node::SelfClosing { .. } => out.push(' '),
        Node::Verbatim { name, content, .. } => {
            if name != "html" {
                out.push_str(content);
                out.push(' ');
            }
        }
        Node::Element {
            name,
            default_attr,
            children,
            ..
        } => {
            // Skip `[attach]` raw numeric IDs; include readable content of all other tags.
            if name == "attach" {
                return;
            }
            if matches!(name.as_str(), "spoiler" | "hide")
                && let Some(title) = default_attr
            {
                out.push_str(title);
                out.push(' ');
            }
            for child in children {
                walk_plain(child, out);
            }
            if matches!(
                name.as_str(),
                "quote"
                    | "spoiler"
                    | "hide"
                    | "list"
                    | "li"
                    | "*"
                    | "tr"
                    | "td"
                    | "th"
                    | "left"
                    | "center"
                    | "right"
            ) {
                out.push(' ');
            }
        }
    }
}
