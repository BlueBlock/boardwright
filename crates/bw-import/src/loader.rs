//! PostgreSQL bulk loader, `--dry-run` planner, `BlobStore` ingestion, and sequence sync.

use std::collections::{HashMap, HashSet};

use bw_bbcode::{AttachmentRef, RenderContext, SmileyDef, render_bbcode, render_markdown};
use bw_core::blob::{BlobStore, attachment_storage_key, avatar_storage_key, thumbnail_storage_key};
use bw_core::totp::encrypt_totp_secret;
use bw_core::types::{AccountStatus, AttachmentId, BodyFormat, PasswordScheme, UserId};
use bw_db::forum::ForumRepo;
use bytes::Bytes;
use rayon::prelude::*;
use serde::Serialize;
use sha2::{Digest as _, Sha256};
use sqlx::PgPool;
use sqlx::types::ipnetwork::IpNetwork;

use crate::ImportError;
use crate::collisions::{CollisionSummary, resolve_user_collisions};
use crate::ir::{AttachmentPayload, ImportDataset, ImportWatermark};
use crate::verify::IDENTITY_TABLES;

#[derive(Debug, Clone)]
pub struct ImportOptions {
    pub dry_run: bool,
    pub delta: bool,
    pub totp_key: Option<[u8; 32]>,
    pub ts_config: String,
    pub base_path: String,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            dry_run: false,
            delta: false,
            totp_key: None,
            ts_config: "english".to_string(),
            base_path: String::new(),
        }
    }
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct ImportSummary {
    pub dry_run: bool,
    pub delta: bool,
    pub categories: usize,
    pub groups: usize,
    pub users: usize,
    pub boards: usize,
    pub topics: usize,
    pub merged_topic_redirects: usize,
    pub posts: usize,
    pub attachments_present: usize,
    pub attachments_missing: usize,
    pub attachments_size_mismatch: usize,
    pub polls: usize,
    pub poll_choices: usize,
    pub poll_votes: usize,
    pub pm_conversations: usize,
    pub pm_messages: usize,
    pub bans: usize,
    pub reaction_types: usize,
    pub post_reactions: usize,
    pub bookmarks: usize,
    pub topic_ratings: usize,
    pub monthly_activity_peaks: usize,
    pub warnings: Vec<String>,
    pub collisions: CollisionSummary,
    pub watermark: ImportWatermark,
}

pub async fn load_dataset(
    pool: &PgPool,
    blob_store: &dyn BlobStore,
    mut dataset: ImportDataset,
    opts: &ImportOptions,
) -> Result<ImportSummary, ImportError> {
    // PostgreSQL UTF-8 TEXT columns strictly reject embedded NUL (0x00) bytes,
    // which legacy MySQL/MariaDB forum databases occasionally contain.
    strip_nul_bytes_dataset(&mut dataset);

    // 1. Resolve CI username & email collisions (including existing users on --delta).
    let (existing_usernames, existing_emails) = if opts.delta {
        load_existing_user_keys(pool).await?
    } else {
        (HashMap::new(), HashMap::new())
    };
    let collisions =
        resolve_user_collisions(&mut dataset.users, &existing_usernames, &existing_emails);

    let smiley_defs: Vec<SmileyDef> = dataset
        .smileys
        .iter()
        .map(|s| SmileyDef {
            code: s.code.clone(),
            filename: s.filename.clone(),
            description: s.description.clone(),
        })
        .collect();

    // Index post attachment refs per post for `[attach=id]` rendering parity.
    let mut post_att_refs: HashMap<i64, HashMap<i64, AttachmentRef>> = HashMap::new();
    let mut present_attachments = 0usize;
    let mut missing_attachments = 0usize;
    let mut size_mismatch_attachments = 0usize;
    for att in &dataset.attachments {
        let actual_len = match &att.payload {
            Some(AttachmentPayload::FilePath(p)) => std::fs::metadata(p)
                .ok()
                .filter(|m| m.is_file())
                .map(|m| m.len()),
            Some(AttachmentPayload::Bytes(b)) => Some(b.len() as u64),
            None => None,
        };
        if let Some(len) = actual_len {
            present_attachments += 1;
            if let Some(exp) = att.expected_size_bytes
                && exp > 0
                && i64::try_from(len).unwrap_or(-1) != exp
            {
                size_mismatch_attachments += 1;
            }
            if let Some(pid) = att.post_id {
                let is_img = is_image_filename(&att.filename, &att.mime_hint);
                post_att_refs.entry(pid).or_default().insert(
                    att.id,
                    AttachmentRef {
                        id: att.id,
                        filename: att.filename.clone(),
                        is_image: is_img,
                        has_thumbnail: att.thumbnail_payload.is_some(),
                        ..AttachmentRef::default()
                    },
                );
            }
        } else {
            missing_attachments += 1;
        }
    }

    // Pre-render posts cleanly with Rayon even in dry-run to validate zero rendering errors.
    let rendered_posts = render_posts_parallel(
        &dataset.posts,
        &opts.base_path,
        &smiley_defs,
        &post_att_refs,
    );

    let mut summary = ImportSummary {
        dry_run: opts.dry_run,
        delta: opts.delta,
        categories: dataset.categories.len(),
        groups: dataset.groups.len(),
        users: dataset.users.len(),
        boards: dataset.boards.len(),
        topics: dataset.topics.len(),
        merged_topic_redirects: dataset.merged_topic_redirects.len(),
        posts: dataset.posts.len(),
        attachments_present: present_attachments,
        attachments_missing: missing_attachments,
        attachments_size_mismatch: size_mismatch_attachments,
        polls: dataset.polls.len(),
        poll_choices: dataset.poll_choices.len(),
        poll_votes: dataset.poll_votes.len(),
        pm_conversations: dataset.pm_conversations.len(),
        pm_messages: dataset.pm_messages.len(),
        bans: dataset.bans.len(),
        reaction_types: dataset.reaction_types.len(),
        post_reactions: dataset.post_reactions.len(),
        bookmarks: dataset.bookmarks.len(),
        topic_ratings: dataset.topic_ratings.len() + dataset.topic_rating_summaries.len(),
        monthly_activity_peaks: dataset.monthly_activity_peaks.len(),
        warnings: Vec::new(),
        collisions,
        watermark: dataset.watermark.clone(),
    };

    if opts.dry_run {
        append_attachment_warnings(&mut summary);
        return Ok(summary);
    }

    // 2. Live PostgreSQL + BlobStore load
    load_settings(pool, &dataset).await?;
    load_groups_and_categories(pool, &dataset).await?;
    load_users(pool, &dataset, &smiley_defs, opts).await?;
    load_boards_and_permissions(pool, &dataset).await?;
    load_polls(pool, &dataset).await?;
    load_topics_and_redirects(pool, &dataset).await?;
    load_posts_batched(pool, &dataset.posts, &rendered_posts, &opts.ts_config).await?;
    let (loaded_ok, loaded_missing, loaded_size_mismatch) =
        load_attachments(pool, blob_store, &dataset).await?;
    summary.attachments_present = loaded_ok;
    summary.attachments_missing = loaded_missing;
    summary.attachments_size_mismatch = loaded_size_mismatch;
    append_attachment_warnings(&mut summary);
    load_poll_votes(pool, &dataset).await?;
    load_smileys_and_custom_fields(pool, &dataset).await?;
    load_pms(pool, &dataset, &smiley_defs, &opts.base_path).await?;
    load_bans_read_state_and_mod(pool, &dataset).await?;
    let mod_counts = load_optional_mod_tables(pool, &dataset).await?;
    summary.reaction_types = mod_counts.reaction_types;
    summary.post_reactions = mod_counts.post_reactions;
    summary.bookmarks = mod_counts.bookmarks;
    summary.topic_ratings = mod_counts.topic_ratings;
    summary.monthly_activity_peaks = mod_counts.monthly_activity_peaks;

    let _ = ForumRepo::recalculate_all_counters(pool).await?;
    sync_identity_sequences(pool).await?;
    save_watermark(pool, &dataset.watermark).await?;

    Ok(summary)
}

fn append_attachment_warnings(summary: &mut ImportSummary) {
    if summary.attachments_missing > 0 {
        summary.warnings.push(format!(
            "{} attachment file(s) missing or unreadable on disk (skipped without aborting import)",
            summary.attachments_missing
        ));
    }
    if summary.attachments_size_mismatch > 0 {
        summary.warnings.push(format!(
            "{} attachment file(s) had disk size differing from source metadata (ingested actual disk bytes and SHA-256)",
            summary.attachments_size_mismatch
        ));
    }
}

fn strip_nul(s: &mut String) {
    if s.contains('\0') {
        s.retain(|c| c != '\0');
    }
}

fn strip_nul_opt(opt: &mut Option<String>) {
    if let Some(s) = opt {
        strip_nul(s);
    }
}

