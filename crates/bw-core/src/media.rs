//! Lossless pure-Rust EXIF/GPS/XMP metadata stripping for uploaded images (JPEG, PNG, WebP)
//! and internal forum link extraction for wiki-grade topic backlinks.

use std::collections::BTreeSet;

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
