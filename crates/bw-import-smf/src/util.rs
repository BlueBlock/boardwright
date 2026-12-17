//! Clean-room SMF helper utilities: prefix validation, DSN masking, HTML entity decoding,
//! hash classification, upload dir parsing, IP parsing, and minimal CIDR decomposition.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Component, Path, PathBuf};

use bw_core::types::PasswordScheme;
use ipnet::{IpNet, Ipv4Net, Ipv6Net};
use url::Url;

use crate::SmfError;

/// Strictly validates table prefix against `^[A-Za-z0-9_]+$` (length 1..=64).
pub fn validate_prefix(prefix: &str) -> Result<(), SmfError> {
    if prefix.is_empty()
        || prefix.len() > 64
        || !prefix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(SmfError::InvalidArgs(format!(
            "invalid table prefix '{prefix}': must match ^[A-Za-z0-9_]+$"
        )));
    }
    Ok(())
}

/// Masks passwords inside a MySQL DSN before terminal logging. Never emit raw DSN to reports.
#[must_use]
pub fn mask_dsn_password(dsn: &str) -> String {
    if let Ok(mut parsed) = Url::parse(dsn) {
        if parsed.password().is_some() {
            let _ = parsed.set_password(Some("***"));
        }
        return parsed.to_string();
    }
    "mysql://***".to_string()
}

/// Generates a clean lowercase ASCII URL slug matching `bw-web`.
#[must_use]
pub fn slugify(title: &str) -> String {
    let mut out = String::with_capacity(title.len().min(80));
    let mut prev_dash = true;
    for ch in title.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= 80 {
            break;
        }
    }
    out.trim_end_matches('-').to_string()
}

/// Decodes common HTML character references stored by SMF in subjects/titles/board names.
#[must_use]
pub fn decode_smf_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after_amp = &rest[amp + 1..];
        if let Some(semi) = after_amp.find(';')
            && semi <= 12
        {
            let entity = &after_amp[..semi];
            if let Some(ch) = decode_single_entity(entity) {
                out.push(ch);
                rest = &after_amp[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after_amp;
    }
    out.push_str(rest);
    out
}

fn decode_single_entity(entity: &str) -> Option<char> {
    match entity {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" | "#039" | "#39" => Some('\''),
        "nbsp" => Some(' '),
        _ if entity.starts_with("#x") || entity.starts_with("#X") => {
            let code = u32::from_str_radix(&entity[2..], 16).ok()?;
            (code != 0).then(|| char::from_u32(code)).flatten()
        }
        _ if entity.starts_with('#') => {
            let code = entity[1..].parse::<u32>().ok()?;
            (code != 0).then(|| char::from_u32(code)).flatten()
        }
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClassifiedPassword {
    Bcrypt,
    Sha1,
    EmptyOrDisabled,
    Unknown,
}

/// Classifies an SMF `members.passwd` value without printing or retaining secret material.
#[must_use]
pub fn classify_password_hash(raw: &str) -> ClassifiedPassword {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ClassifiedPassword::EmptyOrDisabled;
    }
    if (trimmed.starts_with("$2y$") || trimmed.starts_with("$2b$") || trimmed.starts_with("$2a$"))
        && trimmed.len() == 60
    {
        return ClassifiedPassword::Bcrypt;
    }
    if trimmed.len() == 40 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return ClassifiedPassword::Sha1;
    }
    ClassifiedPassword::Unknown
}

#[must_use]
pub fn to_bw_password_scheme(c: ClassifiedPassword) -> PasswordScheme {
    match c {
        ClassifiedPassword::Bcrypt => PasswordScheme::SmfBcrypt,
        ClassifiedPassword::Sha1 => PasswordScheme::SmfSha1,
        ClassifiedPassword::EmptyOrDisabled | ClassifiedPassword::Unknown => {
            PasswordScheme::Disabled
        }
    }
}

/// Parses a CLI `--attachments-dir` argument: `<PATH>` (default folder `1`) or `<id>=<PATH>`.
pub fn parse_attachment_dir_arg(spec: &str) -> Result<(Option<i32>, PathBuf), SmfError> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err(SmfError::InvalidArgs(
            "--attachments-dir cannot be empty".to_string(),
        ));
    }
    if let Some((left, right)) = trimmed.split_once('=')
        && !left.is_empty()
        && left.bytes().all(|b| b.is_ascii_digit())
    {
        let id = left.parse::<i32>().map_err(|_| {
            SmfError::InvalidArgs(format!("invalid attachment folder id in '{spec}'"))
        })?;
        return Ok((Some(id), PathBuf::from(right.trim())));
    }
    Ok((None, PathBuf::from(trimmed)))
}