fn strip_nul_bytes_dataset(ds: &mut ImportDataset) {
    strip_nul_opt(&mut ds.settings.site_name);
    for c in &mut ds.categories {
        strip_nul(&mut c.name);
        strip_nul(&mut c.slug);
    }
    for g in &mut ds.groups {
        strip_nul(&mut g.name);
        strip_nul(&mut g.description);
        strip_nul_opt(&mut g.badge_color);
    }
    for p in &mut ds.permission_profiles {
        strip_nul(&mut p.name);
    }
    for p in &mut ds.global_permissions {
        strip_nul(&mut p.permission_key);
    }
    for p in &mut ds.board_permissions {
        strip_nul(&mut p.permission_key);
    }
    for u in &mut ds.users {
        strip_nul(&mut u.username);
        strip_nul(&mut u.display_name);
        strip_nul(&mut u.email);
        strip_nul(&mut u.password_hash);
        strip_nul(&mut u.custom_title);
        strip_nul(&mut u.signature_raw);
        strip_nul_opt(&mut u.avatar_url);
    }
    for b in &mut ds.boards {
        strip_nul(&mut b.name);
        strip_nul(&mut b.slug);
        strip_nul(&mut b.description);
        strip_nul_opt(&mut b.redirect_url);
    }
    for p in &mut ds.polls {
        strip_nul(&mut p.question);
        strip_nul(&mut p.hide_results_mode);
    }
    for c in &mut ds.poll_choices {
        strip_nul(&mut c.label);
    }
    for t in &mut ds.topics {
        strip_nul(&mut t.author_name_snapshot);
        strip_nul(&mut t.title);
        strip_nul(&mut t.slug);
    }
    for p in &mut ds.posts {
        strip_nul(&mut p.author_name_snapshot);
        strip_nul(&mut p.subject);
        strip_nul(&mut p.body_raw);
        strip_nul(&mut p.edit_reason);
    }
    for a in &mut ds.attachments {
        strip_nul(&mut a.filename);
        strip_nul(&mut a.mime_hint);
    }
    for s in &mut ds.smileys {
        strip_nul(&mut s.code);
        strip_nul(&mut s.filename);
        strip_nul(&mut s.description);
    }
    for cf in &mut ds.custom_fields {
        strip_nul(&mut cf.slug);
        strip_nul(&mut cf.name);
        strip_nul(&mut cf.description);
        strip_nul(&mut cf.field_type);
    }
    for v in &mut ds.custom_field_values {
        strip_nul(&mut v.value);
    }
    for c in &mut ds.pm_conversations {
        strip_nul(&mut c.subject);
    }
    for m in &mut ds.pm_messages {
        strip_nul(&mut m.sender_name_snapshot);
        strip_nul(&mut m.body_raw);
    }
    for l in &mut ds.pm_labels {
        strip_nul(&mut l.name);
        strip_nul_opt(&mut l.color);
    }
    for b in &mut ds.bans {
        strip_nul(&mut b.scope);
        strip_nul(&mut b.reason);
        strip_nul(&mut b.staff_notes);
        for rule in &mut b.rules {
            if let crate::ir::ImportBanRule::EmailPattern(pat) = rule {
                strip_nul(pat);
            }
        }
    }
    for d in &mut ds.drafts {
        strip_nul(&mut d.subject);
        strip_nul(&mut d.body_raw);
    }
    for r in &mut ds.reports {
        strip_nul(&mut r.target_type);
        strip_nul(&mut r.reason);
        strip_nul(&mut r.status);
    }
    for rc in &mut ds.report_comments {
        strip_nul(&mut rc.body);
    }
    for ev in &mut ds.audit_events {
        strip_nul(&mut ev.actor_name_snapshot);
        strip_nul(&mut ev.action);
        strip_nul(&mut ev.target_type);
    }
    for rt in &mut ds.reaction_types {
        strip_nul(&mut rt.reaction_key);
        strip_nul(&mut rt.emoji);
        strip_nul(&mut rt.label);
    }
    for pr in &mut ds.post_reactions {
        strip_nul(&mut pr.reaction_key);
    }
    for bm in &mut ds.bookmarks {
        strip_nul(&mut bm.note);
    }
    for mp in &mut ds.monthly_activity_peaks {
        strip_nul(&mut mp.year_month);
    }
}

async fn load_existing_user_keys(
    pool: &PgPool,
) -> Result<(HashMap<String, i64>, HashMap<String, i64>), ImportError> {
    let rows: Vec<(i64, String, String)> = sqlx::query_as("SELECT id, username, email FROM users")
        .fetch_all(pool)
        .await?;
    let mut unames = HashMap::with_capacity(rows.len());
    let mut emails = HashMap::with_capacity(rows.len());
    for (id, u, e) in rows {
        unames.insert(u.to_ascii_lowercase(), id);
        emails.insert(e.to_ascii_lowercase(), id);
    }
    Ok((unames, emails))
}

struct RenderedPostRow {
    html: String,
    plain: String,
}

fn render_posts_parallel(
    posts: &[crate::ir::ImportPost],
    base_path: &str,
    smileys: &[SmileyDef],
    att_map: &HashMap<i64, HashMap<i64, AttachmentRef>>,
) -> Vec<RenderedPostRow> {
    static EMPTY_ATT: std::sync::LazyLock<HashMap<i64, AttachmentRef>> =
        std::sync::LazyLock::new(HashMap::new);
    posts
        .par_iter()
        .map(|p| {
            let post_atts = att_map.get(&p.id).unwrap_or(&EMPTY_ATT);
            let ctx = RenderContext {
                base_path,
                allow_http_images: false,
                smileys,
                post_attachments: post_atts,
                custom_renderer: None,
            };
            let out = match p.body_format {
                BodyFormat::SmfBbcode => render_bbcode(&p.body_raw, &ctx, &[]),
                BodyFormat::Markdown => render_markdown(&p.body_raw, &ctx),
            };
            RenderedPostRow {
                html: out.html,
                plain: out.plain_text,
            }
        })
        .collect()
}

async fn load_settings(pool: &PgPool, dataset: &ImportDataset) -> Result<(), ImportError> {
    if let Some(ref name) = dataset.settings.site_name {
        sqlx::query(
            "INSERT INTO settings (key, value) VALUES ('site.name', $1)
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, updated_at = NOW()",
        )
        .bind(serde_json::Value::String(name.clone()))
        .execute(pool)
        .await?;
    }
    if let Some(allow_guests) = dataset.settings.allow_guest_access {
        sqlx::query(
            "INSERT INTO settings (key, value) VALUES ('site.allow_guest_access', $1)
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, updated_at = NOW()",
        )
        .bind(serde_json::Value::Bool(allow_guests))
        .execute(pool)
        .await?;
    }
    Ok(())
}

async fn load_groups_and_categories(
    pool: &PgPool,
    dataset: &ImportDataset,
) -> Result<(), ImportError> {
    for g in &dataset.groups {
        sqlx::query(
            "INSERT INTO groups (
                id, name, description, badge_color, min_posts,
                is_system, is_staff, is_admin, require_2fa, sort_order
             )
             VALUES ($1, $2, $3, $4, $5, ($1 IN (-1, 0, 1, 2)), $6, $7, $8, $9)
             ON CONFLICT (id) DO UPDATE SET
                name = EXCLUDED.name,
                description = EXCLUDED.description,
                badge_color = EXCLUDED.badge_color,
                min_posts = EXCLUDED.min_posts,
                is_staff = groups.is_staff OR EXCLUDED.is_staff,
                is_admin = groups.is_admin OR EXCLUDED.is_admin,
                require_2fa = EXCLUDED.require_2fa,
                sort_order = EXCLUDED.sort_order",
        )
        .bind(g.id)
        .bind(&g.name)
        .bind(&g.description)
        .bind(&g.badge_color)
        .bind(g.min_posts)
        .bind(g.is_staff)
        .bind(g.is_admin)
        .bind(g.require_2fa)
        .bind(g.sort_order)
        .execute(pool)
        .await?;
    }

    for p in &dataset.permission_profiles {
        sqlx::query(
            "INSERT INTO permission_profiles (id, name, is_system)
             VALUES ($1, $2, $3)
             ON CONFLICT (id) DO UPDATE SET name = EXCLUDED.name",
        )
        .bind(p.id)
        .bind(&p.name)
        .bind(p.is_system)
        .execute(pool)
        .await?;
    }

    for c in &dataset.categories {
        sqlx::query(
            "INSERT INTO categories (id, name, slug, sort_order)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (id) DO UPDATE SET
                name = EXCLUDED.name, slug = EXCLUDED.slug, sort_order = EXCLUDED.sort_order",
        )
        .bind(c.id)
        .bind(&c.name)
        .bind(&c.slug)
        .bind(c.sort_order)
        .execute(pool)
        .await?;
    }
    Ok(())
}

