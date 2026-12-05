//! Clean-room SMF-compatible BBCode parser, Markdown renderer, `ammonia` HTML sanitizer,
//! FTS plaintext extractor, and `@mention` scanner for Boardwright.

pub mod lexer;
pub mod markdown;
pub mod mentions;
pub mod normalize;
pub mod parser;
pub mod plaintext;
pub mod render;
pub mod sanitize;

use std::collections::BTreeMap;

use serde::Serialize;

pub use parser::ParseLimits;
pub use render::{AttachmentRef, CustomTagDef, CustomTagRenderer, RenderContext, SmileyDef};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BodyFormat {
    SmfBbcode,
    Markdown,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct CorpusDiagnostics {
    pub recognized_tags: BTreeMap<String, u64>,
    pub unknown_tags: BTreeMap<String, u64>,
    pub malformed_nesting_count: u64,
    pub html_br_count: u64,
    pub html_entity_count: u64,
    pub http_external_img_count: u64,
    pub attach_tag_count: u64,
}

#[derive(Debug, Clone)]
pub struct RenderOutput {
    pub html: String,
    pub plain_text: String,
    pub mentions: Vec<String>,
    pub diagnostics: CorpusDiagnostics,
}

/// Renders raw `smf_bbcode` content through normalization, tolerant AST parsing,
/// safe HTML generation, and `ammonia` sanitization.
pub fn render_bbcode(raw: &str, ctx: &RenderContext<'_>, custom_tags: &[&str]) -> RenderOutput {
    let (normalized, norm_stats) = normalize::normalize_smf_body(raw);
    let tokens = lexer::tokenize(&normalized);
    let (ast, parse_stats) = parser::parse_tokens(tokens, ParseLimits::default(), custom_tags);
    let (raw_html, render_stats) = render::render_nodes(&ast, ctx);
    let html = sanitize::sanitize_html(&raw_html);
    let plain_text = plaintext::extract_bbcode_plain_text(&ast);
    let mentions = mentions::extract_mentions_from_ast(&ast);

    RenderOutput {
        html,
        plain_text,
        mentions,
        diagnostics: CorpusDiagnostics {
            recognized_tags: parse_stats.recognized_tags,
            unknown_tags: parse_stats.unknown_tags,
            malformed_nesting_count: parse_stats.malformed_nesting_count,
            html_br_count: norm_stats.html_br_count,
            html_entity_count: norm_stats.html_entity_count,
            http_external_img_count: render_stats.http_external_img_count,
            attach_tag_count: parse_stats.attach_tag_count,
        },
    }
}

/// Renders raw `markdown` content via `pulldown-cmark` (raw HTML escaped) + `ammonia` sanitization.
pub fn render_markdown(raw: &str, ctx: &RenderContext<'_>) -> RenderOutput {
    let raw_html = markdown::render_markdown_to_raw_html(raw, ctx);
    let html = sanitize::sanitize_html(&raw_html);
    let plain_text = markdown::extract_markdown_plain_text(raw);
    let mentions = mentions::extract_mentions_from_plain_markdown(raw);

    RenderOutput {
        html,
        plain_text,
        mentions,
        diagnostics: CorpusDiagnostics::default(),
    }
}

/// Streaming corpus diagnostic entry point used by `boardwright audit smf`.
pub fn parse_with_diagnostics(raw: &str, limits: ParseLimits) -> CorpusDiagnostics {
    let (normalized, norm_stats) = normalize::normalize_smf_body(raw);
    let tokens = lexer::tokenize(&normalized);
    let (ast, parse_stats) = parser::parse_tokens(tokens, limits, &[]);
    let ctx = RenderContext::default();
    let (_, render_stats) = render::render_nodes(&ast, &ctx);

    CorpusDiagnostics {
        recognized_tags: parse_stats.recognized_tags,
        unknown_tags: parse_stats.unknown_tags,
        malformed_nesting_count: parse_stats.malformed_nesting_count,
        html_br_count: norm_stats.html_br_count,
        html_entity_count: norm_stats.html_entity_count,
        http_external_img_count: render_stats.http_external_img_count,
        attach_tag_count: parse_stats.attach_tag_count,
    }
}