/// Parses SMF `settings.attachmentUploadDir` supporting:
/// - JSON object (`{"1":"/path", "2":"/path2"}`)
/// - PHP serialized associative array (`a:N:{i:1;s:L:"/path";...}`)
/// - Plain path string (mapped to folder `1`)
///
/// Applies CLI overrides (`<id>=<PATH>` or `<PATH>` overriding default folder `1`).
#[must_use]
pub fn parse_attachment_upload_dirs(
    raw: Option<&str>,
    overrides: &[(Option<i32>, PathBuf)],
) -> BTreeMap<i32, PathBuf> {
    let mut dirs = BTreeMap::new();
    if let Some(raw_str) = raw.map(str::trim).filter(|s| !s.is_empty()) {
        if raw_str.starts_with('{') {
            if let Ok(map) = serde_json::from_str::<BTreeMap<String, String>>(raw_str) {
                for (k, v) in map {
                    if let Ok(id) = k.parse::<i32>()
                        && !v.trim().is_empty()
                    {
                        dirs.insert(id, PathBuf::from(v.trim()));
                    }
                }
            }
        } else if raw_str.starts_with("a:") {
            parse_php_serialized_string_map(raw_str, &mut dirs);
        } else {
            dirs.insert(1, PathBuf::from(raw_str));
        }
    }

    for (maybe_id, path) in overrides {
        dirs.insert(maybe_id.unwrap_or(1), path.clone());
    }
    dirs
}

fn parse_php_serialized_string_map(raw: &str, out: &mut BTreeMap<i32, PathBuf>) {
    // Minimal clean-room reader for PHP serialized `a:N:{i:<int>;s:<len>:"<str>";...}`
    // or string keys `s:<len>:"<num>";s:<len>:"<str>";`.
    let Some((_, inner)) = raw.split_once('{') else {
        return;
    };
    let bytes = inner.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() || bytes[pos] == b'}' {
            break;
        }
        let Some((key_id, next_pos)) = parse_php_int_or_str_id(inner, pos) else {
            break;
        };
        pos = next_pos;
        let Some((path_str, next_pos)) = parse_php_string(inner, pos) else {
            break;
        };
        pos = next_pos;
        if let Some(id) = key_id
            && !path_str.trim().is_empty()
        {
            out.insert(id, PathBuf::from(path_str.trim()));
        }
    }
}

fn parse_php_int_or_str_id(s: &str, start: usize) -> Option<(Option<i32>, usize)> {
    let sub = &s[start..];
    if let Some(rest) = sub.strip_prefix("i:") {
        let semi = rest.find(';')?;
        let id = rest[..semi].trim().parse::<i32>().ok();
        return Some((id, start + 2 + semi + 1));
    }
    if sub.starts_with("s:") {
        let (val, next) = parse_php_string(s, start)?;
        return Some((val.trim().parse::<i32>().ok(), next));
    }
    None
}

fn parse_php_string(s: &str, start: usize) -> Option<(String, usize)> {
    let sub = &s[start..];
    let rest = sub.strip_prefix("s:")?;
    let colon = rest.find(':')?;
    let byte_len = rest[..colon].parse::<usize>().ok()?;
    let after_colon = &rest[colon + 1..];
    let quoted = after_colon.strip_prefix('"')?;
    if quoted.len() < byte_len {
        return None;
    }
    let val = quoted[..byte_len].to_string();
    let after_val = &quoted[byte_len..];
    if !after_val.starts_with("\";") {
        return None;
    }
    let consumed = 2 + colon + 1 + 1 + byte_len + 2;
    Some((val, start + consumed))
}

/// Resolves an SMF attachment file on disk in spec candidate order:
/// 1. `{dir}/{id_attach}_{file_hash}`
/// 2. `{dir}/{id_attach}_{file_hash}.dat`
/// 3. `{dir}/{id_attach}_{sanitized_filename}` (legacy unhashed fallback when `file_hash` empty)
#[must_use]
pub fn resolve_attachment_path(
    dirs: &BTreeMap<i32, PathBuf>,
    id_folder: i32,
    id_attach: i64,
    file_hash: &str,
    filename: &str,
) -> Option<PathBuf> {
    let dir = dirs
        .get(&id_folder)
        .or_else(|| dirs.get(&1))
        .or_else(|| dirs.values().next())?;
    let hash = file_hash.trim();
    if !hash.is_empty() {
        let primary = dir.join(format!("{id_attach}_{hash}"));
        if primary.is_file() {
            return Some(primary);
        }
        let dat = dir.join(format!("{id_attach}_{hash}.dat"));
        if dat.is_file() {
            return Some(dat);
        }
    }

    let safe_name: String = filename
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let legacy = dir.join(format!("{id_attach}_{safe_name}"));
    if legacy.is_file() {
        return Some(legacy);
    }
    None
}