async fn load_users(
    pool: &PgPool,
    dataset: &ImportDataset,
    smileys: &[SmileyDef],
    opts: &ImportOptions,
) -> Result<(), ImportError> {
    let valid_groups: HashSet<i64> = sqlx::query_scalar("SELECT id FROM groups")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();

    for u in &dataset.users {
        let sig_ctx = RenderContext {
            base_path: &opts.base_path,
            allow_http_images: false,
            smileys,
            ..Default::default()
        };
        let sig_html = if u.signature_raw.trim().is_empty() {
            String::new()
        } else {
            match u.signature_format {
                BodyFormat::SmfBbcode => render_bbcode(&u.signature_raw, &sig_ctx, &[]).html,
                BodyFormat::Markdown => render_markdown(&u.signature_raw, &sig_ctx).html,
            }
        };
        let primary_gid = if valid_groups.contains(&u.primary_group_id) {
            u.primary_group_id
        } else {
            0
        };

        sqlx::query(
            "INSERT INTO users (
                id, username, display_name, email, password_hash, password_scheme,
                status, primary_group_id, post_count, custom_title,
                signature_raw, signature_format, signature_html_cache,
                signature_render_version, avatar_url, last_login_at, created_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, 1, $14, $15, $16)
             ON CONFLICT (id) DO UPDATE SET
                username = EXCLUDED.username,
                display_name = EXCLUDED.display_name,
                email = EXCLUDED.email,
                password_hash = EXCLUDED.password_hash,
                password_scheme = EXCLUDED.password_scheme,
                status = EXCLUDED.status,
                primary_group_id = EXCLUDED.primary_group_id,
                custom_title = EXCLUDED.custom_title,
                signature_raw = EXCLUDED.signature_raw,
                signature_html_cache = EXCLUDED.signature_html_cache,
                avatar_url = COALESCE(EXCLUDED.avatar_url, users.avatar_url),
                last_login_at = COALESCE(EXCLUDED.last_login_at, users.last_login_at)",
        )
        .bind(u.id)
        .bind(&u.username)
        .bind(&u.display_name)
        .bind(&u.email)
        .bind(&u.password_hash)
        .bind(password_scheme_str(u.password_scheme))
        .bind(account_status_str(u.status))
        .bind(primary_gid)
        .bind(u.post_count.max(0))
        .bind(&u.custom_title)
        .bind(&u.signature_raw)
        .bind(body_format_str(u.signature_format))
        .bind(&sig_html)
        .bind(&u.avatar_url)
        .bind(u.last_login_at)
        .bind(u.created_at)
        .execute(pool)
        .await?;

        for &gid in &u.additional_group_ids {
            if valid_groups.contains(&gid) && gid > 0 {
                sqlx::query(
                    "INSERT INTO user_groups (user_id, group_id)
                     VALUES ($1, $2) ON CONFLICT DO NOTHING",
                )
                .bind(u.id)
                .bind(gid)
                .execute(pool)
                .await?;
            }
        }

        if let (Some(key), Some(secret)) = (&opts.totp_key, &u.totp_secret_raw)
            && !secret.is_empty()
            && let Ok(enc) = encrypt_totp_secret(key, UserId(u.id), secret)
        {
            sqlx::query(
                "INSERT INTO user_totp (user_id, secret_encrypted, enabled, verified_at)
                 VALUES ($1, $2, TRUE, NOW())
                 ON CONFLICT (user_id) DO NOTHING",
            )
            .bind(u.id)
            .bind(enc)
            .execute(pool)
            .await?;
        }
    }
    Ok(())
}

async fn load_boards_and_permissions(
    pool: &PgPool,
    dataset: &ImportDataset,
) -> Result<(), ImportError> {
    let valid_profiles: HashSet<i64> = sqlx::query_scalar("SELECT id FROM permission_profiles")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();

    // Pass 1: parent_board_id = NULL to avoid parent-before-child FK violations.
    for b in &dataset.boards {
        let profile_id = if valid_profiles.contains(&b.permission_profile_id) {
            b.permission_profile_id
        } else {
            1
        };
        sqlx::query(
            "INSERT INTO boards (
                id, category_id, parent_board_id, permission_profile_id,
                name, slug, description, sort_order, count_posts, is_recycle_bin, redirect_url
             )
             VALUES ($1, $2, NULL, $3, $4, $5, $6, $7, $8, $9, $10)
             ON CONFLICT (id) DO UPDATE SET
                category_id = EXCLUDED.category_id,
                permission_profile_id = EXCLUDED.permission_profile_id,
                name = EXCLUDED.name,
                slug = EXCLUDED.slug,
                description = EXCLUDED.description,
                sort_order = EXCLUDED.sort_order,
                count_posts = EXCLUDED.count_posts,
                is_recycle_bin = EXCLUDED.is_recycle_bin,
                redirect_url = EXCLUDED.redirect_url",
        )
        .bind(b.id)
        .bind(b.category_id)
        .bind(profile_id)
        .bind(&b.name)
        .bind(&b.slug)
        .bind(&b.description)
        .bind(b.sort_order)
        .bind(b.count_posts)
        .bind(b.is_recycle_bin)
        .bind(&b.redirect_url)
        .execute(pool)
        .await?;
    }

    // Pass 2: link parents cleanly
    let valid_boards: HashSet<i64> = sqlx::query_scalar("SELECT id FROM boards")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();
    for b in &dataset.boards {
        if let Some(pid) = b.parent_board_id
            && pid != b.id
            && valid_boards.contains(&pid)
        {
            sqlx::query("UPDATE boards SET parent_board_id = $2 WHERE id = $1")
                .bind(b.id)
                .bind(pid)
                .execute(pool)
                .await?;
        }
    }

    let valid_groups: HashSet<i64> = sqlx::query_scalar("SELECT id FROM groups")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();
    let valid_users: HashSet<i64> = sqlx::query_scalar("SELECT id FROM users")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();

    for gp in &dataset.global_permissions {
        if valid_groups.contains(&gp.group_id) {
            sqlx::query(
                "INSERT INTO global_permissions (group_id, permission_key, effect)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (group_id, permission_key) DO UPDATE SET effect = EXCLUDED.effect",
            )
            .bind(gp.group_id)
            .bind(&gp.permission_key)
            .bind(if gp.allow { "allow" } else { "deny" })
            .execute(pool)
            .await?;
        }
    }

    for bp in &dataset.board_permissions {
        if valid_profiles.contains(&bp.profile_id) && valid_groups.contains(&bp.group_id) {
            sqlx::query(
                "INSERT INTO board_permissions (profile_id, group_id, permission_key, effect)
                 VALUES ($1, $2, $3, $4)
                 ON CONFLICT (profile_id, group_id, permission_key) DO UPDATE SET effect = EXCLUDED.effect",
            )
            .bind(bp.profile_id)
            .bind(bp.group_id)
            .bind(&bp.permission_key)
            .bind(if bp.allow { "allow" } else { "deny" })
            .execute(pool)
            .await?;
        }
    }

    for bm in &dataset.board_moderators {
        if valid_boards.contains(&bm.board_id) && valid_users.contains(&bm.user_id) {
            sqlx::query(
                "INSERT INTO board_moderators (board_id, user_id)
                 VALUES ($1, $2) ON CONFLICT DO NOTHING",
            )
            .bind(bm.board_id)
            .bind(bm.user_id)
            .execute(pool)
            .await?;
        }
    }

    for bmg in &dataset.board_moderator_groups {
        if valid_boards.contains(&bmg.board_id) && valid_groups.contains(&bmg.group_id) {
            sqlx::query(
                "INSERT INTO board_moderator_groups (board_id, group_id)
                 VALUES ($1, $2) ON CONFLICT DO NOTHING",
            )
            .bind(bmg.board_id)
            .bind(bmg.group_id)
            .execute(pool)
            .await?;
        }
    }

    Ok(())
}

async fn load_polls(pool: &PgPool, dataset: &ImportDataset) -> Result<(), ImportError> {
    let valid_users: HashSet<i64> = sqlx::query_scalar("SELECT id FROM users")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();

    for p in &dataset.polls {
        let author = p.author_id.filter(|id| valid_users.contains(id));
        sqlx::query(
            "INSERT INTO polls (
                id, question, author_id, max_votes, change_vote,
                hide_results_mode, guest_vote, is_locked, expires_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
             ON CONFLICT (id) DO UPDATE SET
                question = EXCLUDED.question,
                is_locked = EXCLUDED.is_locked,
                expires_at = EXCLUDED.expires_at",
        )
        .bind(p.id)
        .bind(&p.question)
        .bind(author)
        .bind(p.max_votes.max(1))
        .bind(p.change_vote)
        .bind(&p.hide_results_mode)
        .bind(p.guest_vote)
        .bind(p.is_locked)
        .bind(p.expires_at)
        .execute(pool)
        .await?;
    }

    for ch in &dataset.poll_choices {
        let existing: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM poll_choices WHERE poll_id = $1 AND sort_order = $2 LIMIT 1",
        )
        .bind(ch.poll_id)
        .bind(ch.sort_order)
        .fetch_optional(pool)
        .await?;

        if let Some(cid) = existing {
            sqlx::query("UPDATE poll_choices SET label = $2 WHERE id = $1")
                .bind(cid)
                .bind(&ch.label)
                .execute(pool)
                .await?;
        } else {
            sqlx::query(
                "INSERT INTO poll_choices (poll_id, label, sort_order)
                 VALUES ($1, $2, $3)",
            )
            .bind(ch.poll_id)
            .bind(&ch.label)
            .bind(ch.sort_order)
            .execute(pool)
            .await?;
        }
    }
    Ok(())
}

