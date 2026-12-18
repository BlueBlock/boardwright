//! Multi-theme engine (`theme.toml` manifests, `extends` inheritance, MiniJinja SSR,
//! 5-level resolution precedence with `/admin/*` isolation, and sandboxed asset serving).

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use bytes::Bytes;
use include_dir::{Dir, include_dir};
use minijinja::{AutoEscape, Environment};
use serde::{Deserialize, Serialize};

use crate::error::ThemeError;
use crate::url::AppUrl;

pub static EMBEDDED_DEFAULT_THEME: Dir<'_> =
    include_dir!("$CARGO_MANIFEST_DIR/../../themes/default");

pub const ENGINE_COMPAT_V1: &str = "1";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeAssetsConfig {
    pub stylesheets: Vec<String>,
    pub scripts: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeOverridesConfig {
    pub smileys_dir: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThemeManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub extends: Option<String>,
    pub engine_compat: String,
    #[serde(default)]
    pub color_schemes: Vec<String>,
    #[serde(default)]
    pub default_color_scheme: String,
    #[serde(default)]
    pub assets: ThemeAssetsConfig,
    #[serde(default)]
    pub overrides: ThemeOverridesConfig,
}

#[derive(Debug, Clone)]
pub struct InstalledTheme {
    pub manifest: ThemeManifest,
    pub disk_dir: Option<PathBuf>,
    pub chain_ids: Vec<String>,
    pub stylesheets: Vec<String>,
    pub scripts: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DevSwitcherUser {
    pub username: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DevSwitcherMeta {
    pub current_username: String,
    pub users: Vec<DevSwitcherUser>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NavLinkVm {
    pub label: String,
    pub url: String,
    pub open_new_tab: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct LiveChromeMeta {
    pub enabled: bool,
    pub mode: String,
    pub auto_load_allowed: bool,
    pub presence_refresh: bool,
    pub popovers_enabled: bool,
    pub desktop_notifs_enabled: bool,
    pub user_desktop_notifs: bool,
    pub mod_badge_enabled: bool,
    pub mod_queue_badge: String,
    pub unread_badge: String,
    pub unread_pms_badge: String,
    pub unread_notifs_badge: String,
    pub visual_composer_enabled: bool,
    pub mentions_enabled: bool,
    pub maintenance_mode: bool,
    pub nav_header_links: Vec<NavLinkVm>,
    pub nav_footer_links: Vec<NavLinkVm>,
    pub nav_hide_recent: bool,
    pub nav_hide_search: bool,
    pub nav_hide_members: bool,
    pub nav_hide_watched: bool,
    pub sponsor_header_html: String,
    pub sponsor_footer_html: String,
    pub nav_classifieds_enabled: bool,
    pub nav_downloads_enabled: bool,
    pub nav_gallery_enabled: bool,
}

impl Default for LiveChromeMeta {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: "banner".to_string(),
            auto_load_allowed: true,
            presence_refresh: true,
            popovers_enabled: true,
            desktop_notifs_enabled: true,
            user_desktop_notifs: false,
            mod_badge_enabled: true,
            mod_queue_badge: "0".to_string(),
            unread_badge: "0".to_string(),
            unread_pms_badge: "0".to_string(),
            unread_notifs_badge: "0".to_string(),
            visual_composer_enabled: true,
            mentions_enabled: true,
            maintenance_mode: false,
            nav_header_links: Vec::new(),
            nav_footer_links: Vec::new(),
            nav_hide_recent: false,
            nav_hide_search: false,
            nav_hide_members: false,
            nav_hide_watched: false,
            sponsor_header_html: String::new(),
            sponsor_footer_html: String::new(),
            nav_classifieds_enabled: false,
            nav_downloads_enabled: false,
            nav_gallery_enabled: false,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ThemeViewMeta {
    pub id: String,
    pub name: String,
    pub color_scheme: String,
    pub stylesheets: Vec<String>,
    pub scripts: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dev_switcher: Option<DevSwitcherMeta>,
    pub live: LiveChromeMeta,
}

#[derive(Debug, Clone, Default)]
pub struct ThemeResolutionInput<'a> {
    pub is_admin_route: bool,
    pub viewer_is_admin: bool,
    pub preview_theme: Option<&'a str>,
    pub preview_scheme: Option<&'a str>,
    pub board_override_theme: Option<&'a str>,
    pub board_lock_override: bool,
    pub user_theme: Option<&'a str>,
    pub user_color_scheme: Option<&'a str>,
    pub allow_user_selection: bool,
    pub site_default_theme: &'a str,
    pub site_default_scheme: &'a str,
}

pub struct ThemeRegistry {
    urls: Arc<AppUrl>,
    manifests: HashMap<String, ThemeManifest>,
    disk_dirs: HashMap<String, PathBuf>,
    compiled: HashMap<String, (InstalledTheme, Environment<'static>)>,
}

impl std::fmt::Debug for ThemeRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThemeRegistry")
            .field("themes", &self.compiled.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl ThemeRegistry {
    /// Loads embedded `default`, optional disk overrides, all valid disk themes under
    /// `themes_dir`, validates `extends` chains (acyclic, valid parent), and compiles templates.
    pub fn load(
        themes_dir: Option<&Path>,
        urls: Arc<AppUrl>,
        plugin_templates: HashMap<String, String>,
    ) -> Result<Self, ThemeError> {
        let mut manifests: HashMap<String, ThemeManifest> = HashMap::new();
        let mut disk_dirs: HashMap<String, PathBuf> = HashMap::new();

        // 1. Always load embedded `default` manifest first.
        let embedded_toml = EMBEDDED_DEFAULT_THEME
            .get_file("theme.toml")
            .ok_or_else(|| {
                ThemeError::Validation("embedded default/theme.toml is missing".to_string())
            })?
            .contents_utf8()
            .ok_or_else(|| {
                ThemeError::Validation("embedded default/theme.toml is not UTF-8".to_string())
            })?;
        let mut default_manifest: ThemeManifest = toml::from_str(embedded_toml)?;
        validate_manifest(&default_manifest)?;
        default_manifest.extends = None;
        manifests.insert("default".to_string(), default_manifest);

        // 2. Scan disk themes_dir (optional overrides for `default` + additional themes).
        if let Some(root) = themes_dir
            && root.is_dir()
        {
            for entry in std::fs::read_dir(root)? {
                let entry = entry?;
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                let Some(dir_name) = path.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                if !is_valid_theme_id(dir_name) {
                    continue;
                }
                let manifest_path = path.join("theme.toml");
                if manifest_path.is_file() {
                    let raw = std::fs::read_to_string(&manifest_path)?;
                    let manifest: ThemeManifest = toml::from_str(&raw)?;
                    if manifest.id != dir_name {
                        return Err(ThemeError::Validation(format!(
                            "theme directory '{dir_name}' does not match manifest id '{}'",
                            manifest.id
                        )));
                    }
                    validate_manifest(&manifest)?;
                    manifests.insert(manifest.id.clone(), manifest);
                    disk_dirs.insert(dir_name.to_string(), path);
                }
            }
        }

        // 3. Validate `extends` chains and build ordered inheritance chains `[root ... leaf]`.
        let ids: Vec<String> = manifests.keys().cloned().collect();
        let mut chains: HashMap<String, Vec<String>> = HashMap::with_capacity(ids.len());
        for id in &ids {
            chains.insert(id.clone(), resolve_inheritance_chain(id, &manifests)?);
        }

        // 4. Compile MiniJinja environments per theme layering:
        //    plugin_templates -> embedded default -> each theme along chain [default .. self]
        let mut compiled = HashMap::with_capacity(ids.len());
        for id in &ids {
            let chain_ids = chains
                .get(id)
                .ok_or_else(|| ThemeError::Validation(format!("missing chain for {id}")))?
                .clone();
            let manifest = manifests
                .get(id)
                .ok_or_else(|| ThemeError::Validation(format!("missing manifest for {id}")))?
                .clone();

            let mut template_sources: HashMap<String, String> = HashMap::new();
            for (name, src) in &plugin_templates {
                template_sources.insert(name.clone(), src.clone());
            }
            collect_embedded_templates(&EMBEDDED_DEFAULT_THEME, "", &mut template_sources)?;

            for ancestor_id in &chain_ids {
                if let Some(dir) = disk_dirs.get(ancestor_id) {
                    collect_disk_templates(dir, dir, &mut template_sources)?;
                }
            }

            let mut env = Environment::new();
            env.set_formatter(|out, state, value| {
                if matches!(state.auto_escape(), AutoEscape::Html) && !value.is_safe() {
                    let s = value.to_string();
                    let mut last = 0usize;
                    for (idx, ch) in s.char_indices() {
                        let repl = match ch {
                            '&' => Some("&amp;"),
                            '<' => Some("&lt;"),
                            '>' => Some("&gt;"),
                            '"' => Some("&quot;"),
                            '\'' => Some("&#x27;"),
                            _ => None,
                        };
                        if let Some(esc) = repl {
                            if idx > last {
                                out.write_str(&s[last..idx])?;
                            }
                            out.write_str(esc)?;
                            last = idx + ch.len_utf8();
                        }
                    }
                    if last < s.len() {
                        out.write_str(&s[last..])?;
                    }
                    Ok(())
                } else {
                    minijinja::escape_formatter(out, state, value)
                }
            });
            let u_for_link = Arc::clone(&urls);
            env.add_function("url_for", move |path: String| u_for_link.url_for(&path));

            let u_for_asset = Arc::clone(&urls);
            env.add_function("asset_url", move |path: String| {
                u_for_asset.asset_url(&path)
            });

            let u_for_theme = Arc::clone(&urls);
            env.add_function("theme_asset_url", move |tid: String, path: String| {
                u_for_theme.theme_asset_url(&tid, &path)
            });

            env.add_global("app_version", env!("CARGO_PKG_VERSION"));
            env.add_global("asset_rev", embedded_asset_rev());
            env.add_function("now_utc", || {
                chrono::Utc::now().format("%Y-%m-%d %H:%M UTC").to_string()
            });
            env.add_function("now_utc_iso", || chrono::Utc::now().to_rfc3339());

            for (name, src) in template_sources {
                env.add_template_owned(name, src)?;
            }

            // Collect deduplicated stylesheets & scripts in inheritance order [ancestor -> child].
            let mut stylesheets = Vec::new();
            let mut scripts = Vec::new();
            for ancestor_id in &chain_ids {
                if let Some(m) = manifests.get(ancestor_id) {
                    for css in &m.assets.stylesheets {
                        let url = urls.theme_asset_url(ancestor_id, css);
                        if !stylesheets.contains(&url) {
                            stylesheets.push(url);
                        }
                    }
                    for js in &m.assets.scripts {
                        let url = urls.theme_asset_url(ancestor_id, js);
                        if !scripts.contains(&url) {
                            scripts.push(url);
                        }
                    }
                }
            }

            compiled.insert(
                id.clone(),
                (
                    InstalledTheme {
                        manifest,
                        disk_dir: disk_dirs.get(id).cloned(),
                        chain_ids,
                        stylesheets,
                        scripts,
                    },
                    env,
                ),
            );
        }

        Ok(Self {
            urls,
            manifests,
            disk_dirs,
            compiled,
        })
    }

    #[must_use]
    pub fn list_themes(&self) -> Vec<&InstalledTheme> {
        let mut out: Vec<&InstalledTheme> = self.compiled.values().map(|(t, _)| t).collect();
        out.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
        out
    }

    #[must_use]
    pub fn has_theme(&self, theme_id: &str) -> bool {
        self.compiled.contains_key(theme_id)
    }

    #[must_use]
    pub fn app_url(&self) -> &Arc<AppUrl> {
        &self.urls
    }

    /// Resolves `(theme_id, color_scheme)` strictly honoring Spec #1 Section 5.2 precedence
    /// and `/admin/*` isolation.
    #[must_use]
    pub fn resolve_theme(&self, input: &ThemeResolutionInput<'_>) -> ThemeViewMeta {
        // 2. `/admin/*` always isolates to built-in `default` theme.
        if input.is_admin_route {
            let scheme = pick_valid_scheme(
                self.compiled.get("default").map(|(t, _)| t),
                input.user_color_scheme.or(Some(input.site_default_scheme)),
            );
            return self.to_view_meta("default", &scheme);
        }

        // 1. Admin live preview (`?preview_theme=...`, admins only).
        if input.viewer_is_admin
            && let Some(preview_tid) = input.preview_theme
            && let Some((theme, _)) = self.compiled.get(preview_tid)
        {
            let scheme = pick_valid_scheme(Some(theme), input.preview_scheme);
            return self.to_view_meta(&theme.manifest.id, &scheme);
        }

        // 3a. Locked board-level override.
        let chosen_id = if input.board_lock_override
            && let Some(board_tid) = input.board_override_theme
            && self.compiled.contains_key(board_tid)
        {
            board_tid
        } else if input.allow_user_selection
            && let Some(user_tid) = input.user_theme
            && self.compiled.contains_key(user_tid)
        {
            // 4. Explicit user theme preference.
            user_tid
        } else if let Some(board_tid) = input.board_override_theme
            && self.compiled.contains_key(board_tid)
        {
            // 3b. Unlocked board-level default.
            board_tid
        } else if self.compiled.contains_key(input.site_default_theme) {
            // 5. Site default.
            input.site_default_theme
        } else {
            "default"
        };

        let installed = self.compiled.get(chosen_id).map(|(t, _)| t);
        let requested_scheme = if input.allow_user_selection && !input.board_lock_override {
            input.user_color_scheme.or(Some(input.site_default_scheme))
        } else {
            Some(input.site_default_scheme)
        };
        let scheme = pick_valid_scheme(installed, requested_scheme);
        self.to_view_meta(chosen_id, &scheme)
    }

    pub fn render<S: Serialize>(
        &self,
        theme_id: &str,
        template_name: &str,
        ctx: S,
    ) -> Result<String, ThemeError> {
        let (_, env) = self
            .compiled
            .get(theme_id)
            .or_else(|| self.compiled.get("default"))
            .ok_or_else(|| ThemeError::Validation("default theme not loaded".to_string()))?;
        let tmpl = env.get_template(template_name)?;
        Ok(tmpl.render(ctx)?)
    }

    /// Reads an asset strictly sandboxed inside `assets/` for `theme_id` (checking disk, then
    /// embedded `default` when `theme_id == "default"`). Rejects `theme.toml`, `.html` templates,
    /// and any traversal segment.
    pub fn read_asset(
        &self,
        theme_id: &str,
        rel_path: &str,
    ) -> Result<Option<(Bytes, &'static str)>, ThemeError> {
        if !is_valid_theme_id(theme_id) || !self.manifests.contains_key(theme_id) {
            return Ok(None);
        }
        let clean = sanitize_asset_rel_path(rel_path)?;

        if let Some(dir) = self.disk_dirs.get(theme_id) {
            let full = dir.join(&clean);
            if full.is_file() {
                let data = std::fs::read(&full)?;
                return Ok(Some((Bytes::from(data), mime_for_path(&clean))));
            }
        }

        if theme_id == "default"
            && let Some(file) = EMBEDDED_DEFAULT_THEME.get_file(&clean)
        {
            return Ok(Some((
                Bytes::copy_from_slice(file.contents()),
                mime_for_path(&clean),
            )));
        }

        Ok(None)
    }

    fn to_view_meta(&self, theme_id: &str, color_scheme: &str) -> ThemeViewMeta {
        match self.compiled.get(theme_id) {
            Some((t, _)) => ThemeViewMeta {
                id: t.manifest.id.clone(),
                name: t.manifest.name.clone(),
                color_scheme: color_scheme.to_string(),
                stylesheets: t.stylesheets.clone(),
                scripts: t.scripts.clone(),
                dev_switcher: None,
                live: LiveChromeMeta::default(),
            },
            None => ThemeViewMeta {
                id: "default".to_string(),
                name: "Default".to_string(),
                color_scheme: color_scheme.to_string(),
                stylesheets: Vec::new(),
                scripts: Vec::new(),
                dev_switcher: None,
                live: LiveChromeMeta::default(),
            },
        }
    }
}

fn embedded_asset_rev() -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for path in ["assets/app.js", "assets/theme.css"] {
        if let Some(file) = EMBEDDED_DEFAULT_THEME.get_file(path) {
            for &b in file.contents() {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
        }
    }
    format!("{h:016x}")
}

fn validate_manifest(m: &ThemeManifest) -> Result<(), ThemeError> {
    if !is_valid_theme_id(&m.id) {
        return Err(ThemeError::Validation(format!(
            "invalid theme id '{}'",
            m.id
        )));
    }
    if m.engine_compat.trim() != ENGINE_COMPAT_V1 {
        return Err(ThemeError::Validation(format!(
            "theme '{}' engine_compat '{}' != '{}'",
            m.id, m.engine_compat, ENGINE_COMPAT_V1
        )));
    }
    Ok(())
}

fn is_valid_theme_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn resolve_inheritance_chain(
    start_id: &str,
    manifests: &HashMap<String, ThemeManifest>,
) -> Result<Vec<String>, ThemeError> {
    let mut visited = HashSet::new();
    let mut reverse_chain = Vec::new();
    let mut cur: Option<String> = Some(start_id.to_string());

    while let Some(id) = cur {
        if !visited.insert(id.clone()) {
            return Err(ThemeError::Validation(format!(
                "circular theme inheritance detected involving '{id}'"
            )));
        }
        let manifest = manifests.get(&id).ok_or_else(|| {
            ThemeError::Validation(format!(
                "theme '{start_id}' extends missing parent theme '{id}'"
            ))
        })?;
        reverse_chain.push(id.clone());
        cur = if id == "default" {
            None
        } else {
            Some(
                manifest
                    .extends
                    .clone()
                    .unwrap_or_else(|| "default".to_string()),
            )
        };
    }

    reverse_chain.reverse();
    Ok(reverse_chain)
}

fn collect_embedded_templates(
    dir: &Dir<'_>,
    prefix: &str,
    out: &mut HashMap<String, String>,
) -> Result<(), ThemeError> {
    for file in dir.files() {
        let path_str = file.path().to_string_lossy().replace('\\', "/");
        if path_str.ends_with(".html") {
            let name = if prefix.is_empty() {
                path_str
            } else {
                format!("{prefix}/{path_str}")
            };
            let content = file.contents_utf8().ok_or_else(|| {
                ThemeError::Validation(format!("embedded template '{name}' is not UTF-8"))
            })?;
            out.insert(name, content.to_string());
        }
    }
    for sub in dir.dirs() {
        collect_embedded_templates(sub, prefix, out)?;
    }
    Ok(())
}

fn collect_disk_templates(
    root: &Path,
    dir: &Path,
    out: &mut HashMap<String, String>,
) -> Result<(), ThemeError> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            // Do not ingest static assets as templates.
            if path.file_name().and_then(|s| s.to_str()) == Some("assets") {
                continue;
            }
            collect_disk_templates(root, &path, out)?;
        } else if path.extension().and_then(|s| s.to_str()) == Some("html")
            && let Ok(rel) = path.strip_prefix(root)
        {
            let name = rel.to_string_lossy().replace('\\', "/");
            let content = std::fs::read_to_string(&path)?;
            out.insert(name, content);
        }
    }
    Ok(())
}

fn pick_valid_scheme(theme: Option<&InstalledTheme>, requested: Option<&str>) -> String {
    let Some(t) = theme else {
        return "auto".to_string();
    };
    if let Some(req) = requested
        && t.manifest.color_schemes.iter().any(|s| s == req)
    {
        return req.to_string();
    }
    if !t.manifest.default_color_scheme.is_empty() {
        return t.manifest.default_color_scheme.clone();
    }
    t.manifest
        .color_schemes
        .first()
        .cloned()
        .unwrap_or_else(|| "auto".to_string())
}

fn sanitize_asset_rel_path(rel_path: &str) -> Result<PathBuf, ThemeError> {
    if rel_path.is_empty()
        || rel_path.starts_with('/')
        || rel_path.contains('\\')
        || rel_path.contains("..")
        || rel_path.contains('\0')
    {
        return Err(ThemeError::Validation(format!(
            "invalid theme asset path '{rel_path}'"
        )));
    }
    let rel = rel_path.trim_start_matches('/');
    let mut clean = PathBuf::from("assets");
    let mut has_segment = false;
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(seg) => {
                if seg.is_empty() {
                    return Err(ThemeError::Validation("empty asset segment".to_string()));
                }
                clean.push(seg);
                has_segment = true;
            }
            _ => {
                return Err(ThemeError::Validation(format!(
                    "disallowed path component in asset '{rel_path}'"
                )));
            }
        }
    }
    if !has_segment {
        return Err(ThemeError::Validation("empty asset path".to_string()));
    }
    Ok(clean)
}

fn mime_for_path(path: &Path) -> &'static str {
    match path.extension().and_then(|s| s.to_str()) {
        Some("css") => "text/css; charset=utf-8",
        Some("js") => "application/javascript; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        _ => "application/octet-stream",
    }
}
