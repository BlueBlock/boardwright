//! `@mention` extraction strictly outside `[quote]`, `[code]`, `[nobbc]`, `[html]`, and `[url]` tags.

use std::collections::HashSet;

use crate::parser::Node;

pub const MAX_MENTIONS_PER_POST: usize = 10;

pub fn extract_mentions_from_ast(nodes: &[Node]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut ordered = Vec::new();
    walk_nodes(nodes, &mut seen, &mut ordered);
    ordered
}

pub fn extract_mentions_from_plain_markdown(input: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut ordered = Vec::new();
    let mut in_fenced_code = false;

    for line in input.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            in_fenced_code = !in_fenced_code;
            continue;
        }
        if in_fenced_code || trimmed.starts_with('>') {
            continue;
        }
        scan_line_for_mentions(line, &mut seen, &mut ordered);
        if ordered.len() >= MAX_MENTIONS_PER_POST {
            break;
        }
    }

    ordered
}

fn walk_nodes(nodes: &[Node], seen: &mut HashSet<String>, ordered: &mut Vec<String>) {
    for node in nodes {
        if ordered.len() >= MAX_MENTIONS_PER_POST {
            return;
        }
        match node {
            Node::Text(t) => scan_line_for_mentions(t, seen, ordered),
            Node::Verbatim { .. } | Node::SelfClosing { .. } => {}
            Node::Element { name, children, .. } => {
                if matches!(
                    name.as_str(),
                    "quote"
                        | "url"
                        | "iurl"
                        | "email"
                        | "img"
                        | "youtube"
                        | "vimeo"
                        | "media"
                        | "video"
                        | "pdf"
                ) {
                    continue;
                }
                if name == "member" {
                    let raw = crate::render::collect_raw_text(children);
                    let candidate = raw.trim().trim_start_matches('@');
                    if (3..=32).contains(&candidate.len())
                        && candidate.as_bytes()[0].is_ascii_alphanumeric()
                        && candidate
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
                    {
                        let lower = candidate.to_ascii_lowercase();
                        if seen.insert(lower.clone()) {
                            ordered.push(lower);
                        }
                    }
                    continue;
                }
                walk_nodes(children, seen, ordered);
            }
        }
    }
}

fn scan_line_for_mentions(text: &str, seen: &mut HashSet<String>, ordered: &mut Vec<String>) {
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut in_inline_code = false;

    while i < bytes.len() && ordered.len() < MAX_MENTIONS_PER_POST {
        if bytes[i] == b'`' {
            in_inline_code = !in_inline_code;
            i += 1;
            continue;
        }
        if !in_inline_code && bytes[i] == b'@' {
            let boundary_ok = i == 0
                || text[..i]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_whitespace() || matches!(c, '(' | '[' | ',' | ':'));
            if boundary_ok {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric()
                        || matches!(bytes[end], b'.' | b'_' | b'-'))
                {
                    end += 1;
                }
                let candidate = text[start..end].trim_end_matches('.');
                if (3..=32).contains(&candidate.len())
                    && candidate.as_bytes()[0].is_ascii_alphanumeric()
                {
                    let lower = candidate.to_ascii_lowercase();
                    if seen.insert(lower.clone()) {
                        ordered.push(lower);
                    }
                }
                i = end.max(start);
                continue;
            }
        }
        let Some(ch) = text[i..].chars().next() else {
            break;
        };
        i += ch.len_utf8();
    }
}
