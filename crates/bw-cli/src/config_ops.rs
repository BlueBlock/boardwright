//! Configuration validation and declarative forum export/apply (`BP-041` / `BP-043`):
//! - `boardwright config validate <boardwright.toml> [--require-secrets]`
//! - `boardwright config export --database-url <URL> [--out <file.toml>]`
//! - `boardwright config apply <file.toml> --database-url <URL> [--dry-run]`

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use bw_db::pool::{connect_pool, run_migrations};
use bw_web::config::AppConfig;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use sqlx::{FromRow, PgPool};

/// Validates a `boardwright.toml` file (plus `BW__*` environment overrides) without starting the server.
pub fn cmd_config_validate(config_path: &Path, require_secrets: bool) -> Result<()> {
    if !config_path.is_file() {
        bail!("config file not found: '{}'", config_path.display());
    }
    let cfg = AppConfig::load(Some(config_path))
        .map_err(|e| anyhow::anyhow!("config load failed: {e}"))?;
    let urls = cfg
        .validate(require_secrets)
        .map_err(|e| anyhow::anyhow!("config validation failed: {e}"))?;

    println!("Configuration valid: {}", config_path.display());
    println!("  server.bind:              {}", cfg.server.bind);
    println!("  site.public_url:          {}", urls.public_url);
    println!("  site.base_path:           {}", urls.base_path);
    println!(
        "  network.client_ip_header: {}",
        cfg.network.client_ip_header
    );
    println!(
        "  network.trusted_proxies:  {} CIDR(s)",
        cfg.network.trusted_proxies.len()
    );
    println!("  search.backend:           {}", cfg.search.backend);
    println!("  security.secret_cipher:   {}", cfg.security.secret_cipher);
    println!(
        "  secrets checked:          {}",
        if require_secrets {
            "yes"
        } else {
            "no (pass --require-secrets to verify keys/DB URL)"
        }
    );
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeclarativeForumConfig {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub settings: BTreeMap<String, toml::Value>,
    #[serde(default)]
    pub permission_profiles: Vec<DeclarativePermissionProfile>,
    #[serde(default)]
    pub global_permissions: Vec<DeclarativePermRule>,
    #[serde(default)]
    pub categories: Vec<DeclarativeCategory>,
    #[serde(default)]
    pub topic_prefixes: Vec<DeclarativeTopicPrefix>,
    #[serde(default)]
    pub boards: Vec<DeclarativeBoard>,
}

fn default_schema_version() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeclarativePermissionProfile {
    pub name: String,
    #[serde(default)]
    pub board_permissions: Vec<DeclarativePermRule>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeclarativePermRule {
    pub group: String,
    pub permission: String,
    pub effect: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeclarativeCategory {
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub sort_order: i32,
    #[serde(default)]
    pub is_collapsed_default: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeclarativeTopicPrefix {
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub css_class: String,
    #[serde(default)]
    pub badge_color: Option<String>,
    #[serde(default)]
    pub sort_order: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeclarativeBoard {
    pub slug: String,
    pub name: String,
    pub category_slug: String,
    #[serde(default)]
    pub parent_board_slug: Option<String>,
    #[serde(default = "default_profile_name")]
    pub permission_profile: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub sort_order: i32,
    #[serde(default = "default_true")]
    pub count_posts: bool,
    #[serde(default)]
    pub require_prefix: bool,
    #[serde(default)]
    pub enable_solutions: bool,
    #[serde(default)]
    pub enable_topic_ratings: bool,
    #[serde(default)]
    pub topic_template: String,
    #[serde(default)]
    pub prefixes: Vec<String>,
}

fn default_profile_name() -> String {
    "Standard".to_string()
}

fn default_true() -> bool {
    true
}

fn is_sensitive_setting_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower.contains("secret")
        || lower.contains("password")
        || lower.contains("token")
        || lower.contains("api_key")
        || lower.contains("private_key")
}

fn json_to_toml(v: &JsonValue) -> Option<toml::Value> {
    match v {
        JsonValue::Null => None,
        JsonValue::Bool(b) => Some(toml::Value::Boolean(*b)),
        JsonValue::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(toml::Value::Integer(i))
            } else {
                n.as_f64().map(toml::Value::Float)
            }
        }
        JsonValue::String(s) => Some(toml::Value::String(s.clone())),
        JsonValue::Array(arr) => {
            let items: Option<Vec<toml::Value>> = arr.iter().map(json_to_toml).collect();
            items.map(toml::Value::Array)
        }
        JsonValue::Object(map) => {
            let mut tbl = toml::map::Map::new();
            for (k, val) in map {
                if let Some(tv) = json_to_toml(val) {
                    tbl.insert(k.clone(), tv);
                }
            }
            Some(toml::Value::Table(tbl))
        }
    }
}

fn toml_to_json(v: &toml::Value) -> JsonValue {
    match v {
        toml::Value::String(s) => JsonValue::String(s.clone()),
        toml::Value::Integer(i) => JsonValue::Number((*i).into()),
        toml::Value::Float(f) => {
            serde_json::Number::from_f64(*f).map_or(JsonValue::Null, JsonValue::Number)
        }
        toml::Value::Boolean(b) => JsonValue::Bool(*b),
        toml::Value::Datetime(d) => JsonValue::String(d.to_string()),
        toml::Value::Array(arr) => JsonValue::Array(arr.iter().map(toml_to_json).collect()),
        toml::Value::Table(tbl) => {
            let mut map = serde_json::Map::new();
            for (k, val) in tbl {
                map.insert(k.clone(), toml_to_json(val));
            }
            JsonValue::Object(map)
        }
    }
}

#[derive(FromRow)]
struct CatRow {
    id: i64,
    slug: String,
    name: String,
    sort_order: i32,
    is_collapsed_default: bool,
}

#[derive(FromRow)]
struct PrefixRow {
    id: i64,
    slug: String,
    name: String,
    css_class: String,
    badge_color: Option<String>,
    sort_order: i32,
}

#[derive(FromRow)]
struct BoardRow {
    id: i64,
    category_id: i64,
    parent_board_id: Option<i64>,
    permission_profile_id: i64,
    slug: String,
    name: String,
    description: String,
    sort_order: i32,
    count_posts: bool,
    require_prefix: bool,
    enable_solutions: bool,
    enable_topic_ratings: bool,
    topic_template: String,
}

#[derive(FromRow)]
struct ProfileRow {
    id: i64,
    name: String,
}

#[derive(FromRow)]
struct PermRow {
    group_name: String,
    permission_key: String,
    effect: String,
}

/// Exports non-secret forum structure and settings to declarative TOML.
pub async fn cmd_config_export(database_url: &str, out: Option<&Path>) -> Result<()> {
    let pool = connect_pool(database_url, 5).await?;
    run_migrations(&pool).await?;

    let doc = export_forum_config(&pool).await?;
    let rendered = toml::to_string_pretty(&doc).context("serialize declarative config TOML")?;

    if let Some(path) = out {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, &rendered).with_context(|| format!("write '{}'", path.display()))?;
        println!("Exported declarative forum config to {}", path.display());
    } else {
        print!("{rendered}");
    }
    Ok(())
}

pub async fn export_forum_config(pool: &PgPool) -> Result<DeclarativeForumConfig> {
    let setting_rows: Vec<(String, JsonValue)> =
        sqlx::query_as("SELECT key, value FROM settings ORDER BY key ASC")
            .fetch_all(pool)
            .await?;
    let mut settings = BTreeMap::new();
    for (k, v) in setting_rows {
        if is_sensitive_setting_key(&k) {
            continue;
        }
        if let Some(tv) = json_to_toml(&v) {
            settings.insert(k, tv);
        }
    }

    let profile_rows: Vec<ProfileRow> =
        sqlx::query_as("SELECT id, name FROM permission_profiles ORDER BY id ASC")
            .fetch_all(pool)
            .await?;
    let mut profile_id_to_name = HashMap::new();
    let mut permission_profiles = Vec::new();
    for p in profile_rows {
        profile_id_to_name.insert(p.id, p.name.clone());
        let perms: Vec<PermRow> = sqlx::query_as(
            "SELECT g.name AS group_name, bp.permission_key, bp.effect
             FROM board_permissions bp
             JOIN groups g ON g.id = bp.group_id
             WHERE bp.profile_id = $1
             ORDER BY g.name ASC, bp.permission_key ASC",
        )
        .bind(p.id)
        .fetch_all(pool)
        .await?;
        permission_profiles.push(DeclarativePermissionProfile {
            name: p.name,
            board_permissions: perms
                .into_iter()
                .map(|r| DeclarativePermRule {
                    group: r.group_name,
                    permission: r.permission_key,
                    effect: r.effect,
                })
                .collect(),
        });
    }

    let global_rows: Vec<PermRow> = sqlx::query_as(
        "SELECT g.name AS group_name, gp.permission_key, gp.effect
         FROM global_permissions gp
         JOIN groups g ON g.id = gp.group_id
         ORDER BY g.name ASC, gp.permission_key ASC",
    )
    .fetch_all(pool)
    .await?;
    let global_permissions = global_rows
        .into_iter()
        .map(|r| DeclarativePermRule {
            group: r.group_name,
            permission: r.permission_key,
            effect: r.effect,
        })
        .collect();

    let cat_rows: Vec<CatRow> = sqlx::query_as(
        "SELECT id, slug, name, sort_order, is_collapsed_default
         FROM categories ORDER BY sort_order ASC, id ASC",
    )
    .fetch_all(pool)
    .await?;
    let mut cat_id_to_slug = HashMap::new();
    let mut categories = Vec::new();
    for c in cat_rows {
        let slug = if c.slug.is_empty() {
            format!("category-{}", c.id)
        } else {
            c.slug
        };
        cat_id_to_slug.insert(c.id, slug.clone());
        categories.push(DeclarativeCategory {
            slug,
            name: c.name,
            sort_order: c.sort_order,
            is_collapsed_default: c.is_collapsed_default,
        });
    }

    let prefix_rows: Vec<PrefixRow> = sqlx::query_as(
        "SELECT id, slug, name, css_class, badge_color, sort_order
         FROM topic_prefixes ORDER BY sort_order ASC, id ASC",
    )
    .fetch_all(pool)
    .await?;
    let mut prefix_id_to_slug = HashMap::new();
    let mut topic_prefixes = Vec::new();
    for p in prefix_rows {
        prefix_id_to_slug.insert(p.id, p.slug.clone());
        topic_prefixes.push(DeclarativeTopicPrefix {
            slug: p.slug,
            name: p.name,
            css_class: p.css_class,
            badge_color: p.badge_color,
            sort_order: p.sort_order,
        });
    }

    let board_rows: Vec<BoardRow> = sqlx::query_as(
        "SELECT id, category_id, parent_board_id, permission_profile_id, slug, name, description,
                sort_order, count_posts, require_prefix, enable_solutions, enable_topic_ratings,
                topic_template
         FROM boards ORDER BY sort_order ASC, id ASC",
    )
    .fetch_all(pool)
    .await?;
    let mut board_id_to_slug = HashMap::new();
    for b in &board_rows {
        let s = if b.slug.is_empty() {
            format!("board-{}", b.id)
        } else {
            b.slug.clone()
        };
        board_id_to_slug.insert(b.id, s);
    }

    let bp_links: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT board_id, prefix_id FROM board_topic_prefixes ORDER BY board_id, prefix_id",
    )
    .fetch_all(pool)
    .await?;
    let mut board_prefixes: HashMap<i64, Vec<String>> = HashMap::new();
    for (bid, pid) in bp_links {
        if let Some(pslug) = prefix_id_to_slug.get(&pid) {
            board_prefixes.entry(bid).or_default().push(pslug.clone());
        }
    }

    let mut boards = Vec::new();
    for b in board_rows {
        let slug = board_id_to_slug
            .get(&b.id)
            .cloned()
            .unwrap_or_else(|| format!("board-{}", b.id));
        let category_slug = cat_id_to_slug
            .get(&b.category_id)
            .cloned()
            .unwrap_or_default();
        let parent_board_slug = b
            .parent_board_id
            .and_then(|pid| board_id_to_slug.get(&pid).cloned());
        let permission_profile = profile_id_to_name
            .get(&b.permission_profile_id)
            .cloned()
            .unwrap_or_else(default_profile_name);
        let mut prefixes = board_prefixes.remove(&b.id).unwrap_or_default();
        prefixes.sort();
        boards.push(DeclarativeBoard {
            slug,
            name: b.name,
            category_slug,
            parent_board_slug,
            permission_profile,
            description: b.description,
            sort_order: b.sort_order,
            count_posts: b.count_posts,
            require_prefix: b.require_prefix,
            enable_solutions: b.enable_solutions,
            enable_topic_ratings: b.enable_topic_ratings,
            topic_template: b.topic_template,
            prefixes,
        });
    }

    Ok(DeclarativeForumConfig {
        schema_version: 1,
        settings,
        permission_profiles,
        global_permissions,
        categories,
        topic_prefixes,
        boards,
    })
}

