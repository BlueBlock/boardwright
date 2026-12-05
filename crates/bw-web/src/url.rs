//! Subpath URL generation, CDN origin resolution, slugification, and open-redirect checks.

use url::Url;

use crate::error::ConfigError;

/// Normalizes `site.base_path`: `""` or `"/"` becomes `""`; `"/forum/"` becomes `"/forum"`.
pub fn normalize_base_path(raw: &str) -> Result<String, ConfigError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "/" {
        return Ok(String::new());
    }
    if trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(ConfigError::Validation(format!(
            "invalid site.base_path '{raw}'"
        )));
    }
    let clean = format!("/{}", trimmed.trim_matches('/'));
    if clean == "/" {
        return Ok(String::new());
    }
    Ok(clean)
}

#[derive(Debug, Clone)]
pub struct AppUrl {
    pub base_path: String,
    pub public_url: String,
    pub public_is_https: bool,
    pub static_cdn_origin: Option<String>,
    pub media_cdn_origin: Option<String>,
}

impl AppUrl {
    pub fn from_config(
        public_url: &str,
        base_path: &str,
        static_cdn_url: &str,
        media_cdn_url: &str,
    ) -> Result<Self, ConfigError> {
        let normalized_base = normalize_base_path(base_path)?;
        let parsed_pub = Url::parse(public_url.trim()).map_err(|e| {
            ConfigError::Validation(format!("invalid site.public_url '{public_url}': {e}"))
        })?;
        let scheme = parsed_pub.scheme();
        if scheme != "http" && scheme != "https" {
            return Err(ConfigError::Validation(format!(
                "site.public_url must use http or https scheme: '{public_url}'"
            )));
        }

        let static_cdn_origin = parse_optional_origin(static_cdn_url, "storage.static_cdn_url")?;
        let media_cdn_origin = parse_optional_origin(media_cdn_url, "storage.media_cdn_url")?;

        Ok(Self {
            base_path: normalized_base,
            public_url: parsed_pub.as_str().trim_end_matches('/').to_string(),
            public_is_https: scheme == "https",
            static_cdn_origin,
            media_cdn_origin,
        })
    }

    /// Generates an application-relative path prefixed by `base_path`.
    #[must_use]
    pub fn url_for(&self, path: &str) -> String {
        let rel = if path.is_empty() || path == "/" {
            "/".to_string()
        } else if path.starts_with('/') {
            path.to_string()
        } else {
            format!("/{path}")
        };
        if self.base_path.is_empty() {
            rel
        } else if rel == "/" {
            format!("{}/", self.base_path)
        } else {
            format!("{}{}", self.base_path, rel)
        }
    }

    /// Resolves `/assets/...` paths, using `storage.static_cdn_url` origin if configured.
    #[must_use]
    pub fn asset_url(&self, rel_path: &str) -> String {
        let clean = rel_path.trim_start_matches('/');
        let app_path = self.url_for(&format!("/assets/{clean}"));
        match &self.static_cdn_origin {
            Some(origin) => format!("{origin}{app_path}"),
            None => app_path,
        }
    }

    /// Resolves `/themes/{theme_id}/{asset_path}`, using `storage.static_cdn_url` if configured.
    #[must_use]
    pub fn theme_asset_url(&self, theme_id: &str, asset_path: &str) -> String {
        let clean = asset_path.trim_start_matches('/');
        let app_path = self.url_for(&format!("/themes/{theme_id}/{clean}"));
        match &self.static_cdn_origin {
            Some(origin) => format!("{origin}{app_path}"),
            None => app_path,
        }
    }

    /// Cookie path scoped to `base_path` (`"/"` or `"/forum/"`).
    #[must_use]
    pub fn cookie_path(&self) -> String {
        if self.base_path.is_empty() {
            "/".to_string()
        } else {
            format!("{}/", self.base_path)
        }
    }

    #[must_use]
    pub fn is_https(&self) -> bool {
        self.public_is_https
    }

    /// Strict Spec #2 Section 7.4 `next` redirect check preventing open redirects & CRLF injection.
    #[must_use]
    pub fn is_safe_next_url(&self, next: &str) -> bool {
        if next.is_empty()
            || next.starts_with("//")
            || next.starts_with("/\\")
            || next.contains('\\')
            || next.contains('\r')
            || next.contains('\n')
            || next.contains('\0')
        {
            return false;
        }
        // Reject explicit schemes (http:, https:, javascript:, data:, etc.)
        if let Some(before_slash) = next.split('/').next()
            && before_slash.contains(':')
        {
            return false;
        }
        if let Some(before_query) = next.split('?').next()
            && before_query.contains(':')
        {
            return false;
        }

        if self.base_path.is_empty() {
            next.starts_with('/')
        } else {
            next == self.base_path || next.starts_with(&format!("{}/", self.base_path))
        }
    }
}

fn parse_optional_origin(raw: &str, field: &str) -> Result<Option<String>, ConfigError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let parsed = Url::parse(trimmed)
        .map_err(|e| ConfigError::Validation(format!("invalid {field} '{raw}': {e}")))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(ConfigError::Validation(format!(
            "{field} must use http or https scheme"
        )));
    }
    Ok(Some(parsed.origin().ascii_serialization()))
}

/// Generates an ASCII lowercase URL slug (max 80 chars, empty if no ASCII alphanumerics).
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

/// Parses `/topics/{id}-{slug}` or `/topics/{id}` into `(id, Option<slug>)`.
#[must_use]
pub fn parse_id_and_slug(segment: &str) -> Option<(i64, Option<&str>)> {
    if segment.is_empty() {
        return None;
    }
    match segment.split_once('-') {
        Some((id_part, slug_part)) => {
            let id = id_part.parse::<i64>().ok()?;
            let slug = if slug_part.is_empty() {
                None
            } else {
                Some(slug_part)
            };
            Some((id, slug))
        }
        None => {
            let id = segment.parse::<i64>().ok()?;
            Some((id, None))
        }
    }
}