async fn load_topics_and_redirects(
    pool: &PgPool,
    dataset: &ImportDataset,
) -> Result<(), ImportError> {
    let valid_users: HashSet<i64> = sqlx::query_scalar("SELECT id FROM users")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();
    let valid_polls: HashSet<i64> = sqlx::query_scalar("SELECT id FROM polls")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();

    for t in &dataset.topics {
        let author = t.author_id.filter(|id| valid_users.contains(id));
        let poll_id = t.poll_id.filter(|id| valid_polls.contains(id));
        sqlx::query(
            "INSERT INTO topics (
                id, board_id, author_id, author_name_snapshot, title, slug,
                is_sticky, is_locked, is_approved, view_count, poll_id,
                created_at, last_post_at, updated_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $12, $12)
             ON CONFLICT (id) DO UPDATE SET
                board_id = EXCLUDED.board_id,
                title = EXCLUDED.title,
                slug = EXCLUDED.slug,
                is_sticky = EXCLUDED.is_sticky,
                is_locked = EXCLUDED.is_locked,
                is_approved = EXCLUDED.is_approved,
                view_count = EXCLUDED.view_count,
                poll_id = EXCLUDED.poll_id",
        )
        .bind(t.id)
        .bind(t.board_id)
        .bind(author)
        .bind(&t.author_name_snapshot)
        .bind(&t.title)
        .bind(&t.slug)
        .bind(t.is_sticky)
        .bind(t.is_locked)
        .bind(t.is_approved)
        .bind(t.view_count.max(0))
        .bind(poll_id)
        .bind(t.created_at)
        .execute(pool)
        .await?;
    }

    for r in &dataset.merged_topic_redirects {
        sqlx::query(
            "INSERT INTO legacy_id_map (source_kind, legacy_id, target_id)
             VALUES ('merged_topic', $1, $2)
             ON CONFLICT (source_kind, legacy_id) DO UPDATE SET target_id = EXCLUDED.target_id",
        )
        .bind(r.legacy_topic_id)
        .bind(r.target_topic_id)
        .execute(pool)
        .await?;
    }
    Ok(())
}

async fn load_posts_batched(
    pool: &PgPool,
    posts: &[crate::ir::ImportPost],
    rendered: &[RenderedPostRow],
    ts_config: &str,
) -> Result<(), ImportError> {
    if posts.is_empty() {
        return Ok(());
    }
    let valid_users: HashSet<i64> = sqlx::query_scalar("SELECT id FROM users")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();
    let valid_topics: HashSet<i64> = sqlx::query_scalar("SELECT id FROM topics")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();

    const BATCH: usize = 500;
    for chunk_start in (0..posts.len()).step_by(BATCH) {
        let chunk_end = (chunk_start + BATCH).min(posts.len());
        let mut ids = Vec::with_capacity(BATCH);
        let mut topic_ids = Vec::with_capacity(BATCH);
        let mut board_ids = Vec::with_capacity(BATCH);
        let mut author_ids = Vec::with_capacity(BATCH);
        let mut author_names = Vec::with_capacity(BATCH);
        let mut subjects = Vec::with_capacity(BATCH);
        let mut raws = Vec::with_capacity(BATCH);
        let mut formats = Vec::with_capacity(BATCH);
        let mut htmls = Vec::with_capacity(BATCH);
        let mut plains = Vec::with_capacity(BATCH);
        let mut approveds = Vec::with_capacity(BATCH);
        let mut edited_ats = Vec::with_capacity(BATCH);
        let mut edit_reasons = Vec::with_capacity(BATCH);
        let mut ips: Vec<Option<IpNetwork>> = Vec::with_capacity(BATCH);
        let mut createds = Vec::with_capacity(BATCH);

        for idx in chunk_start..chunk_end {
            let p = &posts[idx];
            if !valid_topics.contains(&p.topic_id) {
                continue;
            }
            let r = &rendered[idx];
            ids.push(p.id);
            topic_ids.push(p.topic_id);
            board_ids.push(p.board_id);
            author_ids.push(p.author_id.filter(|id| valid_users.contains(id)));
            author_names.push(p.author_name_snapshot.as_str());
            subjects.push(p.subject.as_str());
            raws.push(p.body_raw.as_str());
            formats.push(body_format_str(p.body_format));
            htmls.push(r.html.as_str());
            plains.push(r.plain.as_str());
            approveds.push(p.is_approved);
            edited_ats.push(p.edited_at);
            edit_reasons.push(p.edit_reason.as_str());
            ips.push(p.ip_addr.map(IpNetwork::from));
            createds.push(p.created_at);
        }

        if ids.is_empty() {
            continue;
        }

        sqlx::query(
            "INSERT INTO posts (
                id, topic_id, board_id, author_id, author_name_snapshot,
                subject, body_raw, body_format, body_html_cache, render_version,
                is_approved, edited_at, edit_reason, ip_addr, created_at, search_tsv
             )
             SELECT
                id, t_id, b_id, a_id, a_name,
                subj, raw, fmt, html, 1,
                approved, ed_at, ed_reason, ip, created,
                setweight(to_tsvector($16::regconfig, subj), 'A') ||
                setweight(to_tsvector($16::regconfig, plain), 'B')
             FROM UNNEST(
                $1::bigint[], $2::bigint[], $3::bigint[], $4::bigint[], $5::text[],
                $6::text[], $7::text[], $8::text[], $9::text[], $10::text[],
                $11::bool[], $12::timestamptz[], $13::text[], $14::inet[], $15::timestamptz[]
             ) AS v(id, t_id, b_id, a_id, a_name, subj, raw, fmt, html, plain, approved, ed_at, ed_reason, ip, created)
             ON CONFLICT (id) DO UPDATE SET
                topic_id = EXCLUDED.topic_id,
                board_id = EXCLUDED.board_id,
                subject = EXCLUDED.subject,
                body_raw = EXCLUDED.body_raw,
                body_html_cache = EXCLUDED.body_html_cache,
                render_version = 1,
                is_approved = EXCLUDED.is_approved,
                edited_at = EXCLUDED.edited_at,
                edit_reason = EXCLUDED.edit_reason,
                search_tsv = EXCLUDED.search_tsv",
        )
        .bind(&ids)
        .bind(&topic_ids)
        .bind(&board_ids)
        .bind(&author_ids)
        .bind(&author_names)
        .bind(&subjects)
        .bind(&raws)
        .bind(&formats)
        .bind(&htmls)
        .bind(&plains)
        .bind(&approveds)
        .bind(&edited_ats)
        .bind(&edit_reasons)
        .bind(&ips)
        .bind(&createds)
        .bind(ts_config)
        .execute(pool)
        .await?;
    }
    Ok(())
}

async fn load_attachments(
    pool: &PgPool,
    blob_store: &dyn BlobStore,
    dataset: &ImportDataset,
) -> Result<(usize, usize, usize), ImportError> {
    let valid_posts: HashSet<i64> = sqlx::query_scalar("SELECT id FROM posts")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();
    let valid_users: HashSet<i64> = sqlx::query_scalar("SELECT id FROM users")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();

    let mut ok_count = 0usize;
    let mut missing_count = 0usize;
    let mut size_mismatch_count = 0usize;

    for att in &dataset.attachments {
        if !att.is_avatar && att.post_id.is_none_or(|pid| !valid_posts.contains(&pid)) {
            continue;
        }
        let Some(data) = read_payload_bytes(att.payload.as_ref()) else {
            missing_count += 1;
            continue;
        };

        let size_bytes = i64::try_from(data.len()).unwrap_or(0);
        if let Some(exp) = att.expected_size_bytes
            && exp > 0
            && size_bytes != exp
        {
            size_mismatch_count += 1;
        }
        let sha_bytes = Sha256::digest(&data).to_vec();
        let sha_hex = hex::encode(&sha_bytes);
        let mime = detect_mime(&att.filename, &att.mime_hint, &data);

        let key = if att.is_avatar
            && let Some(uid) = att.avatar_user_id
        {
            avatar_storage_key(UserId(uid), &sha_hex)
        } else {
            attachment_storage_key(AttachmentId(att.id), &sha_hex)
        };
        blob_store.put(&key, Bytes::from(data)).await?;

        let thumb_key = if let Some(t_bytes) = read_payload_bytes(att.thumbnail_payload.as_ref()) {
            let t_sha = hex::encode(Sha256::digest(&t_bytes));
            let tk = thumbnail_storage_key(AttachmentId(att.id), &t_sha);
            blob_store.put(&tk, Bytes::from(t_bytes)).await?;
            Some(tk)
        } else {
            None
        };

        let uploader = att.uploader_id.filter(|id| valid_users.contains(id));
        sqlx::query(
            "INSERT INTO attachments (
                id, post_id, uploader_id, filename, mime_type, size_bytes, sha256,
                storage_key, width, height, thumbnail_key, download_count, is_inline, is_avatar, created_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, FALSE, $13, $14)
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(att.id)
        .bind(if att.is_avatar { None } else { att.post_id })
        .bind(uploader)
        .bind(&att.filename)
        .bind(&mime)
        .bind(size_bytes)
        .bind(&sha_bytes)
        .bind(&key)
        .bind(att.width)
        .bind(att.height)
        .bind(&thumb_key)
        .bind(att.download_count.max(0))
        .bind(att.is_avatar)
        .bind(att.created_at)
        .execute(pool)
        .await?;

        if att.is_avatar
            && let Some(uid) = att.avatar_user_id
            && valid_users.contains(&uid)
        {
            sqlx::query("UPDATE users SET avatar_attachment_id = $2 WHERE id = $1")
                .bind(uid)
                .bind(att.id)
                .execute(pool)
                .await?;
        }
        ok_count += 1;
    }

    Ok((ok_count, missing_count, size_mismatch_count))
}

