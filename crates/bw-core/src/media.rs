//! Lossless pure-Rust EXIF/GPS/XMP metadata stripping for uploaded images (JPEG, PNG, WebP)
//! and internal forum link extraction for wiki-grade topic backlinks.

use std::collections::{BTreeSet, HashMap};

use sha2::{Digest as _, Sha256};

/// Strips EXIF, GPS, XMP, IPTC, and text comment metadata losslessly from JPEG, PNG, and WebP
/// images without re-compressing pixel data. Returns original bytes unchanged if the input is
/// not a supported image format or is malformed.
#[must_use]
pub fn strip_image_metadata(mime_type: &str, bytes: &[u8]) -> Vec<u8> {
    match mime_type {
        "image/jpeg" => strip_jpeg_metadata(bytes).unwrap_or_else(|| bytes.to_vec()),
        "image/png" => strip_png_metadata(bytes).unwrap_or_else(|| bytes.to_vec()),
        "image/webp" => strip_webp_metadata(bytes).unwrap_or_else(|| bytes.to_vec()),
        _ => bytes.to_vec(),
    }
}

/// Strips JPEG `APP1`–`APP15` (except `APP0` JFIF and `APP14` Adobe color transform) and `COM`
/// comment segments while preserving all entropy-coded scan data untouched.
fn strip_jpeg_metadata(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&[0xFF, 0xD8]);
    let mut i = 2usize;

    while i < bytes.len() {
        if bytes[i] != 0xFF {
            return None;
        }
        // Skip fill 0xFF bytes
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let marker = bytes[i];
        i += 1;

        // Standalone markers without length: SOI, EOI, RST0..RST7, TEM
        if marker == 0xD9 {
            out.extend_from_slice(&[0xFF, 0xD9]);
            return Some(out);
        }
        if marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            out.extend_from_slice(&[0xFF, marker]);
            continue;
        }

        // Start of Scan (SOS 0xDA): copy marker + rest of file verbatim (entropy-coded image data)
        if marker == 0xDA {
            out.extend_from_slice(&[0xFF, 0xDA]);
            out.extend_from_slice(&bytes[i..]);
            return Some(out);
        }

        if i + 2 > bytes.len() {
            return None;
        }
        let seg_len = usize::from(u16::from_be_bytes([bytes[i], bytes[i + 1]]));
        if seg_len < 2 || i + seg_len > bytes.len() {
            return None;
        }

        // Drop APP1 (EXIF/XMP), APP2..APP13 (ICC/IPTC/Photoshop), APP15, and COM (0xFE).
        // Keep APP0 (0xE0 JFIF) and APP14 (0xEE Adobe CMYK/YCCK color tag).
        let is_metadata = ((0xE1..=0xEF).contains(&marker) && marker != 0xEE) || marker == 0xFE;
        if !is_metadata {
            out.extend_from_slice(&[0xFF, marker]);
            out.extend_from_slice(&bytes[i..i + seg_len]);
        }
        i += seg_len;
    }

    Some(out)
}

/// Strips PNG `eXIf`, `tEXt`, `zTXt`, `iTXt`, and `tIME` chunks while keeping all image,
/// color-space, transparency, and APNG animation chunks intact.
fn strip_png_metadata(bytes: &[u8]) -> Option<Vec<u8>> {
    const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() < 8 || &bytes[..8] != PNG_SIG {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(PNG_SIG);
    let mut i = 8usize;

    while i + 12 <= bytes.len() {
        let chunk_len =
            u32::from_be_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]) as usize;
        let total = 12usize.checked_add(chunk_len)?;
        if i + total > bytes.len() {
            return None;
        }
        let chunk_type = &bytes[i + 4..i + 8];
        let drop_chunk = matches!(chunk_type, b"eXIf" | b"tEXt" | b"zTXt" | b"iTXt" | b"tIME");
        if !drop_chunk {
            out.extend_from_slice(&bytes[i..i + total]);
        }
        i += total;
        if chunk_type == b"IEND" {
            return Some(out);
        }
    }
    Some(out)
}

/// Strips RIFF WebP `EXIF` and `XMP ` chunks, updates `VP8X` feature flags, and recomputes
/// the RIFF payload length header.
fn strip_webp_metadata(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return None;
    }
    let mut body = Vec::with_capacity(bytes.len());
    body.extend_from_slice(b"WEBP");

    let mut i = 12usize;
    while i + 8 <= bytes.len() {
        let fourcc = &bytes[i..i + 4];
        let chunk_len =
            u32::from_le_bytes([bytes[i + 4], bytes[i + 5], bytes[i + 6], bytes[i + 7]]) as usize;
        let padded_len = chunk_len + (chunk_len & 1);
        let end = i.checked_add(8)?.checked_add(padded_len)?;
        if end > bytes.len() {
            return None;
        }
        if fourcc == b"EXIF" || fourcc == b"XMP " {
            i = end;
            continue;
        }
        let start_pos = body.len();
        body.extend_from_slice(&bytes[i..end]);
        // Clear EXIF (bit 3 = 0x08) and XMP (bit 2 = 0x04) flags in VP8X extended header.
        if fourcc == b"VP8X" && chunk_len >= 1 {
            body[start_pos + 8] &= !(0x08 | 0x04);
        }
        i = end;
    }

    let riff_size = u32::try_from(body.len()).ok()?;
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(&body);
    Some(out)
}

