//! Single-pass normalization for SMF-encoded `<br />` sequences and HTML entities.

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct NormalizeStats {
    pub html_br_count: u64,
    pub html_entity_count: u64,
}

/// Normalizes historical SMF storage artifacts (`<br />` -> `\n` and single-pass HTML
/// character entity decoding) prior to BBCode tokenization.
///
/// Never performs a second pass over decoded output, preventing double-decode XSS.
pub fn normalize_smf_body(input: &str) -> (String, NormalizeStats) {
    let mut out = String::with_capacity(input.len());
    let mut stats = NormalizeStats::default();
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'<'
            && let Some(br_len) = match_br_tag(&input[i..])
        {
            out.push('\n');
            stats.html_br_count += 1;
            i += br_len;
            continue;
        }

        if bytes[i] == b'&'
            && let Some((decoded, adv)) = decode_entity(&input[i..])
        {
            out.push(decoded);
            stats.html_entity_count += 1;
            i += adv;
            continue;
        }

        let Some(ch) = input[i..].chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }

    (out, stats)
}

/// Decodes HTML entities inside short metadata strings (subjects, titles, board names).
pub fn decode_html_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'&'
            && let Some((decoded, adv)) = decode_entity(&input[i..])
        {
            out.push(decoded);
            i += adv;
            continue;
        }
        let Some(ch) = input[i..].chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn match_br_tag(slice: &str) -> Option<usize> {
    let bytes = slice.as_bytes();
    if bytes.len() < 4 {
        return None;
    }
    if !(bytes[0] == b'<'
        && (bytes[1] == b'b' || bytes[1] == b'B')
        && (bytes[2] == b'r' || bytes[2] == b'R'))
    {
        return None;
    }
    let mut pos = 3;
    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }
    if pos < bytes.len() && bytes[pos] == b'/' {
        pos += 1;
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
    }
    if pos < bytes.len() && bytes[pos] == b'>' {
        Some(pos + 1)
    } else {
        None
    }
}

fn decode_entity(slice: &str) -> Option<(char, usize)> {
    let semi = slice[1..].find(';')?;
    if semi == 0 || semi > 12 {
        return None;
    }
    let body = &slice[1..1 + semi];
    let total_len = semi + 2;

    if let Some(hex_str) = body.strip_prefix("#x").or_else(|| body.strip_prefix("#X")) {
        let code = u32::from_str_radix(hex_str, 16).ok()?;
        let ch = valid_entity_char(code)?;
        return Some((ch, total_len));
    }

    if let Some(dec_str) = body.strip_prefix('#') {
        let code = dec_str.parse::<u32>().ok()?;
        let ch = valid_entity_char(code)?;
        return Some((ch, total_len));
    }

    let ch = match body {
        "quot" => '"',
        "apos" => '\'',
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "nbsp" => '\u{00A0}',
        _ => return None,
    };
    Some((ch, total_len))
}

fn valid_entity_char(code: u32) -> Option<char> {
    let ch = char::from_u32(code)?;
    if ch == '\0' || (ch.is_control() && ch != '\t' && ch != '\n' && ch != '\r') {
        return None;
    }
    Some(ch)
}
