use std::collections::HashMap;

use bw_bbcode::{
    AttachmentRef, ParseLimits, RenderContext, SmileyDef, parse_with_diagnostics, render_bbcode,
    render_markdown,
};

#[test]
fn renders_core_formatting_and_smf_entities() {
    let raw = "[b]Hello &amp; Welcome[/b]<br />[i]Test[/i] [color=#1d5fb8]Blue[/color] [size=5]Big[/size]";
    let out = render_bbcode(raw, &RenderContext::default(), &[]);

    assert!(
        out.html
            .contains("<strong>Hello &amp; Welcome</strong><br>")
    );
    assert!(out.html.contains("<em>Test</em>"));
    assert!(out.html.contains("color:#1d5fb8") || out.html.contains("color: #1d5fb8"));
    assert!(out.html.contains("font-size:1.4em") || out.html.contains("font-size: 1.4em"));
    assert_eq!(out.diagnostics.html_br_count, 1);
    assert_eq!(out.diagnostics.html_entity_count, 1);
}

#[test]
fn blocks_xss_and_double_decode_attacks() {
    let vectors = [
        "<script>alert(1)</script>",
        "<img src=x onerror=alert(1)>",
        "<svg onload=alert(1)>",
        "[url=javascript:alert(1)]click[/url]",
        "[url=JaVaScRiPt:alert(1)]click[/url]",
        "[url=&#106;&#97;vascript:alert(1)]click[/url]",
        "[img]data:text/html,<script>alert(1)</script>[/img]",
        "&amp;lt;script&amp;gt;alert(1)&amp;lt;/script&amp;gt;",
        "&#x3C;script&#x3E;alert(1)&#x3C;/script&#x3E;",
        "[color=red;background:url(https://evil.test/x)]text[/color]",
        "[size=99999px]huge[/size]",
        "[font=Arial;}body{display:none]badfont[/font]",
        "[html]<script>alert(1)</script><iframe src=evil></iframe>[/html]",
    ];

    for v in vectors {
        let out = render_bbcode(v, &RenderContext::default(), &[]);
        let lower = out.html.to_ascii_lowercase();
        assert!(
            !lower.contains("<script"),
            "XSS script tag leaked for: {v} => {}",
            out.html
        );
        assert!(
            !lower.contains("<img"),
            "XSS img tag leaked for: {v} => {}",
            out.html
        );
        assert!(
            !lower.contains("<svg"),
            "XSS svg tag leaked for: {v} => {}",
            out.html
        );
        assert!(
            !lower.contains("<a "),
            "Unexpected anchor leaked for: {v} => {}",
            out.html
        );
        assert!(
            !lower.contains("href="),
            "Unexpected href leaked for: {v} => {}",
            out.html
        );
        assert!(
            !lower.contains("javascript:"),
            "XSS javascript: URI leaked for: {v} => {}",
            out.html
        );
        assert!(
            !lower.contains("<iframe"),
            "Unexpected iframe leaked for: {v} => {}",
            out.html
        );
        assert!(
            !lower.contains("background:"),
            "CSS injection leaked for: {v} => {}",
            out.html
        );
    }
}

#[test]
fn isolates_malformed_nesting_inside_quote_block() {
    let raw = "[quote author=\"Ada\" link=topic=10.msg42#msg42 date=1700000000][color=red][b]Unclosed inside quote[/quote] Outside text";
    let out = render_bbcode(raw, &RenderContext::default(), &[]);

    assert!(out.html.contains("data-quote-author=\"Ada\""));
    assert!(out.html.contains("data-quote-post-id=\"42\""));
    assert!(out.html.contains("/posts/42"));
    assert!(out.html.contains("Outside text"));
    // Verify the unclosed [color] / [b] inside the quote closed before "Outside text"
    let quote_end = out
        .html
        .find("</blockquote>")
        .expect("quote closing tag present");
    let outside_pos = out.html.find("Outside text").expect("outside text present");
    assert!(quote_end < outside_pos);
    assert!(out.diagnostics.malformed_nesting_count >= 2);
}