async fn load_poll_votes(pool: &PgPool, dataset: &ImportDataset) -> Result<(), ImportError> {
    if dataset.poll_votes.is_empty() {
        return Ok(());
    }
    let choice_rows: Vec<(i64, i64, i32)> =
        sqlx::query_as("SELECT id, poll_id, sort_order FROM poll_choices")
            .fetch_all(pool)
            .await?;
    let mut choice_map: HashMap<(i64, i32), i64> = HashMap::with_capacity(choice_rows.len());
    for (cid, pid, idx) in choice_rows {
        choice_map.insert((pid, idx), cid);
    }
    let valid_users: HashSet<i64> = sqlx::query_scalar("SELECT id FROM users")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();

    for v in &dataset.poll_votes {
        if !valid_users.contains(&v.user_id) {
            continue;
        }
        let Some(&choice_id) = choice_map.get(&(v.poll_id, v.source_choice_index)) else {
            continue;
        };
        sqlx::query(
            "INSERT INTO poll_votes (poll_id, choice_id, user_id)
             VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
        )
        .bind(v.poll_id)
        .bind(choice_id)
        .bind(v.user_id)
        .execute(pool)
        .await?;
    }

    // Recalculate cached choice vote counts accurately.
    sqlx::query(
        "UPDATE poll_choices pc
         SET vote_count = COALESCE((
             SELECT COUNT(*)::int FROM poll_votes pv WHERE pv.choice_id = pc.id
         ), 0)",
    )
    .execute(pool)
    .await?;
    Ok(())
}

async fn load_smileys_and_custom_fields(
    pool: &PgPool,
    dataset: &ImportDataset,
) -> Result<(), ImportError> {
    for s in &dataset.smileys {
        sqlx::query(
            "INSERT INTO smileys (code, filename, description, sort_order, show_in_toolbar)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (code) DO NOTHING",
        )
        .bind(&s.code)
        .bind(&s.filename)
        .bind(&s.description)
        .bind(s.sort_order)
        .bind(s.show_in_toolbar)
        .execute(pool)
        .await?;
    }

    for f in &dataset.custom_fields {
        sqlx::query(
            "INSERT INTO custom_profile_fields (
                id, slug, name, description, field_type, options_json,
                show_on_profile, show_on_post, editable_by, sort_order
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'user', $9)
             ON CONFLICT (id) DO UPDATE SET
                name = EXCLUDED.name, description = EXCLUDED.description",
        )
        .bind(f.id)
        .bind(&f.slug)
        .bind(&f.name)
        .bind(&f.description)
        .bind(&f.field_type)
        .bind(&f.options_json)
        .bind(f.show_on_profile)
        .bind(f.show_on_post)
        .bind(f.sort_order)
        .execute(pool)
        .await?;
    }

    let valid_users: HashSet<i64> = sqlx::query_scalar("SELECT id FROM users")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();
    let valid_fields: HashSet<i64> = sqlx::query_scalar("SELECT id FROM custom_profile_fields")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();

    for v in &dataset.custom_field_values {
        if valid_users.contains(&v.user_id) && valid_fields.contains(&v.field_id) {
            sqlx::query(
                "INSERT INTO user_custom_field_values (user_id, field_id, value)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (user_id, field_id) DO UPDATE SET value = EXCLUDED.value, updated_at = NOW()",
            )
            .bind(v.user_id)
            .bind(v.field_id)
            .bind(&v.value)
            .execute(pool)
            .await?;
        }
    }
    Ok(())
}

async fn load_pms(
    pool: &PgPool,
    dataset: &ImportDataset,
    smileys: &[SmileyDef],
    base_path: &str,
) -> Result<(), ImportError> {
    let valid_users: HashSet<i64> = sqlx::query_scalar("SELECT id FROM users")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();

    const CONV_BATCH: usize = 2_000;
    for chunk in dataset.pm_conversations.chunks(CONV_BATCH) {
        let mut ids = Vec::with_capacity(chunk.len());
        let mut subjects = Vec::with_capacity(chunk.len());
        let mut creators = Vec::with_capacity(chunk.len());
        let mut createds = Vec::with_capacity(chunk.len());
        for c in chunk {
            ids.push(c.id);
            subjects.push(c.subject.as_str());
            creators.push(c.created_by.filter(|id| valid_users.contains(id)));
            createds.push(c.created_at);
        }
        sqlx::query(
            "INSERT INTO pm_conversations (id, subject, created_by, created_at)
             SELECT id, subj, creator, created
             FROM UNNEST($1::bigint[], $2::text[], $3::bigint[], $4::timestamptz[])
                  AS v(id, subj, creator, created)
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(&ids)
        .bind(&subjects)
        .bind(&creators)
        .bind(&createds)
        .execute(pool)
        .await?;
    }

    let mut dedup_parts: HashMap<(i64, i64), (i64, bool)> = HashMap::new();
    for p in &dataset.pm_participants {
        if valid_users.contains(&p.user_id) {
            dedup_parts
                .entry((p.conversation_id, p.user_id))
                .and_modify(|(last_read, del)| {
                    *last_read = (*last_read).max(p.last_read_pm_id);
                    *del = p.is_deleted;
                })
                .or_insert((p.last_read_pm_id, p.is_deleted));
        }
    }
    let parts_vec: Vec<((i64, i64), (i64, bool))> = dedup_parts.into_iter().collect();
    const PART_BATCH: usize = 5_000;
    for chunk in parts_vec.chunks(PART_BATCH) {
        let mut cids = Vec::with_capacity(chunk.len());
        let mut uids = Vec::with_capacity(chunk.len());
        let mut reads = Vec::with_capacity(chunk.len());
        let mut dels = Vec::with_capacity(chunk.len());
        for &((cid, uid), (lr, del)) in chunk {
            cids.push(cid);
            uids.push(uid);
            reads.push(lr);
            dels.push(del);
        }
        sqlx::query(
            "INSERT INTO pm_participants (
                conversation_id, user_id, joined_at_pm_id, last_read_pm_id, is_deleted
             )
             SELECT cid, uid, 0, lr, del
             FROM UNNEST($1::bigint[], $2::bigint[], $3::bigint[], $4::bool[])
                  AS v(cid, uid, lr, del)
             ON CONFLICT (conversation_id, user_id) DO UPDATE SET
                last_read_pm_id = GREATEST(pm_participants.last_read_pm_id, EXCLUDED.last_read_pm_id),
                is_deleted = EXCLUDED.is_deleted",
        )
        .bind(&cids)
        .bind(&uids)
        .bind(&reads)
        .bind(&dels)
        .execute(pool)
        .await?;
    }

    let rendered_pms: Vec<String> = dataset
        .pm_messages
        .par_iter()
        .map(|m| {
            let ctx = RenderContext {
                base_path,
                allow_http_images: false,
                smileys,
                ..Default::default()
            };
            match m.body_format {
                BodyFormat::SmfBbcode => render_bbcode(&m.body_raw, &ctx, &[]).html,
                BodyFormat::Markdown => render_markdown(&m.body_raw, &ctx).html,
            }
        })
        .collect();

    const PM_BATCH: usize = 1_000;
    for chunk_start in (0..dataset.pm_messages.len()).step_by(PM_BATCH) {
        let chunk_end = (chunk_start + PM_BATCH).min(dataset.pm_messages.len());
        let cap = chunk_end - chunk_start;
        let mut ids = Vec::with_capacity(cap);
        let mut cids = Vec::with_capacity(cap);
        let mut senders = Vec::with_capacity(cap);
        let mut sender_names = Vec::with_capacity(cap);
        let mut raws = Vec::with_capacity(cap);
        let mut fmts = Vec::with_capacity(cap);
        let mut htmls = Vec::with_capacity(cap);
        let mut ips: Vec<Option<IpNetwork>> = Vec::with_capacity(cap);
        let mut createds = Vec::with_capacity(cap);
        for idx in chunk_start..chunk_end {
            let m = &dataset.pm_messages[idx];
            ids.push(m.id);
            cids.push(m.conversation_id);
            senders.push(m.sender_id.filter(|id| valid_users.contains(id)));
            sender_names.push(m.sender_name_snapshot.as_str());
            raws.push(m.body_raw.as_str());
            fmts.push(body_format_str(m.body_format));
            htmls.push(rendered_pms[idx].as_str());
            ips.push(m.ip_addr.map(IpNetwork::from));
            createds.push(m.created_at);
        }
        sqlx::query(
            "INSERT INTO pm_messages (
                id, conversation_id, sender_id, sender_name_snapshot,
                body_raw, body_format, body_html_cache, render_version, ip_addr, created_at
             )
             SELECT id, cid, sender, sname, raw, fmt, html, 1, ip, created
             FROM UNNEST(
                $1::bigint[], $2::bigint[], $3::bigint[], $4::text[],
                $5::text[], $6::text[], $7::text[], $8::inet[], $9::timestamptz[]
             ) AS v(id, cid, sender, sname, raw, fmt, html, ip, created)
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(&ids)
        .bind(&cids)
        .bind(&senders)
        .bind(&sender_names)
        .bind(&raws)
        .bind(&fmts)
        .bind(&htmls)
        .bind(&ips)
        .bind(&createds)
        .execute(pool)
        .await?;
    }

    for lbl in &dataset.pm_labels {
        if valid_users.contains(&lbl.user_id) {
            sqlx::query(
                "INSERT INTO pm_labels (id, user_id, name, color, sort_order)
                 VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT DO NOTHING",
            )
            .bind(lbl.id)
            .bind(lbl.user_id)
            .bind(&lbl.name)
            .bind(&lbl.color)
            .bind(lbl.sort_order)
            .execute(pool)
            .await?;
        }
    }

    for cl in &dataset.pm_conversation_labels {
        let _ = sqlx::query(
            "INSERT INTO pm_conversation_labels (conversation_id, user_id, label_id)
             VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
        )
        .bind(cl.conversation_id)
        .bind(cl.user_id)
        .bind(cl.label_id)
        .execute(pool)
        .await;
    }

    // Refresh conversation counters & last message pointers.
    sqlx::query(
        "UPDATE pm_conversations c
         SET message_count = sub.cnt,
             last_message_id = sub.last_id,
             last_message_at = sub.last_at
         FROM (
             SELECT conversation_id, COUNT(*)::int AS cnt, MAX(id) AS last_id, MAX(created_at) AS last_at
             FROM pm_messages
             GROUP BY conversation_id
         ) sub
         WHERE c.id = sub.conversation_id",
    )
    .execute(pool)
    .await?;

    Ok(())
}

