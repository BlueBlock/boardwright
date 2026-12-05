//! O(n) single-pass BBCode lexer with verbatim scanning for `[code]`, `[nobbc]`, and `[html]`.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    Text(String),
    OpenTag {
        name: String,
        default_attr: Option<String>,
        attrs: Vec<(String, String)>,
        raw: String,
    },
    CloseTag {
        name: String,
        raw: String,
    },
    Verbatim {
        name: String,
        default_attr: Option<String>,
        attrs: Vec<(String, String)>,
        content: String,
        closed: bool,
    },
}

pub fn tokenize(input: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut text_buf = String::new();
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'[' {
            if let Some((parsed, adv)) = try_parse_tag(&input[i..]) {
                match parsed {
                    ParsedBracket::Open {
                        name,
                        default_attr,
                        attrs,
                        raw,
                    } => {
                        if !text_buf.is_empty() {
                            tokens.push(Token::Text(std::mem::take(&mut text_buf)));
                        }
                        if is_verbatim_tag(&name) {
                            let content_start = i + adv;
                            let (content, next_pos, closed) =
                                scan_verbatim_until_close(input, content_start, &name);
                            tokens.push(Token::Verbatim {
                                name,
                                default_attr,
                                attrs,
                                content,
                                closed,
                            });
                            i = next_pos;
                            continue;
                        }
                        tokens.push(Token::OpenTag {
                            name,
                            default_attr,
                            attrs,
                            raw,
                        });
                        i += adv;
                        continue;
                    }
                    ParsedBracket::Close { name, raw } => {
                        if !text_buf.is_empty() {
                            tokens.push(Token::Text(std::mem::take(&mut text_buf)));
                        }
                        tokens.push(Token::CloseTag { name, raw });
                        i += adv;
                        continue;
                    }
                }
            }
        }

        let Some(ch) = input[i..].chars().next() else {
            break;
        };
        text_buf.push(ch);
        i += ch.len_utf8();
    }

    if !text_buf.is_empty() {
        tokens.push(Token::Text(text_buf));
    }

    tokens
}

fn is_verbatim_tag(name: &str) -> bool {
    matches!(name, "code" | "nobbc" | "html")
}

fn scan_verbatim_until_close(input: &str, start: usize, tag_name: &str) -> (String, usize, bool) {
    let bytes = input.as_bytes();
    let mut pos = start;
    while pos < bytes.len() {
        if bytes[pos] == b'['
            && pos + 1 < bytes.len()
            && bytes[pos + 1] == b'/'
            && let Some(rel_end) = input[pos..].find(']')
        {
            let inner = input[pos + 2..pos + rel_end].trim();
            if inner.eq_ignore_ascii_case(tag_name) {
                return (input[start..pos].to_string(), pos + rel_end + 1, true);
            }
        }
        let Some(ch) = input[pos..].chars().next() else {
            break;
        };
        pos += ch.len_utf8();
    }
    (input[start..].to_string(), input.len(), false)
}

enum ParsedBracket {
    Open {
        name: String,
        default_attr: Option<String>,
        attrs: Vec<(String, String)>,
        raw: String,
    },
    Close {
        name: String,
        raw: String,
    },
}

fn try_parse_tag(slice: &str) -> Option<(ParsedBracket, usize)> {
    let end = find_closing_bracket(slice)?;
    if end <= 1 || end > 2048 {
        return None;
    }
    let raw = slice[..=end].to_string();
    let inside = slice[1..end].trim();
    if inside.is_empty() {
        return None;
    }

    if let Some(rest) = inside.strip_prefix('/') {
        let name = rest.trim();
        if !is_valid_tag_name(name) {
            return None;
        }
        return Some((
            ParsedBracket::Close {
                name: name.to_ascii_lowercase(),
                raw,
            },
            end + 1,
        ));
    }

    if inside == "*" {
        return Some((
            ParsedBracket::Open {
                name: "*".to_string(),
                default_attr: None,
                attrs: Vec::new(),
                raw,
            },
            end + 1,
        ));
    }

    let (name_raw, rest) = split_tag_name(inside)?;
    if !is_valid_tag_name(name_raw) {
        return None;
    }
    let name = name_raw.to_ascii_lowercase();
    let (default_attr, attrs) = parse_tag_attributes(rest)?;
    Some((
        ParsedBracket::Open {
            name,
            default_attr,
            attrs,
            raw,
        },
        end + 1,
    ))
}

fn find_closing_bracket(slice: &str) -> Option<usize> {
    let bytes = slice.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = 1;
    while i < bytes.len() && i <= 2048 {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if b == q {
                    quote = None;
                }
            }
            None => {
                if b == b'"' || b == b'\'' {
                    quote = Some(b);
                } else if b == b'[' || b == b'\n' || b == b'\r' {
                    return None;
                } else if b == b']' {
                    return Some(i);
                }
            }
        }
        i += 1;
    }
    None
}

fn split_tag_name(inside: &str) -> Option<(&str, &str)> {
    let idx = inside
        .find(|c: char| c == '=' || c.is_ascii_whitespace())
        .unwrap_or(inside.len());
    let name = &inside[..idx];
    if name.is_empty() {
        return None;
    }
    Some((name, &inside[idx..]))
}

fn is_valid_tag_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

type ParsedAttrs = (Option<String>, Vec<(String, String)>);

fn parse_tag_attributes(rest: &str) -> Option<ParsedAttrs> {
    let trimmed = rest.trim_start();
    if trimmed.is_empty() {
        return Some((None, Vec::new()));
    }

    if let Some(after_eq) = trimmed.strip_prefix('=') {
        let val = after_eq.trim();
        let unquoted = strip_matching_quotes(val);
        return Some((Some(unquoted.to_string()), Vec::new()));
    }

    let mut attrs = Vec::new();
    let mut pos = 0;
    let bytes = trimmed.as_bytes();

    while pos < bytes.len() {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let key_start = pos;
        while pos < bytes.len() && bytes[pos] != b'=' && !bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let key = trimmed[key_start..pos].to_ascii_lowercase();
        if key.is_empty()
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return None;
        }
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() || bytes[pos] != b'=' {
            attrs.push((key, String::new()));
            continue;
        }
        pos += 1;
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() {
            attrs.push((key, String::new()));
            break;
        }
        let val = if bytes[pos] == b'"' || bytes[pos] == b'\'' {
            let q = bytes[pos];
            pos += 1;
            let v_start = pos;
            while pos < bytes.len() && bytes[pos] != q {
                pos += 1;
            }
            let v = &trimmed[v_start..pos];
            if pos < bytes.len() {
                pos += 1;
            }
            v.to_string()
        } else {
            let v_start = pos;
            while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            trimmed[v_start..pos].to_string()
        };
        attrs.push((key, val));
    }

    Some((None, attrs))
}

fn strip_matching_quotes(s: &str) -> &str {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}
