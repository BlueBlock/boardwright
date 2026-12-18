//! Power-user structured forum search query parser.
//!
//! Supports operators alongside standard full-text terms:
//! - `author:<username>`
//! - `board:<slug>`
//! - `tag:<slug>`
//! - `is:solved`
//! - `has:attachment`
//! - `in:title`
//! - `before:YYYY-MM-DD`
//! - `after:YYYY-MM-DD`
//! - `rating:>=N` / `min-rating:N` (`1`..=`5`)

use chrono::{DateTime, NaiveDate, TimeZone as _, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchSort {
    #[default]
    Relevance,
    Newest,
    Oldest,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedSearchQuery {
    pub text_terms: String,
    pub author: Option<String>,
    pub board_slug: Option<String>,
    pub tag_slug: Option<String>,
    pub only_solved: bool,
    pub has_attachment: bool,
    pub in_title_only: bool,
    pub after: Option<DateTime<Utc>>,
    pub before: Option<DateTime<Utc>>,
    pub min_rating: Option<u8>,
    pub sort: SearchSort,
}

impl ParsedSearchQuery {
    #[must_use]
    pub fn has_any_criteria(&self) -> bool {
        !self.text_terms.trim().is_empty()
            || self.author.is_some()
            || self.board_slug.is_some()
            || self.tag_slug.is_some()
            || self.only_solved
            || self.has_attachment
            || self.after.is_some()
            || self.before.is_some()
            || self.min_rating.is_some()
    }
}

/// Parses a raw user search string into structured filters + remaining FTS terms.
#[must_use]
pub fn parse_search_query(raw: &str) -> ParsedSearchQuery {
    let mut out = ParsedSearchQuery::default();
    let mut text_parts: Vec<String> = Vec::new();

    for token in split_tokens_preserving_quotes(raw) {
        if let Some((key, val)) = token.split_once(':')
            && !token.starts_with('"')
            && !val.is_empty()
        {
            let k = key.to_ascii_lowercase();
            let v = val.trim_matches('"').trim();
            match k.as_str() {
                "author" | "from" | "user" => {
                    let clean = v.trim_start_matches('@').to_ascii_lowercase();
                    if !clean.is_empty() {
                        out.author = Some(clean);
                        continue;
                    }
                }
                "board" | "inboard" => {
                    let clean = v.to_ascii_lowercase();
                    if !clean.is_empty() {
                        out.board_slug = Some(clean);
                        continue;
                    }
                }
                "tag" => {
                    let clean = v.trim_start_matches('#').to_ascii_lowercase();
                    if !clean.is_empty() {
                        out.tag_slug = Some(clean);
                        continue;
                    }
                }
                "is" if v.eq_ignore_ascii_case("solved") => {
                    out.only_solved = true;
                    continue;
                }
                "has"
                    if v.eq_ignore_ascii_case("attachment")
                        || v.eq_ignore_ascii_case("file")
                        || v.eq_ignore_ascii_case("image") =>
                {
                    out.has_attachment = true;
                    continue;
                }
                "in" if v.eq_ignore_ascii_case("title") => {
                    out.in_title_only = true;
                    continue;
                }
                "after" => {
                    if let Ok(d) = NaiveDate::parse_from_str(v, "%Y-%m-%d")
                        && let Some(dt) = d.and_hms_opt(0, 0, 0)
                    {
                        out.after = Some(Utc.from_utc_datetime(&dt));
                        continue;
                    }
                }
                "before" => {
                    if let Ok(d) = NaiveDate::parse_from_str(v, "%Y-%m-%d")
                        && let Some(dt) = d.and_hms_opt(23, 59, 59)
                    {
                        out.before = Some(Utc.from_utc_datetime(&dt));
                        continue;
                    }
                }
                "rating" | "min-rating" | "min_rating" => {
                    let num_str = v.trim_start_matches(">=").trim_start_matches('>');
                    if let Ok(n) = num_str.parse::<u8>()
                        && (1..=5).contains(&n)
                    {
                        out.min_rating = Some(n);
                        continue;
                    }
                }
                _ => {}
            }
        }
        text_parts.push(token);
    }

    out.text_terms = text_parts.join(" ");
    out
}

fn split_tokens_preserving_quotes(raw: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in raw.chars() {
        if ch == '"' {
            in_quotes = !in_quotes;
            cur.push(ch);
        } else if ch.is_whitespace() && !in_quotes {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_operators_and_preserves_quoted_phrases() {
        let q = parse_search_query(
            r#"author:@Alice board:homelab tag:#rust is:solved has:attachment in:title after:2025-01-01 before:2026-12-31 rating:>=4 "nvme raid" tuning"#,
        );
        assert_eq!(q.author.as_deref(), Some("alice"));
        assert_eq!(q.board_slug.as_deref(), Some("homelab"));
        assert_eq!(q.tag_slug.as_deref(), Some("rust"));
        assert!(q.only_solved);
        assert!(q.has_attachment);
        assert!(q.in_title_only);
        assert!(q.after.is_some());
        assert!(q.before.is_some());
        assert_eq!(q.min_rating, Some(4));
        assert_eq!(q.text_terms, r#""nvme raid" tuning"#);
    }
}