async fn load_bans_read_state_and_mod(
    pool: &PgPool,
    dataset: &ImportDataset,
) -> Result<(), ImportError> {
    let valid_users: HashSet<i64> = sqlx::query_scalar("SELECT id FROM users")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();
    let valid_topics: HashSet<i64> = sqlx::query_scalar("SELECT id FROM topics")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();
    let valid_boards: HashSet<i64> = sqlx::query_scalar("SELECT id FROM boards")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();

    for ban in &dataset.bans {
        sqlx::query(
            "INSERT INTO bans (id, scope, reason, staff_notes, expires_at, created_at)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (id) DO UPDATE SET
                scope = EXCLUDED.scope, reason = EXCLUDED.reason, expires_at = EXCLUDED.expires_at",
        )
        .bind(ban.id)
        .bind(&ban.scope)
        .bind(&ban.reason)
        .bind(&ban.staff_notes)
        .bind(ban.expires_at)
        .bind(ban.created_at)
        .execute(pool)
        .await?;

        sqlx::query("DELETE FROM ban_rules WHERE ban_id = $1")
            .bind(ban.id)
            .execute(pool)
            .await?;

        for rule in &ban.rules {
            match rule {
                crate::ir::ImportBanRule::UserId(uid) => {
                    if valid_users.contains(uid) {
                        sqlx::query(
                            "INSERT INTO ban_rules (ban_id, rule_type, target_user_id)
                             VALUES ($1, 'user_id', $2)",
                        )
                        .bind(ban.id)
                        .bind(*uid)
                        .execute(pool)
                        .await?;
                    }
                }
                crate::ir::ImportBanRule::EmailPattern(pat) => {
                    sqlx::query(
                        "INSERT INTO ban_rules (ban_id, rule_type, email_pattern)
                         VALUES ($1, 'email_pattern', $2)",
                    )
                    .bind(ban.id)
                    .bind(pat)
                    .execute(pool)
                    .await?;
                }
                crate::ir::ImportBanRule::IpCidr(net) => {
                    if let Ok(ip_net) = IpNetwork::new(net.addr(), net.prefix_len()) {
                        sqlx::query(
                            "INSERT INTO ban_rules (ban_id, rule_type, ip_cidr)
                             VALUES ($1, 'ip_cidr', $2)",
                        )
                        .bind(ban.id)
                        .bind(ip_net)
                        .execute(pool)
                        .await?;
                    }
                }
            }
        }
    }

    let mut dedup_trs: HashMap<(i64, i64), (i64, bool)> = HashMap::new();
    for trs in &dataset.topic_read_states {
        if valid_users.contains(&trs.user_id) && valid_topics.contains(&trs.topic_id) {
            let pid = trs.last_read_post_id.max(0);
            dedup_trs
                .entry((trs.user_id, trs.topic_id))
                .and_modify(|(best, unwatched)| {
                    *best = (*best).max(pid);
                    *unwatched = *unwatched || trs.is_unwatched;
                })
                .or_insert((pid, trs.is_unwatched));
        }
    }
    let trs_vec: Vec<((i64, i64), (i64, bool))> = dedup_trs.into_iter().collect();
    const READ_BATCH: usize = 5_000;
    for chunk in trs_vec.chunks(READ_BATCH) {
        let mut uids = Vec::with_capacity(chunk.len());
        let mut tids = Vec::with_capacity(chunk.len());
        let mut pids = Vec::with_capacity(chunk.len());
        let mut unws = Vec::with_capacity(chunk.len());
        for &((uid, tid), (pid, unw)) in chunk {
            uids.push(uid);
            tids.push(tid);
            pids.push(pid);
            unws.push(unw);
        }
        sqlx::query(
            "INSERT INTO topic_read_state (user_id, topic_id, last_read_post_id, is_unwatched)
             SELECT uid, tid, pid, unw
             FROM UNNEST($1::bigint[], $2::bigint[], $3::bigint[], $4::bool[])
                  AS v(uid, tid, pid, unw)
             ON CONFLICT (user_id, topic_id) DO UPDATE SET
                last_read_post_id = GREATEST(topic_read_state.last_read_post_id, EXCLUDED.last_read_post_id),
                is_unwatched = EXCLUDED.is_unwatched",
        )
        .bind(&uids)
        .bind(&tids)
        .bind(&pids)
        .bind(&unws)
        .execute(pool)
        .await?;
    }

    let mut dedup_brs: HashMap<(i64, i64), i64> = HashMap::new();
    for brs in &dataset.board_read_states {
        if valid_users.contains(&brs.user_id) && valid_boards.contains(&brs.board_id) {
            let cutoff = brs.mark_read_cutoff_post_id.max(0);
            dedup_brs
                .entry((brs.user_id, brs.board_id))
                .and_modify(|best| *best = (*best).max(cutoff))
                .or_insert(cutoff);
        }
    }
    let brs_vec: Vec<((i64, i64), i64)> = dedup_brs.into_iter().collect();
    for chunk in brs_vec.chunks(READ_BATCH) {
        let mut uids = Vec::with_capacity(chunk.len());
        let mut bids = Vec::with_capacity(chunk.len());
        let mut cutoffs = Vec::with_capacity(chunk.len());
        for &((uid, bid), cutoff) in chunk {
            uids.push(uid);
            bids.push(bid);
            cutoffs.push(cutoff);
        }
        sqlx::query(
            "INSERT INTO board_read_state (user_id, board_id, mark_read_cutoff_post_id)
             SELECT uid, bid, cutoff
             FROM UNNEST($1::bigint[], $2::bigint[], $3::bigint[]) AS v(uid, bid, cutoff)
             ON CONFLICT (user_id, board_id) DO UPDATE SET
                mark_read_cutoff_post_id = GREATEST(board_read_state.mark_read_cutoff_post_id, EXCLUDED.mark_read_cutoff_post_id)",
        )
        .bind(&uids)
        .bind(&bids)
        .bind(&cutoffs)
        .execute(pool)
        .await?;
    }

    let bsubs: Vec<(i64, i64)> = dataset
        .board_subscriptions
        .iter()
        .filter(|bs| valid_users.contains(&bs.user_id) && valid_boards.contains(&bs.board_id))
        .map(|bs| (bs.user_id, bs.board_id))
        .collect();
    for chunk in bsubs.chunks(READ_BATCH) {
        let uids: Vec<i64> = chunk.iter().map(|&(u, _)| u).collect();
        let bids: Vec<i64> = chunk.iter().map(|&(_, b)| b).collect();
        sqlx::query(
            "INSERT INTO board_subscriptions (user_id, board_id)
             SELECT uid, bid FROM UNNEST($1::bigint[], $2::bigint[]) AS v(uid, bid)
             ON CONFLICT DO NOTHING",
        )
        .bind(&uids)
        .bind(&bids)
        .execute(pool)
        .await?;
    }

    let tsubs: Vec<(i64, i64)> = dataset
        .topic_subscriptions
        .iter()
        .filter(|ts| valid_users.contains(&ts.user_id) && valid_topics.contains(&ts.topic_id))
        .map(|ts| (ts.user_id, ts.topic_id))
        .collect();
    for chunk in tsubs.chunks(READ_BATCH) {
        let uids: Vec<i64> = chunk.iter().map(|&(u, _)| u).collect();
        let tids: Vec<i64> = chunk.iter().map(|&(_, t)| t).collect();
        sqlx::query(
            "INSERT INTO topic_subscriptions (user_id, topic_id)
             SELECT uid, tid FROM UNNEST($1::bigint[], $2::bigint[]) AS v(uid, tid)
             ON CONFLICT DO NOTHING",
        )
        .bind(&uids)
        .bind(&tids)
        .execute(pool)
        .await?;
    }

    for d in &dataset.drafts {
        if !valid_users.contains(&d.user_id) {
            continue;
        }
        let bid = d.board_id.filter(|id| valid_boards.contains(id));
        let tid = d.topic_id.filter(|id| valid_topics.contains(id));
        if let Some(topic_id) = tid {
            sqlx::query(
                "INSERT INTO user_drafts (user_id, board_id, topic_id, subject, body_raw, body_format, updated_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)
                 ON CONFLICT (user_id, topic_id) WHERE topic_id IS NOT NULL DO UPDATE SET
                    subject = EXCLUDED.subject, body_raw = EXCLUDED.body_raw, updated_at = EXCLUDED.updated_at",
            )
            .bind(d.user_id)
            .bind(bid)
            .bind(topic_id)
            .bind(&d.subject)
            .bind(&d.body_raw)
            .bind(body_format_str(d.body_format))
            .bind(d.updated_at)
            .execute(pool)
            .await?;
        } else if let Some(board_id) = bid {
            sqlx::query(
                "INSERT INTO user_drafts (user_id, board_id, topic_id, subject, body_raw, body_format, updated_at)
                 VALUES ($1, $2, NULL, $3, $4, $5, $6)
                 ON CONFLICT (user_id, board_id) WHERE topic_id IS NULL AND board_id IS NOT NULL DO UPDATE SET
                    subject = EXCLUDED.subject, body_raw = EXCLUDED.body_raw, updated_at = EXCLUDED.updated_at",
            )
            .bind(d.user_id)
            .bind(board_id)
            .bind(&d.subject)
            .bind(&d.body_raw)
            .bind(body_format_str(d.body_format))
            .bind(d.updated_at)
            .execute(pool)
            .await?;
        }
    }

    for r in &dataset.reports {
        let reporter = r.reporter_id.filter(|id| valid_users.contains(id));
        let bid = r.board_id.filter(|id| valid_boards.contains(id));
        sqlx::query(
            "INSERT INTO reports (id, target_type, target_id, board_id, reporter_id, reason, status, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             ON CONFLICT (id) DO UPDATE SET status = EXCLUDED.status",
        )
        .bind(r.id)
        .bind(&r.target_type)
        .bind(r.target_id)
        .bind(bid)
        .bind(reporter)
        .bind(&r.reason)
        .bind(&r.status)
        .bind(r.created_at)
        .execute(pool)
        .await?;
    }

    let valid_reports: HashSet<i64> = sqlx::query_scalar("SELECT id FROM reports")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();
    for rc in &dataset.report_comments {
        if valid_reports.contains(&rc.report_id) {
            let author = rc.author_id.filter(|id| valid_users.contains(id));
            sqlx::query(
                "INSERT INTO report_comments (id, report_id, author_id, body, created_at)
                 VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (id) DO NOTHING",
            )
            .bind(rc.id)
            .bind(rc.report_id)
            .bind(author)
            .bind(&rc.body)
            .bind(rc.created_at)
            .execute(pool)
            .await?;
        }
    }

    const AUDIT_BATCH: usize = 2_000;
    for chunk in dataset.audit_events.chunks(AUDIT_BATCH) {
        let mut actors = Vec::with_capacity(chunk.len());
        let mut actor_names = Vec::with_capacity(chunk.len());
        let mut actions = Vec::with_capacity(chunk.len());
        let mut ttypes = Vec::with_capacity(chunk.len());
        let mut tids = Vec::with_capacity(chunk.len());
        let mut ips: Vec<Option<IpNetwork>> = Vec::with_capacity(chunk.len());
        let mut metas = Vec::with_capacity(chunk.len());
        let mut createds = Vec::with_capacity(chunk.len());
        for ev in chunk {
            actors.push(ev.actor_id.filter(|id| valid_users.contains(id)));
            actor_names.push(ev.actor_name_snapshot.as_str());
            actions.push(ev.action.as_str());
            ttypes.push(ev.target_type.as_str());
            tids.push(ev.target_id);
            ips.push(ev.ip_addr.map(IpNetwork::from));
            metas.push(&ev.metadata);
            createds.push(ev.created_at);
        }
        sqlx::query(
            "INSERT INTO audit_log (
                actor_id, actor_name_snapshot, action, target_type, target_id, ip_addr, metadata, created_at
             )
             SELECT actor, aname, act, ttype, tid, ip, meta, created
             FROM UNNEST(
                $1::bigint[], $2::text[], $3::text[], $4::text[],
                $5::bigint[], $6::inet[], $7::jsonb[], $8::timestamptz[]
             ) AS v(actor, aname, act, ttype, tid, ip, meta, created)",
        )
        .bind(&actors)
        .bind(&actor_names)
        .bind(&actions)
        .bind(&ttypes)
        .bind(&tids)
        .bind(&ips)
        .bind(&metas)
        .bind(&createds)
        .execute(pool)
        .await?;
    }

    Ok(())
}