/// Extracts unique referenced internal topic IDs (`/topics/{id}...`) and post IDs (`/posts/{id}`)
/// from raw post Markdown or BBCode text for wiki-grade backlink indexing.
#[must_use]
pub fn extract_internal_topic_and_post_refs(body_raw: &str) -> (Vec<i64>, Vec<i64>) {
    let mut topic_ids = BTreeSet::new();
    let mut post_ids = BTreeSet::new();

    collect_path_ids(body_raw, "/topics/", &mut topic_ids);
    collect_path_ids(body_raw, "/posts/", &mut post_ids);

    (
        topic_ids.into_iter().take(50).collect(),
        post_ids.into_iter().take(50).collect(),
    )
}

fn collect_path_ids(haystack: &str, needle: &str, out: &mut BTreeSet<i64>) {
    let bytes = haystack.as_bytes();
    let mut offset = 0usize;
    while let Some(rel_idx) = haystack[offset..].find(needle) {
        let abs_idx = offset + rel_idx;
        let digit_start = abs_idx + needle.len();
        let mut digit_end = digit_start;
        while digit_end < bytes.len() && bytes[digit_end].is_ascii_digit() {
            digit_end += 1;
        }
        if digit_end > digit_start
            && let Ok(id) = haystack[digit_start..digit_end].parse::<i64>()
            && id > 0
        {
            out.insert(id);
        }
        offset = digit_start;
    }
}

/// Computes a deterministic SHA-256 hex digest for an external image URL.
#[must_use]
pub fn external_image_url_hash(url: &str) -> String {
    let mut h = Sha256::new();
    h.update(url.trim().as_bytes());
    hex::encode(h.finalize())
}

/// Builds a sharded `BlobStore` key for a mirrored external image (`external_images/aa/bb/<hash>.<ext>`).
#[must_use]
pub fn external_image_blob_key(url_hash: &str, ext: &str) -> String {
    let clean_hash: String = url_hash.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    let clean_ext: String = ext.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    let p1 = clean_hash.get(0..2).unwrap_or("00");
    let p2 = clean_hash.get(2..4).unwrap_or("00");
    let final_ext = if clean_ext.is_empty() {
        "bin"
    } else {
        clean_ext.as_str()
    };
    format!("external_images/{p1}/{p2}/{clean_hash}.{final_ext}")
}

/// Strict magic-byte detection for safe mirrorable raster images ONLY (JPEG, PNG, WebP, GIF).
/// Deliberately rejects SVG, HTML, XML, ICO, PDF, and arbitrary binaries.
#[must_use]
pub fn detect_mirrorable_image_mime(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        return Some(("image/jpeg", "jpg"));
    }
    if bytes.len() >= 8 && &bytes[0..8] == b"\x89PNG\r\n\x1a\n" {
        return Some(("image/png", "png"));
    }
    if bytes.len() >= 6 && (&bytes[0..6] == b"GIF87a" || &bytes[0..6] == b"GIF89a") {
        return Some(("image/gif", "gif"));
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(("image/webp", "webp"));
    }
    None
}

/// Checks whether a URL's host matches any domain in a comma/newline-separated denylist.
#[must_use]
pub fn is_external_image_domain_blocked(url: &str, blocked_domains_raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return true;
    };
    let Some(host) = parsed.host_str().map(str::to_ascii_lowercase) else {
        return true;
    };
    for token in blocked_domains_raw.split([',', '\n', '\r', ';', ' ']) {
        let rule = token.trim().trim_start_matches('.').to_ascii_lowercase();
        if rule.is_empty() {
            continue;
        }
        if host == rule || host.ends_with(&format!(".{rule}")) {
            return true;
        }
    }
    false
}

/// Extracts unique external `https://` and `http://` image URLs from rendered `<img ... src="...">` tags.
#[must_use]
pub fn extract_external_img_urls(html: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let mut seen = BTreeSet::new();
    let lower = html.to_ascii_lowercase();
    let mut pos = 0usize;

    while let Some(rel) = lower[pos..].find("<img") {
        let tag_start = pos + rel;
        let Some(tag_end_rel) = lower[tag_start..].find('>') else {
            break;
        };
        let tag_end = tag_start + tag_end_rel + 1;
        let tag_raw = &html[tag_start..tag_end];
        let tag_lower = &lower[tag_start..tag_end];
        if let Some(src_val) = extract_attr_value(tag_raw, tag_lower, "src") {
            let unescaped = src_val.replace("&amp;", "&");
            let trimmed = unescaped.trim();
            let tl = trimmed.to_ascii_lowercase();
            if (tl.starts_with("https://") || tl.starts_with("http://"))
                && !trimmed.chars().any(char::is_control)
                && seen.insert(trimmed.to_string())
            {
                urls.push(trimmed.to_string());
                if urls.len() >= 32 {
                    break;
                }
            }
        }
        pos = tag_end;
    }

    urls
}

