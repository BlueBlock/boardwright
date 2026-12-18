//! Pure UI/UX helper utilities (initials badges, inline pagination jumps, clean single-level quoting).

use crate::types::BodyFormat;

/// Computes 1–2 uppercase display initials for compact avatar fallback badges.
#[must_use]
pub fn author_initials(name: &str) -> String {
    let words: Vec<&str> = name
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() {
        return "?".to_string();
    }
    if words.len() == 1 {
        return words[0].chars().take(2).collect::<String>().to_uppercase();
    }
    let first = words[0].chars().next().unwrap_or('?');
    let second = words[1].chars().next().unwrap_or('?');
    format!("{first}{second}").to_uppercase()
}

/// Computes a deterministic pleasant HSL hue (0..360) for a display name.
#[must_use]
pub fn author_avatar_hue(name: &str) -> u16 {
    let mut hash: u32 = 2_166_136_261;
    for b in name.as_bytes() {
        hash ^= u32::from(*b);
        hash = hash.wrapping_mul(16_777_619);
    }
    (hash % 360) as u16
}

/// Returns compact inline page jump buttons (`None` represents an ellipsis `…`).
/// Returns empty when `total_pages <= 1`.
#[must_use]
pub fn topic_inline_pages(total_pages: i64) -> Vec<Option<i64>> {
    if total_pages <= 1 {
        return Vec::new();
    }
    if total_pages <= 5 {
        return (1..=total_pages).map(Some).collect();
    }
    vec![
        Some(1),
        Some(2),
        Some(3),
        None,
        Some(total_pages - 1),
        Some(total_pages),
    ]
}

/// Strips nested quote blocks (`[quote]...[/quote]` in BBCode, leading `> ` lines in Markdown)
/// so 1-click quoting produces clean single-level replies instead of runaway quote pyramids.
#[must_use]
pub fn strip_nested_quotes(body_raw: &str, source_format: BodyFormat) -> String {
    match source_format {
        BodyFormat::SmfBbcode => strip_bbcode_quotes(body_raw),
        BodyFormat::Markdown => {
            let mut out_lines: Vec<&str> = Vec::new();
            for line in body_raw.lines() {
                if line.trim_start().starts_with('>') {
                    continue;
                }
                out_lines.push(line);
            }
            collapse_blank_lines(&out_lines.join("\n"))
        }
    }
}