#[derive(Default)]
struct OptionalModCounts {
    reaction_types: usize,
    post_reactions: usize,
    bookmarks: usize,
    topic_ratings: usize,
    monthly_activity_peaks: usize,
}

async fn load_optional_mod_tables(
    pool: &PgPool,
    dataset: &ImportDataset,
) -> Result<OptionalModCounts, ImportError> {
    let mut counts = OptionalModCounts::default();
    if dataset.reaction_types.is_empty()
        && dataset.post_reactions.is_empty()
        && dataset.bookmarks.is_empty()
        && dataset.topic_ratings.is_empty()
        && dataset.topic_rating_summaries.is_empty()
        && dataset.monthly_activity_peaks.is_empty()
    {
        return Ok(counts);
    }

    let valid_users: HashSet<i64> = sqlx::query_scalar("SELECT id FROM users")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();
    let valid_posts: HashSet<i64> = sqlx::query_scalar("SELECT id FROM posts")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();
    let valid_topics: HashSet<i64> = sqlx::query_scalar("SELECT id FROM topics")
        .fetch_all(pool)
        .await?
        .into_iter()
        .collect();

    // 1. Post Reactions (`plg_reactions_types` + `plg_reactions_posts`)
    if !dataset.reaction_types.is_empty() || !dataset.post_reactions.is_empty() {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS plg_reactions_types (
                reaction_key TEXT PRIMARY KEY,
                emoji        TEXT NOT NULL,
                label        TEXT NOT NULL,
                sort_order   INTEGER NOT NULL DEFAULT 0,
                is_enabled   BOOLEAN NOT NULL DEFAULT TRUE
            )",
        )
        .execute(pool)
        .await?;
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS plg_reactions_posts (
                post_id      BIGINT NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
                user_id      BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                reaction_key TEXT NOT NULL REFERENCES plg_reactions_types(reaction_key) ON DELETE CASCADE,
                created_at   TIMESTAMPTZ NOT NULL DEFAULT NOW(),
                PRIMARY KEY (post_id, user_id, reaction_key)
            )",
        )
        .execute(pool)
        .await?;

        let mut valid_keys: HashSet<String> =
            sqlx::query_scalar("SELECT reaction_key FROM plg_reactions_types")
                .fetch_all(pool)
                .await?
                .into_iter()
                .collect();

        for rt in &dataset.reaction_types {
            let key = rt.reaction_key.trim();
            if key.is_empty() {
                continue;
            }
            sqlx::query(
                "INSERT INTO plg_reactions_types (reaction_key, emoji, label, sort_order, is_enabled)
                 VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (reaction_key) DO NOTHING",
            )
            .bind(key)
            .bind(&rt.emoji)
            .bind(&rt.label)
            .bind(rt.sort_order)
            .bind(rt.is_enabled)
            .execute(pool)
            .await?;
            valid_keys.insert(key.to_string());
            counts.reaction_types += 1;
        }

        const RX_BATCH: usize = 5_000;
        for chunk in dataset.post_reactions.chunks(RX_BATCH) {
            let mut post_ids = Vec::with_capacity(chunk.len());
            let mut user_ids = Vec::with_capacity(chunk.len());
            let mut keys = Vec::with_capacity(chunk.len());
            let mut createds = Vec::with_capacity(chunk.len());
            for pr in chunk {
                if valid_posts.contains(&pr.post_id)
                    && valid_users.contains(&pr.user_id)
                    && valid_keys.contains(&pr.reaction_key)
                {
                    post_ids.push(pr.post_id);
                    user_ids.push(pr.user_id);
                    keys.push(pr.reaction_key.as_str());
                    createds.push(pr.created_at);
                }
            }
            if post_ids.is_empty() {
                continue;
            }
            let res = sqlx::query(
                "INSERT INTO plg_reactions_posts (post_id, user_id, reaction_key, created_at)
                 SELECT pid, uid, rkey, ts
                 FROM UNNEST($1::bigint[], $2::bigint[], $3::text[], $4::timestamptz[])
                      AS v(pid, uid, rkey, ts)
                 ON CONFLICT (post_id, user_id, reaction_key) DO NOTHING",
            )
            .bind(&post_ids)
            .bind(&user_ids)
            .bind(&keys)
            .bind(&createds)
            .execute(pool)
            .await?;
            counts.post_reactions += usize::try_from(res.rows_affected()).unwrap_or(0);
        }
    }

    // 2. Message Bookmarks (`plg_bookmarks_items`)
    if !dataset.bookmarks.is_empty() {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS plg_bookmarks_items (
                user_id    BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                post_id    BIGINT NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
                note       TEXT NOT NULL DEFAULT '',
                created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
                PRIMARY KEY (user_id, post_id)
            )",
        )
        .execute(pool)
        .await?;
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_plg_bookmarks_user
             ON plg_bookmarks_items (user_id, created_at DESC)",
        )
        .execute(pool)
        .await?;

        const BM_BATCH: usize = 5_000;
        for chunk in dataset.bookmarks.chunks(BM_BATCH) {
            let mut user_ids = Vec::with_capacity(chunk.len());
            let mut post_ids = Vec::with_capacity(chunk.len());
            let mut notes = Vec::with_capacity(chunk.len());
            let mut createds = Vec::with_capacity(chunk.len());
            for bm in chunk {
                if valid_users.contains(&bm.user_id) && valid_posts.contains(&bm.post_id) {
                    user_ids.push(bm.user_id);
                    post_ids.push(bm.post_id);
                    notes.push(bm.note.as_str());
                    createds.push(bm.created_at);
                }
            }
            if user_ids.is_empty() {
                continue;
            }
            let res = sqlx::query(
                "INSERT INTO plg_bookmarks_items (user_id, post_id, note, created_at)
                 SELECT uid, pid, note, ts
                 FROM UNNEST($1::bigint[], $2::bigint[], $3::text[], $4::timestamptz[])
                      AS v(uid, pid, note, ts)
                 ON CONFLICT (user_id, post_id) DO NOTHING",
            )
            .bind(&user_ids)
            .bind(&post_ids)
            .bind(&notes)
            .bind(&createds)
            .execute(pool)
            .await?;
            counts.bookmarks += usize::try_from(res.rows_affected()).unwrap_or(0);
        }
    }

    // 3. Topic Ratings (`topic_ratings` + topic summaries + enable board toggle where ratings exist)
    if !dataset.topic_ratings.is_empty() || !dataset.topic_rating_summaries.is_empty() {
        let mut rated_topics: HashSet<i64> = HashSet::new();
        const TR_BATCH: usize = 5_000;
        for chunk in dataset.topic_ratings.chunks(TR_BATCH) {
            let mut topic_ids = Vec::with_capacity(chunk.len());
            let mut user_ids = Vec::with_capacity(chunk.len());
            let mut ratings = Vec::with_capacity(chunk.len());
            let mut createds = Vec::with_capacity(chunk.len());
            for tr in chunk {
                if valid_topics.contains(&tr.topic_id)
                    && valid_users.contains(&tr.user_id)
                    && (1..=5).contains(&tr.rating)
                {
                    topic_ids.push(tr.topic_id);
                    user_ids.push(tr.user_id);
                    ratings.push(tr.rating);
                    createds.push(tr.created_at);
                    rated_topics.insert(tr.topic_id);
                }
            }
            if topic_ids.is_empty() {
                continue;
            }
            let res = sqlx::query(
                "INSERT INTO topic_ratings (topic_id, user_id, rating, updated_at)
                 SELECT tid, uid, rate, ts
                 FROM UNNEST($1::bigint[], $2::bigint[], $3::smallint[], $4::timestamptz[])
                      AS v(tid, uid, rate, ts)
                 ON CONFLICT (topic_id, user_id) DO NOTHING",
            )
            .bind(&topic_ids)
            .bind(&user_ids)
            .bind(&ratings)
            .bind(&createds)
            .execute(pool)
            .await?;
            counts.topic_ratings += usize::try_from(res.rows_affected()).unwrap_or(0);
        }

        if !rated_topics.is_empty() {
            let tids: Vec<i64> = rated_topics.iter().copied().collect();
            sqlx::query(
                "WITH agg AS (
                    SELECT topic_id,
                           COALESCE(AVG(rating)::real, 0.0) AS avg_val,
                           COUNT(*)::int AS cnt
                    FROM topic_ratings
                    WHERE topic_id = ANY($1)
                    GROUP BY topic_id
                 )
                 UPDATE topics t
                 SET rating_avg = agg.avg_val, rating_count = agg.cnt
                 FROM agg
                 WHERE t.id = agg.topic_id",
            )
            .bind(&tids)
            .execute(pool)
            .await?;
        }

        for s in &dataset.topic_rating_summaries {
            if valid_topics.contains(&s.topic_id)
                && !rated_topics.contains(&s.topic_id)
                && s.rating_count > 0
            {
                let clamped_avg = s.rating_avg.clamp(1.0, 5.0);
                sqlx::query(
                    "UPDATE topics
                     SET rating_avg = $2, rating_count = $3
                     WHERE id = $1 AND rating_count = 0",
                )
                .bind(s.topic_id)
                .bind(clamped_avg)
                .bind(s.rating_count)
                .execute(pool)
                .await?;
                rated_topics.insert(s.topic_id);
                counts.topic_ratings += 1;
            }
        }

        if !rated_topics.is_empty() {
            let tids: Vec<i64> = rated_topics.into_iter().collect();
            sqlx::query(
                "UPDATE boards
                 SET enable_topic_ratings = TRUE
                 WHERE id IN (SELECT DISTINCT board_id FROM topics WHERE id = ANY($1))",
            )
            .bind(&tids)
            .execute(pool)
            .await?;
        }
    }

    // 4. Optional Historical Monthly Activity Peaks (`plg_activity_monthly`)
    if !dataset.monthly_activity_peaks.is_empty() {
        let valid_boards: HashSet<i64> = sqlx::query_scalar("SELECT id FROM boards")
            .fetch_all(pool)
            .await?
            .into_iter()
            .collect();
        for mp in &dataset.monthly_activity_peaks {
            let ym = mp.year_month.trim();
            if ym.len() != 7 || !ym.as_bytes().get(4).is_some_and(|&b| b == b'-') {
                continue;
            }
            if mp.board_id != 0 && !valid_boards.contains(&mp.board_id) {
                continue;
            }
            sqlx::query(
                "INSERT INTO plg_activity_monthly (
                    year_month, board_id, peak_members_online, avg_members_online, is_frozen
                 )
                 VALUES ($1, $2, $3, $4, FALSE)
                 ON CONFLICT (year_month, board_id) DO UPDATE SET
                    peak_members_online = GREATEST(plg_activity_monthly.peak_members_online, EXCLUDED.peak_members_online),
                    avg_members_online = GREATEST(plg_activity_monthly.avg_members_online, EXCLUDED.avg_members_online)",
            )
            .bind(ym)
            .bind(mp.board_id)
            .bind(mp.peak_members_online.max(0))
            .bind(mp.avg_members_online.max(0.0))
            .execute(pool)
            .await?;
            counts.monthly_activity_peaks += 1;
        }
    }

    Ok(counts)
}