/// Resolves an SMF custom uploaded avatar (`attachment_type = 1`) on disk.
///
/// When `custom_avatar_enabled = 1`, SMF stores custom avatars inside `custom_avatar_dir`
/// directly under `filename` (e.g. `avatar_42_1700000000.png`), even when `file_hash` is set.
/// Falls back to hashed filenames inside `custom_avatar_dir` and finally to the standard
/// `attachmentUploadDir` resolver for sites that store avatars alongside attachments.
#[must_use]
pub fn resolve_custom_avatar_path(
    custom_avatar_dir: Option<&Path>,
    dirs: &BTreeMap<i32, PathBuf>,
    id_folder: i32,
    id_attach: i64,
    file_hash: &str,
    filename: &str,
) -> Option<PathBuf> {
    if let Some(dir) = custom_avatar_dir
        && dir.is_dir()
    {
        let trimmed_name = filename.trim();
        let is_single_normal_component = !trimmed_name.is_empty()
            && !trimmed_name.contains('/')
            && !trimmed_name.contains('\\')
            && !trimmed_name.contains('\0')
            && matches!(
                Path::new(trimmed_name)
                    .components()
                    .collect::<Vec<_>>()
                    .as_slice(),
                [Component::Normal(_)]
            );
        if is_single_normal_component {
            let direct = dir.join(trimmed_name);
            if direct.is_file() {
                return Some(direct);
            }
        }
        let mut custom_map = BTreeMap::new();
        custom_map.insert(1, dir.to_path_buf());
        if let Some(found) = resolve_attachment_path(&custom_map, 1, id_attach, file_hash, filename)
        {
            return Some(found);
        }
    }
    resolve_attachment_path(dirs, id_folder, id_attach, file_hash, filename)
}

/// Parses SMF IP bytes (`VARCHAR` text in SMF 2.0 or `VARBINARY(16)` in SMF 2.1).
#[must_use]
pub fn parse_smf_ip(raw: &[u8], expect_binary: bool) -> Option<IpAddr> {
    if raw.is_empty() {
        return None;
    }
    if expect_binary {
        if raw.len() == 4 {
            return Some(IpAddr::V4(Ipv4Addr::new(raw[0], raw[1], raw[2], raw[3])));
        }
        if raw.len() == 16 {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(raw);
            let v6 = Ipv6Addr::from(octets);
            if let Some(v4) = v6.to_ipv4_mapped() {
                return Some(IpAddr::V4(v4));
            }
            return Some(IpAddr::V6(v6));
        }
    }
    let as_str = std::str::from_utf8(raw).ok()?.trim();
    as_str.parse::<IpAddr>().ok()
}

/// Decomposes an inclusive IPv4 or IPv6 range `[low, high]` into minimal covering CIDR blocks.
#[must_use]
pub fn ip_range_to_cidrs(low: IpAddr, high: IpAddr) -> Vec<IpNet> {
    match (low, high) {
        (IpAddr::V4(a), IpAddr::V4(b)) => {
            let start = u32::from(a);
            let end = u32::from(b);
            if start > end {
                return Vec::new();
            }
            let mut cur = start;
            let mut out = Vec::new();
            loop {
                let mut prefix: u8 = if cur == 0 {
                    0
                } else {
                    cur.trailing_zeros() as u8
                };
                prefix = 32u8.saturating_sub(prefix);
                loop {
                    let host_bits = 32 - u32::from(prefix);
                    let block_size = if host_bits == 32 {
                        u64::from(u32::MAX) + 1
                    } else {
                        1u64 << host_bits
                    };
                    if u64::from(cur) + block_size - 1 <= u64::from(end) {
                        if let Ok(net) = Ipv4Net::new(Ipv4Addr::from(cur), prefix) {
                            out.push(IpNet::V4(net));
                        }
                        if u64::from(cur) + block_size > u64::from(end) {
                            return out;
                        }
                        cur = cur.wrapping_add(block_size as u32);
                        break;
                    }
                    prefix += 1;
                }
            }
        }
        (IpAddr::V6(a), IpAddr::V6(b)) => {
            let start = u128::from(a);
            let end = u128::from(b);
            if start > end {
                return Vec::new();
            }
            let mut cur = start;
            let mut out = Vec::new();
            loop {
                let mut tz = if cur == 0 { 128 } else { cur.trailing_zeros() };
                tz = tz.min(128);
                let mut prefix = (128 - tz) as u8;
                loop {
                    let host_bits = 128 - u32::from(prefix);
                    if host_bits == 128 {
                        if end == u128::MAX {
                            if let Ok(net) = Ipv6Net::new(Ipv6Addr::from(0u128), 0) {
                                out.push(IpNet::V6(net));
                            }
                            return out;
                        }
                        prefix += 1;
                        continue;
                    }
                    let mask = if host_bits == 0 {
                        0u128
                    } else {
                        (1u128 << host_bits) - 1
                    };
                    if cur.saturating_add(mask) <= end {
                        if let Ok(net) = Ipv6Net::new(Ipv6Addr::from(cur), prefix) {
                            out.push(IpNet::V6(net));
                        }
                        if cur.saturating_add(mask) == end {
                            return out;
                        }
                        cur = cur + mask + 1;
                        break;
                    }
                    prefix += 1;
                }
            }
        }
        _ => Vec::new(),
    }
}