#[test]
fn enforces_depth_and_node_dos_bounds_without_panicking() {
    let deep = format!("{}hello{}", "[b]".repeat(1000), "[/b]".repeat(1000));
    let out = render_bbcode(&deep, &RenderContext::default(), &[]);
    assert!(out.html.contains("hello"));

    let many = "[br]".repeat(60_000);
    let diag = parse_with_diagnostics(&many, ParseLimits::default());
    assert!(diag.recognized_tags.get("br").copied().unwrap_or(0) <= 50_000);
}

#[test]
fn prevents_cross_post_attachment_idor_and_enforces_http_img_policy() {
    let mut attachments = HashMap::new();
    attachments.insert(
        7,
        AttachmentRef {
            id: 7,
            filename: "diagram.png".to_string(),
            is_image: true,
            has_thumbnail: true,
            ..AttachmentRef::default()
        },
    );
    let ctx = RenderContext {
        base_path: "/forum",
        allow_http_images: false,
        smileys: &[],
        post_attachments: &attachments,
        custom_renderer: None,
    };

    let raw = "[attach=7] [attach]7[/attach] [attach=999] [img]https://cdn.example.org/a.png[/img] [img]http://legacy.example.org/b.png[/img]";
    let out = render_bbcode(raw, &ctx, &[]);

    assert!(out.html.contains("/forum/attachments/7?thumb=1"));
    assert!(out.html.contains("[Attachment #999 unavailable]"));
    assert!(
        out.html
            .contains("<img src=\"https://cdn.example.org/a.png\"")
    );
    assert!(out.html.contains("referrerpolicy=\"no-referrer\""));
    assert!(out.html.contains("class=\"bw-external-img-link\""));
    assert!(
        !out.html
            .contains("<img src=\"http://legacy.example.org/b.png\"")
    );
    assert_eq!(out.diagnostics.http_external_img_count, 1);
}

#[test]
fn verbatim_code_and_nobbc_disable_inner_tags_and_smileys() {
    let smileys = vec![SmileyDef {
        code: ":)".to_string(),
        filename: "smile.png".to_string(),
        description: "Smile".to_string(),
    }];
    let ctx = RenderContext {
        smileys: &smileys,
        ..RenderContext::default()
    };

    let raw = "Hello :) [code=rust]let s = \"[b]not bold[/b] :)\";[/code] [nobbc][i]literal[/i] :)[/nobbc]";
    let out = render_bbcode(raw, &ctx, &[]);

    assert!(out.html.contains("class=\"bw-smiley\""));
    assert!(
        out.html
            .contains("<code>let s = \"[b]not bold[/b] :)\";</code>")
    );
    assert!(out.html.contains("[i]literal[/i] :)"));
}

#[test]
fn preserves_unknown_custom_tags_and_supports_plugin_custom_tags() {
    let raw = "[unknown_mod]Keep me visible[/unknown_mod] [dice]2d6[/dice]";
    let custom_fn = |name: &str, _def: Option<&str>, _attrs: &[(String, String)], inner: &str| {
        if name == "dice" {
            Some(format!(
                "<span class=\"bw-action-me\">Rolled: {inner}</span>"
            ))
        } else {
            None
        }
    };
    let ctx = RenderContext {
        custom_renderer: Some(&custom_fn),
        ..RenderContext::default()
    };

    let out = render_bbcode(raw, &ctx, &["dice"]);
    assert!(
        out.html
            .contains("[unknown_mod]Keep me visible[/unknown_mod]")
    );
    assert!(out.html.contains("Rolled: 2d6"));
    assert_eq!(
        out.diagnostics.unknown_tags.get("unknown_mod").copied(),
        Some(1)
    );
}