pub async fn sync_identity_sequences(pool: &PgPool) -> Result<(), ImportError> {
    for table in IDENTITY_TABLES {
        let sql = format!(
            "SELECT setval(
                pg_get_serial_sequence('{table}', 'id'),
                GREATEST(COALESCE((SELECT MAX(id) FROM {table}), 1), 1),
                TRUE
            )"
        );
        sqlx::query(sqlx::AssertSqlSafe(sql)).execute(pool).await?;
    }
    Ok(())
}

async fn save_watermark(pool: &PgPool, wm: &ImportWatermark) -> Result<(), ImportError> {
    sqlx::query(
        "INSERT INTO settings (key, value) VALUES ('import.smf_watermark', $1)
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, updated_at = NOW()",
    )
    .bind(serde_json::to_value(wm).unwrap_or(serde_json::Value::Null))
    .execute(pool)
    .await?;
    Ok(())
}

fn read_payload_bytes(payload: Option<&AttachmentPayload>) -> Option<Vec<u8>> {
    match payload {
        None => None,
        Some(AttachmentPayload::Bytes(b)) => Some(b.clone()),
        Some(AttachmentPayload::FilePath(p)) => {
            if !p.is_file() {
                return None;
            }
            std::fs::read(p).ok()
        }
    }
}

fn detect_mime(filename: &str, hint: &str, data: &[u8]) -> String {
    if let Some(kind) = infer::get(data) {
        return kind.mime_type().to_string();
    }
    let clean_hint = hint.trim();
    if !clean_hint.is_empty() && clean_hint != "application/octet-stream" {
        return clean_hint.to_string();
    }
    let lower = filename.to_ascii_lowercase();
    if lower.ends_with(".txt") || lower.ends_with(".log") {
        "text/plain; charset=utf-8".to_string()
    } else if lower.ends_with(".svg") {
        "image/svg+xml".to_string()
    } else {
        "application/octet-stream".to_string()
    }
}

fn is_image_filename(filename: &str, hint: &str) -> bool {
    if hint.starts_with("image/") {
        return true;
    }
    let lower = filename.to_ascii_lowercase();
    lower.ends_with(".png")
        || lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || lower.ends_with(".gif")
        || lower.ends_with(".webp")
}

fn password_scheme_str(s: PasswordScheme) -> &'static str {
    match s {
        PasswordScheme::Argon2id => "argon2id",
        PasswordScheme::SmfBcrypt => "smf_bcrypt",
        PasswordScheme::SmfSha1 => "smf_sha1",
        PasswordScheme::Disabled => "disabled",
    }
}

fn account_status_str(s: AccountStatus) -> &'static str {
    match s {
        AccountStatus::PendingEmail => "pending_email",
        AccountStatus::PendingApproval => "pending_approval",
        AccountStatus::Active => "active",
        AccountStatus::Deactivated => "deactivated",
    }
}

fn body_format_str(f: BodyFormat) -> &'static str {
    match f {
        BodyFormat::Markdown => "markdown",
        BodyFormat::SmfBbcode => "smf_bbcode",
    }
}