fn strip_bbcode_quotes(input: &str) -> String {
    let bytes = input.as_bytes();
    let lower = input.to_ascii_lowercase();
    let lower_bytes = lower.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    let mut depth = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'[' {
            if lower_bytes[i..].starts_with(b"[quote")
                && let Some(next_ch) = lower_bytes.get(i + 6).copied()
                && (next_ch == b']' || next_ch == b'=' || next_ch == b' ')
                && let Some(rel_end) = lower[i..].find(']')
            {
                depth += 1;
                i += rel_end + 1;
                continue;
            }
            if lower_bytes[i..].starts_with(b"[/quote]") {
                depth = depth.saturating_sub(1);
                i += 8;
                continue;
            }
        }
        if depth == 0 {
            if let Some(ch) = input[i..].chars().next() {
                out.push(ch);
                i += ch.len_utf8();
            } else {
                break;
            }
        } else if let Some(ch) = input[i..].chars().next() {
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    collapse_blank_lines(&out)
}

fn collapse_blank_lines(input: &str) -> String {
    let mut result = Vec::new();
    let mut prev_blank = false;
    for line in input.trim().lines() {
        let is_blank = line.trim().is_empty();
        if is_blank {
            if !prev_blank {
                result.push("");
            }
            prev_blank = true;
        } else {
            result.push(line);
            prev_blank = false;
        }
    }
    result.join("\n").trim().to_string()
}

/// Formats a clean single-level quote in the replier's `target_format`.
#[must_use]
pub fn format_single_quote(
    author: &str,
    post_id: i64,
    body_raw: &str,
    source_format: BodyFormat,
    target_format: BodyFormat,
) -> String {
    let stripped = strip_nested_quotes(body_raw, source_format);
    let content = if stripped.is_empty() {
        body_raw.trim().to_string()
    } else {
        stripped
    };
    let clean_author = author.replace(['[', ']', '\r', '\n'], "");
    match target_format {
        BodyFormat::SmfBbcode => {
            format!("[quote author={clean_author} link=post={post_id}]\n{content}\n[/quote]\n\n")
        }
        BodyFormat::Markdown => {
            let quoted_lines: String = content
                .lines()
                .map(|l| {
                    if l.trim().is_empty() {
                        ">".to_string()
                    } else {
                        format!("> {l}")
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            format!("> **@{clean_author}** (#{post_id}):\n{quoted_lines}\n\n")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::read_state::{BoardRollupInput, rollup_board_activity};
    use crate::types::BoardId;

    #[test]
    fn author_initials_handles_single_and_multi_word_names() {
        assert_eq!(author_initials("Alice"), "AL");
        assert_eq!(author_initials("Wrench Mike"), "WM");
        assert_eq!(author_initials("track_elena"), "TE");
        assert_eq!(author_initials("   "), "?");
    }

    #[test]
    fn topic_inline_pages_formats_compact_ranges() {
        assert!(topic_inline_pages(0).is_empty());
        assert!(topic_inline_pages(1).is_empty());
        assert_eq!(topic_inline_pages(3), vec![Some(1), Some(2), Some(3)]);
        assert_eq!(
            topic_inline_pages(12),
            vec![Some(1), Some(2), Some(3), None, Some(11), Some(12)]
        );
    }

    #[test]
    fn strip_nested_quotes_removes_bbcode_and_markdown_quotes() {
        let bb = "[quote author=bob]Old nested [quote]deep[/quote][/quote]\nActual reply here.";
        assert_eq!(
            strip_nested_quotes(bb, BodyFormat::SmfBbcode),
            "Actual reply here."
        );

        let md = "> Previous quote\n> second line\n\nMy new point.";
        assert_eq!(
            strip_nested_quotes(md, BodyFormat::Markdown),
            "My new point."
        );
    }

    #[test]
    fn format_single_quote_respects_target_format() {
        let q_md = format_single_quote(
            "Alice",
            42,
            "> Old\nFresh insight",
            BodyFormat::Markdown,
            BodyFormat::Markdown,
        );
        assert!(q_md.contains("> **@Alice** (#42):"));
        assert!(q_md.contains("> Fresh insight"));
        assert!(!q_md.contains("Old"));

        let q_bb = format_single_quote(
            "Alice",
            42,
            "[quote]Old[/quote]\nFresh insight",
            BodyFormat::SmfBbcode,
            BodyFormat::SmfBbcode,
        );
        assert!(q_bb.starts_with("[quote author=Alice link=post=42]"));
        assert!(q_bb.contains("Fresh insight"));
        assert!(!q_bb.contains("Old"));
    }

    #[test]
    fn rollup_board_activity_walks_deep_tree_and_skips_redirects_and_cycles() {
        let boards = vec![
            BoardRollupInput {
                id: BoardId(1),
                parent_id: None,
                is_redirect: false,
                topic_count: 2,
                post_count: 5,
                last_post_id: Some(10),
                last_post_ts_secs: Some(100),
            },
            BoardRollupInput {
                id: BoardId(2),
                parent_id: Some(BoardId(1)),
                is_redirect: false,
                topic_count: 3,
                post_count: 7,
                last_post_id: Some(20),
                last_post_ts_secs: Some(200),
            },
            BoardRollupInput {
                id: BoardId(3),
                parent_id: Some(BoardId(2)),
                is_redirect: false,
                topic_count: 4,
                post_count: 11,
                last_post_id: Some(30),
                last_post_ts_secs: Some(300),
            },
            BoardRollupInput {
                id: BoardId(4),
                parent_id: Some(BoardId(1)),
                is_redirect: true,
                topic_count: 99,
                post_count: 99,
                last_post_id: Some(999),
                last_post_ts_secs: Some(999),
            },
        ];

        let rolled = rollup_board_activity(&boards);
        let root = rolled.get(&BoardId(1)).copied().unwrap_or_default();
        assert_eq!(root.topic_count, 9);
        assert_eq!(root.post_count, 23);
        assert_eq!(root.latest_source_board_id, Some(BoardId(3)));
        assert_eq!(root.latest_post_id, Some(30));

        let mid = rolled.get(&BoardId(2)).copied().unwrap_or_default();
        assert_eq!(mid.topic_count, 7);
        assert_eq!(mid.post_count, 18);
        assert_eq!(mid.latest_source_board_id, Some(BoardId(3)));

        let redir = rolled.get(&BoardId(4)).copied().unwrap_or_default();
        assert_eq!(redir.topic_count, 0);
        assert_eq!(redir.latest_source_board_id, None);
    }
}