/// Applies a declarative forum TOML configuration idempotently inside a transaction (or previews diff with `--dry-run`).
pub async fn cmd_config_apply(file: &Path, database_url: &str, dry_run: bool) -> Result<()> {
    let raw =
        std::fs::read_to_string(file).with_context(|| format!("read '{}'", file.display()))?;
    let desired: DeclarativeForumConfig =
        toml::from_str(&raw).with_context(|| format!("parse '{}'", file.display()))?;
    if desired.schema_version != 1 {
        bail!(
            "unsupported declarative config schema_version {} (expected 1)",
            desired.schema_version
        );
    }

    let pool = connect_pool(database_url, 5).await?;
    run_migrations(&pool).await?;

    let mut tx = pool.begin().await?;
    let mut changes: Vec<String> = Vec::new();

    // 1. Settings
    let existing_settings: HashMap<String, JsonValue> =
        sqlx::query_as::<_, (String, JsonValue)>("SELECT key, value FROM settings")
            .fetch_all(&mut *tx)
            .await?
            .into_iter()
            .collect();
    for (k, tv) in &desired.settings {
        if is_sensitive_setting_key(k) {
            bail!("refusing to apply sensitive setting key '{k}' via declarative config");
        }
        let jv = toml_to_json(tv);
        match existing_settings.get(k) {
            Some(cur) if cur == &jv => {}
            Some(_) => {
                changes.push(format!("~ setting {k} = {jv}"));
                sqlx::query("UPDATE settings SET value = $2, updated_at = NOW() WHERE key = $1")
                    .bind(k)
                    .bind(&jv)
                    .execute(&mut *tx)
                    .await?;
            }
            None => {
                changes.push(format!("+ setting {k} = {jv}"));
                sqlx::query("INSERT INTO settings (key, value, updated_at) VALUES ($1, $2, NOW())")
                    .bind(k)
                    .bind(&jv)
                    .execute(&mut *tx)
                    .await?;
            }
        }
    }

    // Load group name -> id map
    let groups: HashMap<String, i64> =
        sqlx::query_as::<_, (String, i64)>("SELECT LOWER(name), id FROM groups")
            .fetch_all(&mut *tx)
            .await?
            .into_iter()
            .collect();

    // 2. Permission profiles & board permissions
    let mut profiles: HashMap<String, i64> =
        sqlx::query_as::<_, (String, i64)>("SELECT LOWER(name), id FROM permission_profiles")
            .fetch_all(&mut *tx)
            .await?
            .into_iter()
            .collect();
    for prof in &desired.permission_profiles {
        let key = prof.name.trim().to_ascii_lowercase();
        let pid = if let Some(&id) = profiles.get(&key) {
            id
        } else {
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO permission_profiles (name, is_system) VALUES ($1, FALSE) RETURNING id",
            )
            .bind(prof.name.trim())
            .fetch_one(&mut *tx)
            .await?;
            profiles.insert(key, id);
            changes.push(format!("+ permission_profile '{}'", prof.name.trim()));
            id
        };

        for rule in &prof.board_permissions {
            let eff = rule.effect.trim().to_ascii_lowercase();
            if eff != "allow" && eff != "deny" {
                bail!(
                    "invalid board permission effect '{}' for profile '{}'",
                    rule.effect,
                    prof.name
                );
            }
            let Some(&gid) = groups.get(&rule.group.trim().to_ascii_lowercase()) else {
                bail!(
                    "unknown group '{}' in permission profile '{}'",
                    rule.group,
                    prof.name
                );
            };
            let existing: Option<String> = sqlx::query_scalar(
                "SELECT effect FROM board_permissions WHERE profile_id = $1 AND group_id = $2 AND permission_key = $3",
            )
            .bind(pid)
            .bind(gid)
            .bind(rule.permission.trim())
            .fetch_optional(&mut *tx)
            .await?;
            if existing.as_deref() != Some(eff.as_str()) {
                changes.push(format!(
                    "{} board_permission [{}:{} {} = {}]",
                    if existing.is_some() { "~" } else { "+" },
                    prof.name,
                    rule.group,
                    rule.permission,
                    eff
                ));
                sqlx::query(
                    "INSERT INTO board_permissions (profile_id, group_id, permission_key, effect)
                     VALUES ($1, $2, $3, $4)
                     ON CONFLICT (profile_id, group_id, permission_key) DO UPDATE SET effect = EXCLUDED.effect",
                )
                .bind(pid)
                .bind(gid)
                .bind(rule.permission.trim())
                .bind(&eff)
                .execute(&mut *tx)
                .await?;
            }
        }
    }

    // 3. Global permissions
    for rule in &desired.global_permissions {
        let eff = rule.effect.trim().to_ascii_lowercase();
        if eff != "allow" && eff != "deny" {
            bail!("invalid global permission effect '{}'", rule.effect);
        }
        let Some(&gid) = groups.get(&rule.group.trim().to_ascii_lowercase()) else {
            bail!("unknown group '{}' in global_permissions", rule.group);
        };
        let existing: Option<String> = sqlx::query_scalar(
            "SELECT effect FROM global_permissions WHERE group_id = $1 AND permission_key = $2",
        )
        .bind(gid)
        .bind(rule.permission.trim())
        .fetch_optional(&mut *tx)
        .await?;
        if existing.as_deref() != Some(eff.as_str()) {
            changes.push(format!(
                "{} global_permission [{} {} = {}]",
                if existing.is_some() { "~" } else { "+" },
                rule.group,
                rule.permission,
                eff
            ));
            sqlx::query(
                "INSERT INTO global_permissions (group_id, permission_key, effect)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (group_id, permission_key) DO UPDATE SET effect = EXCLUDED.effect",
            )
            .bind(gid)
            .bind(rule.permission.trim())
            .bind(&eff)
            .execute(&mut *tx)
            .await?;
        }
    }

    // 4. Categories
    let mut cat_slug_to_id: HashMap<String, i64> = HashMap::new();
    let existing_cats: Vec<CatRow> =
        sqlx::query_as("SELECT id, slug, name, sort_order, is_collapsed_default FROM categories")
            .fetch_all(&mut *tx)
            .await?;
    let mut cat_by_slug: HashMap<String, CatRow> = HashMap::new();
    for c in existing_cats {
        let s = if c.slug.is_empty() {
            format!("category-{}", c.id)
        } else {
            c.slug.clone()
        };
        cat_slug_to_id.insert(s.clone(), c.id);
        cat_by_slug.insert(s, c);
    }

    for c in &desired.categories {
        if let Some(cur) = cat_by_slug.get(&c.slug) {
            if cur.name != c.name
                || cur.sort_order != c.sort_order
                || cur.is_collapsed_default != c.is_collapsed_default
            {
                changes.push(format!("~ category '{}' ({})", c.slug, c.name));
                sqlx::query(
                    "UPDATE categories SET name = $2, sort_order = $3, is_collapsed_default = $4 WHERE id = $1",
                )
                .bind(cur.id)
                .bind(&c.name)
                .bind(c.sort_order)
                .bind(c.is_collapsed_default)
                .execute(&mut *tx)
                .await?;
            }
        } else {
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO categories (name, slug, sort_order, is_collapsed_default)
                 VALUES ($1, $2, $3, $4) RETURNING id",
            )
            .bind(&c.name)
            .bind(&c.slug)
            .bind(c.sort_order)
            .bind(c.is_collapsed_default)
            .fetch_one(&mut *tx)
            .await?;
            cat_slug_to_id.insert(c.slug.clone(), id);
            changes.push(format!("+ category '{}' ({})", c.slug, c.name));
        }
    }

    // 5. Topic prefixes
    let mut prefix_slug_to_id: HashMap<String, i64> = HashMap::new();
    let existing_prefixes: Vec<PrefixRow> = sqlx::query_as(
        "SELECT id, slug, name, css_class, badge_color, sort_order FROM topic_prefixes",
    )
    .fetch_all(&mut *tx)
    .await?;
    let mut prefix_by_slug: HashMap<String, PrefixRow> = HashMap::new();
    for p in existing_prefixes {
        prefix_slug_to_id.insert(p.slug.clone(), p.id);
        prefix_by_slug.insert(p.slug.clone(), p);
    }

    for p in &desired.topic_prefixes {
        if let Some(cur) = prefix_by_slug.get(&p.slug) {
            if cur.name != p.name
                || cur.css_class != p.css_class
                || cur.badge_color != p.badge_color
                || cur.sort_order != p.sort_order
            {
                changes.push(format!("~ topic_prefix '{}' ({})", p.slug, p.name));
                sqlx::query(
                    "UPDATE topic_prefixes SET name = $2, css_class = $3, badge_color = $4, sort_order = $5 WHERE id = $1",
                )
                .bind(cur.id)
                .bind(&p.name)
                .bind(&p.css_class)
                .bind(&p.badge_color)
                .bind(p.sort_order)
                .execute(&mut *tx)
                .await?;
            }
        } else {
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO topic_prefixes (name, slug, css_class, badge_color, sort_order)
                 VALUES ($1, $2, $3, $4, $5) RETURNING id",
            )
            .bind(&p.name)
            .bind(&p.slug)
            .bind(&p.css_class)
            .bind(&p.badge_color)
            .bind(p.sort_order)
            .fetch_one(&mut *tx)
            .await?;
            prefix_slug_to_id.insert(p.slug.clone(), id);
            changes.push(format!("+ topic_prefix '{}' ({})", p.slug, p.name));
        }
    }

    // 6. Boards (top-level first, then sub-boards)
    let existing_boards: Vec<BoardRow> = sqlx::query_as(
        "SELECT id, category_id, parent_board_id, permission_profile_id, slug, name, description,
                sort_order, count_posts, require_prefix, enable_solutions, enable_topic_ratings,
                topic_template
         FROM boards",
    )
    .fetch_all(&mut *tx)
    .await?;
    let mut board_slug_to_id: HashMap<String, i64> = HashMap::new();
    let mut board_by_slug: HashMap<String, BoardRow> = HashMap::new();
    for b in existing_boards {
        let s = if b.slug.is_empty() {
            format!("board-{}", b.id)
        } else {
            b.slug.clone()
        };
        board_slug_to_id.insert(s.clone(), b.id);
        board_by_slug.insert(s, b);
    }

    let mut ordered_boards: Vec<&DeclarativeBoard> = desired.boards.iter().collect();
    ordered_boards.sort_by_key(|b| i32::from(b.parent_board_slug.is_some()));

    for b in ordered_boards {
        let Some(&cat_id) = cat_slug_to_id.get(&b.category_slug) else {
            bail!(
                "board '{}' references unknown category_slug '{}'",
                b.slug,
                b.category_slug
            );
        };
        let parent_id = match &b.parent_board_slug {
            Some(ps) => Some(*board_slug_to_id.get(ps).ok_or_else(|| {
                anyhow::anyhow!(
                    "board '{}' references unknown parent_board_slug '{ps}'",
                    b.slug
                )
            })?),
            None => None,
        };
        let prof_id = *profiles
            .get(&b.permission_profile.trim().to_ascii_lowercase())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "board '{}' references unknown permission_profile '{}'",
                    b.slug,
                    b.permission_profile
                )
            })?;

        let board_id = if let Some(cur) = board_by_slug.get(&b.slug) {
            if cur.name != b.name
                || cur.category_id != cat_id
                || cur.parent_board_id != parent_id
                || cur.permission_profile_id != prof_id
                || cur.description != b.description
                || cur.sort_order != b.sort_order
                || cur.count_posts != b.count_posts
                || cur.require_prefix != b.require_prefix
                || cur.enable_solutions != b.enable_solutions
                || cur.enable_topic_ratings != b.enable_topic_ratings
                || cur.topic_template != b.topic_template
            {
                changes.push(format!("~ board '{}' ({})", b.slug, b.name));
                sqlx::query(
                    "UPDATE boards
                     SET category_id = $2, parent_board_id = $3, permission_profile_id = $4,
                         name = $5, description = $6, sort_order = $7, count_posts = $8,
                         require_prefix = $9, enable_solutions = $10, enable_topic_ratings = $11,
                         topic_template = $12
                     WHERE id = $1",
                )
                .bind(cur.id)
                .bind(cat_id)
                .bind(parent_id)
                .bind(prof_id)
                .bind(&b.name)
                .bind(&b.description)
                .bind(b.sort_order)
                .bind(b.count_posts)
                .bind(b.require_prefix)
                .bind(b.enable_solutions)
                .bind(b.enable_topic_ratings)
                .bind(&b.topic_template)
                .execute(&mut *tx)
                .await?;
            }
            cur.id
        } else {
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO boards (
                    category_id, parent_board_id, permission_profile_id, name, slug, description,
                    sort_order, count_posts, require_prefix, enable_solutions, enable_topic_ratings,
                    topic_template
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
                 RETURNING id",
            )
            .bind(cat_id)
            .bind(parent_id)
            .bind(prof_id)
            .bind(&b.name)
            .bind(&b.slug)
            .bind(&b.description)
            .bind(b.sort_order)
            .bind(b.count_posts)
            .bind(b.require_prefix)
            .bind(b.enable_solutions)
            .bind(b.enable_topic_ratings)
            .bind(&b.topic_template)
            .fetch_one(&mut *tx)
            .await?;
            board_slug_to_id.insert(b.slug.clone(), id);
            changes.push(format!("+ board '{}' ({})", b.slug, b.name));
            id
        };

        for pslug in &b.prefixes {
            let Some(&pid) = prefix_slug_to_id.get(pslug) else {
                bail!(
                    "board '{}' references unknown topic prefix '{pslug}'",
                    b.slug
                );
            };
            let inserted: Option<i64> = sqlx::query_scalar(
                "INSERT INTO board_topic_prefixes (board_id, prefix_id)
                 VALUES ($1, $2) ON CONFLICT DO NOTHING RETURNING board_id",
            )
            .bind(board_id)
            .bind(pid)
            .fetch_optional(&mut *tx)
            .await?;
            if inserted.is_some() {
                changes.push(format!("+ board_prefix '{}' -> '{}'", b.slug, pslug));
            }
        }
    }

    if changes.is_empty() {
        tx.rollback().await?;
        println!(
            "No changes needed (database already matches {}).",
            file.display()
        );
        return Ok(());
    }

    for line in &changes {
        println!("  {line}");
    }

    if dry_run {
        tx.rollback().await?;
        println!(
            "Dry run complete: {} planned change(s), 0 committed.",
            changes.len()
        );
    } else {
        sqlx::query(
            "INSERT INTO audit_log (actor_id, actor_name_snapshot, action, target_type, target_id, metadata)
             VALUES (NULL, 'boardwright-cli', 'config.apply', 'config', NULL, $1)",
        )
        .bind(serde_json::json!({
            "changes_count": changes.len(),
            "changes": changes,
        }))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        println!(
            "Applied {} change(s) successfully (audit logged).",
            changes.len()
        );
    }
    Ok(())
}