/// Non-destructively substitutes mirrored external `<img src="...">` URLs with local `/media/external/{hash}` paths.
#[must_use]
pub fn rewrite_html_external_images(html: &str, url_to_local: &HashMap<String, String>) -> String {
    if url_to_local.is_empty() || !html.contains("<img") && !html.contains("<IMG") {
        return html.to_string();
    }
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len());
    let mut pos = 0usize;

    while let Some(rel) = lower[pos..].find("<img") {
        let tag_start = pos + rel;
        out.push_str(&html[pos..tag_start]);
        let Some(tag_end_rel) = lower[tag_start..].find('>') else {
            out.push_str(&html[tag_start..]);
            return out;
        };
        let tag_end = tag_start + tag_end_rel + 1;
        let tag_raw = &html[tag_start..tag_end];
        let tag_lower = &lower[tag_start..tag_end];

        if let Some((val_start, val_end, raw_val)) = extract_attr_span(tag_raw, tag_lower, "src") {
            let unescaped = raw_val.replace("&amp;", "&");
            if let Some(local_url) = url_to_local.get(unescaped.trim()) {
                out.push_str(&tag_raw[..val_start]);
                out.push_str(local_url);
                out.push_str(&tag_raw[val_end..]);
                pos = tag_end;
                continue;
            }
        }
        out.push_str(tag_raw);
        pos = tag_end;
    }
    out.push_str(&html[pos..]);
    out
}

fn extract_attr_value<'a>(tag_raw: &'a str, tag_lower: &str, attr: &str) -> Option<&'a str> {
    extract_attr_span(tag_raw, tag_lower, attr).map(|(_, _, v)| v)
}

fn extract_attr_span<'a>(
    tag_raw: &'a str,
    tag_lower: &str,
    attr: &str,
) -> Option<(usize, usize, &'a str)> {
    let needle = format!("{attr}=\"");
    let mut search_from = 0usize;
    while let Some(rel) = tag_lower[search_from..].find(&needle) {
        let abs = search_from + rel;
        let prev_ok = abs == 0
            || tag_lower
                .as_bytes()
                .get(abs - 1)
                .is_some_and(|b| b.is_ascii_whitespace());
        if prev_ok {
            let val_start = abs + needle.len();
            if let Some(end_rel) = tag_raw[val_start..].find('"') {
                let val_end = val_start + end_rel;
                return Some((val_start, val_end, &tag_raw[val_start..val_end]));
            }
        }
        search_from = abs + needle.len();
    }
    None
}

#[cfg(test)]
mod external_image_tests {
    use super::*;

    #[test]
    fn magic_byte_detector_allows_only_safe_raster_formats() {
        assert_eq!(
            detect_mirrorable_image_mime(&[0xFF, 0xD8, 0xFF, 0xE0]),
            Some(("image/jpeg", "jpg"))
        );
        assert_eq!(
            detect_mirrorable_image_mime(b"\x89PNG\r\n\x1a\nxxxx"),
            Some(("image/png", "png"))
        );
        assert_eq!(
            detect_mirrorable_image_mime(b"GIF89a\x01\x00"),
            Some(("image/gif", "gif"))
        );
        assert_eq!(
            detect_mirrorable_image_mime(b"RIFF\x00\x00\x00\x00WEBP"),
            Some(("image/webp", "webp"))
        );
        assert_eq!(detect_mirrorable_image_mime(b"<svg xmlns=\"x\"/>"), None);
        assert_eq!(detect_mirrorable_image_mime(b"<html><body>hi</body>"), None);
    }

    #[test]
    fn extract_and_rewrite_external_images_preserves_local_images() {
        let html = r#"<p><img src="https://cdn.example.net/photo.jpg?a=1&amp;b=2" alt="x"><img src="/attachments/5" alt="local"></p>"#;
        let urls = extract_external_img_urls(html);
        assert_eq!(urls, vec!["https://cdn.example.net/photo.jpg?a=1&b=2"]);

        let mut map = HashMap::new();
        map.insert(
            "https://cdn.example.net/photo.jpg?a=1&b=2".to_string(),
            "/media/external/deadbeef".to_string(),
        );
        let rewritten = rewrite_html_external_images(html, &map);
        assert!(rewritten.contains(r#"src="/media/external/deadbeef""#));
        assert!(rewritten.contains(r#"src="/attachments/5""#));
    }

    #[test]
    fn domain_denylist_matches_exact_and_subdomains() {
        assert!(is_external_image_domain_blocked(
            "https://img.evil.example/a.png",
            "evil.example, blocked.test"
        ));
        assert!(!is_external_image_domain_blocked(
            "https://good.example/a.png",
            "evil.example"
        ));
    }
}