#[test]
fn markdown_escapes_raw_html_and_extracts_clean_fts_and_mentions() {
    let md = "Hello @Ada_L and @bob_2!\n\n> @quoted_user should not ping\n\n<script>alert(1)</script>\n\n```rust\nlet x = \"@code_user\";\n```";
    let out = render_markdown(md, &RenderContext::default());

    assert!(!out.html.contains("<script>"));
    assert!(out.html.contains("&lt;script&gt;"));
    assert_eq!(out.mentions, vec!["ada_l".to_string(), "bob_2".to_string()]);
    assert!(out.plain_text.contains("Hello @Ada_L and @bob_2!"));

    let bb = "[quote author=old]@ignored_quote[/quote] Ping @Alice, @Bob, and @Alice again [code]@not_this[/code]";
    let bb_out = render_bbcode(bb, &RenderContext::default(), &[]);
    assert_eq!(
        bb_out.mentions,
        vec!["alice".to_string(), "bob".to_string()]
    );
    assert!(!bb_out.plain_text.contains("author=old"));
}

#[test]
fn renders_member_youtube_video_pdf_and_hide_tags_safely() {
    let ctx = RenderContext {
        base_path: "/forum",
        ..RenderContext::default()
    };
    let raw = concat!(
        "Ping [member=42]Alice_42[/member] and [member=bad]Bob[/member] ",
        "[youtube]dQw4w9WgXcQ[/youtube] ",
        "[youtube]https://youtu.be/abcDEF123_-?t=10[/youtube] ",
        "[youtube]javascript:alert(1)[/youtube] ",
        "[video]https://example.org/clip.mp4[/video] ",
        "[pdf=https://example.org/doc.pdf]Spec PDF[/pdf] ",
        "[pdf]javascript:evil()[/pdf] ",
        "[hide=Details]Secret note[/hide]"
    );

    let out = render_bbcode(raw, &ctx, &[]);
    assert!(out.html.contains("class=\"bw-mention\""));
    assert!(out.html.contains("href=\"/forum/users/42\""));
    assert!(out.html.contains(">@Alice_42</a>"));
    assert!(out.html.contains("<span class=\"bw-mention\">@Bob</span>"));
    assert!(
        out.html
            .contains("href=\"https://www.youtube.com/watch?v=dQw4w9WgXcQ\"")
    );
    assert!(
        out.html
            .contains("href=\"https://www.youtube.com/watch?v=abcDEF123_-&amp;t=10s\"")
    );
    assert!(out.html.contains("data-bw-start=\"10\""));
    assert!(out.html.contains("data-bw-embed=\"youtube\""));
    assert!(out.html.contains("href=\"https://example.org/clip.mp4\""));
    assert!(out.html.contains("href=\"https://example.org/doc.pdf\""));
    assert!(out.html.contains("[PDF: Spec PDF]"));
    assert!(out.html.contains("<summary>Hidden: Details</summary>"));
    assert!(!out.html.contains("href=\"javascript:"));
    assert!(!out.html.contains("<iframe"));
    assert_eq!(
        out.mentions,
        vec!["alice_42".to_string(), "bob".to_string()]
    );
    assert!(out.diagnostics.unknown_tags.is_empty());
}

#[test]
fn markdown_renders_spoiler_blocks_and_escapes_xss() {
    let md = "Before\n\n[spoiler=Plot <script>Twist</script>]\n**Hidden** <img src=x onerror=alert(1)>\n[/spoiler]\n\nAfter";
    let out = render_markdown(md, &RenderContext::default());
    assert!(out.html.contains("class=\"bw-spoiler\""));
    assert!(
        out.html
            .contains("<summary>Plot &lt;script&gt;Twist&lt;/script&gt;</summary>")
    );
    assert!(out.html.contains("<strong>Hidden</strong>"));
    assert!(out.html.contains("&lt;img"));
    assert!(!out.html.contains("<img"));
    assert!(!out.html.contains("<script>"));
}
