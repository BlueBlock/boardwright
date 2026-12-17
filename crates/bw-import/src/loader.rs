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
    pub polls: usize,
    pub poll_choices: usize,
    pub poll_votes: usize,
    pub pm_conversations: usize,
    pub pm_messages: usize,
    pub bans: usize,
    pub collisions: CollisionSummary,
    pub watermark: ImportWatermark,
}

pub async fn load_dataset(
    pool: &PgPool,
    blob_store: &dyn BlobStore,
    mut dataset: ImportDataset,
    opts: &ImportOptions,
) -> Result<ImportSummary, ImportError> {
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
    for att in &dataset.attachments {
        let has_payload = match &att.payload {
            Some(AttachmentPayload::FilePath(p)) => p.is_file(),
            Some(AttachmentPayload::Bytes(_)) => true,
            None => false,
        };
        if has_payload {
            present_attachments += 1;
            if let Some(pid) = att.post_id {
                let is_img = is_image_filename(&att.filename, &att.mime_hint);
                post_att_refs.entry(pid).or_default().insert(
                    att.id,
                    AttachmentRef {
                        id: att.id,
                        filename: att.filename.clone(),
                        is_image: is_img,
                        has_thumbnail: att.thumbnail_payload.is_some(),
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
        polls: dataset.polls.len(),
        poll_choices: dataset.poll_choices.len(),
        poll_votes: dataset.poll_votes.len(),
        pm_conversations: dataset.pm_conversations.len(),
        pm_messages: dataset.pm_messages.len(),
        bans: dataset.bans.len(),
        collisions,
        watermark: dataset.watermark.clone(),
    };

    if opts.dry_run {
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
    let (loaded_ok, loaded_missing) = load_attachments(pool, blob_store, &dataset).await?;
    summary.attachments_present = loaded_ok;
    summary.attachments_missing = loaded_missing;
    load_poll_votes(pool, &dataset).await?;
    load_smileys_and_custom_fields(pool, &dataset).await?;
    load_pms(pool, &dataset, &smiley_defs, &opts.base_path).await?;
    load_bans_read_state_and_mod(pool, &dataset).await?;

    let _ = ForumRepo::recalculate_all_counters(pool).await?;
    sync_identity_sequences(pool).await?;
    save_watermark(pool, &dataset.watermark).await?;

    Ok(summary)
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
) -> Result<(usize, usize), ImportError> {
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

    for att in &dataset.attachments {
        if !att.is_avatar && att.post_id.is_none_or(|pid| !valid_posts.contains(&pid)) {
            continue;
        }
        let Some(data) = read_payload_bytes(att.payload.as_ref())? else {
            missing_count += 1;
            continue;
        };

        let size_bytes = i64::try_from(data.len()).unwrap_or(0);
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

        let thumb_key = if let Some(t_bytes) = read_payload_bytes(att.thumbnail_payload.as_ref())? {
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

    Ok((ok_count, missing_count))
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

    for c in &dataset.pm_conversations {
        let creator = c.created_by.filter(|id| valid_users.contains(id));
        sqlx::query(
            "INSERT INTO pm_conversations (id, subject, created_by, created_at)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(c.id)
        .bind(&c.subject)
        .bind(creator)
        .bind(c.created_at)
        .execute(pool)
        .await?;
    }

    for p in &dataset.pm_participants {
        if valid_users.contains(&p.user_id) {
            sqlx::query(
                "INSERT INTO pm_participants (
                    conversation_id, user_id, joined_at_pm_id, last_read_pm_id, is_deleted
                 )
                 VALUES ($1, $2, 0, $3, $4)
                 ON CONFLICT (conversation_id, user_id) DO UPDATE SET
                    last_read_pm_id = GREATEST(pm_participants.last_read_pm_id, EXCLUDED.last_read_pm_id),
                    is_deleted = EXCLUDED.is_deleted",
            )
            .bind(p.conversation_id)
            .bind(p.user_id)
            .bind(p.last_read_pm_id)
            .bind(p.is_deleted)
            .execute(pool)
            .await?;
        }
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

    for (m, html) in dataset.pm_messages.iter().zip(rendered_pms.iter()) {
        let sender = m.sender_id.filter(|id| valid_users.contains(id));
        sqlx::query(
            "INSERT INTO pm_messages (
                id, conversation_id, sender_id, sender_name_snapshot,
                body_raw, body_format, body_html_cache, render_version, ip_addr, created_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, 1, $8, $9)
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(m.id)
        .bind(m.conversation_id)
        .bind(sender)
        .bind(&m.sender_name_snapshot)
        .bind(&m.body_raw)
        .bind(body_format_str(m.body_format))
        .bind(html)
        .bind(m.ip_addr.map(IpNetwork::from))
        .bind(m.created_at)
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

    for trs in &dataset.topic_read_states {
        if valid_users.contains(&trs.user_id) && valid_topics.contains(&trs.topic_id) {
            sqlx::query(
                "INSERT INTO topic_read_state (user_id, topic_id, last_read_post_id, is_unwatched)
                 VALUES ($1, $2, $3, $4)
                 ON CONFLICT (user_id, topic_id) DO UPDATE SET
                    last_read_post_id = GREATEST(topic_read_state.last_read_post_id, EXCLUDED.last_read_post_id),
                    is_unwatched = EXCLUDED.is_unwatched",
            )
            .bind(trs.user_id)
            .bind(trs.topic_id)
            .bind(trs.last_read_post_id.max(0))
            .bind(trs.is_unwatched)
            .execute(pool)
            .await?;
        }
    }

    for brs in &dataset.board_read_states {
        if valid_users.contains(&brs.user_id) && valid_boards.contains(&brs.board_id) {
            sqlx::query(
                "INSERT INTO board_read_state (user_id, board_id, mark_read_cutoff_post_id)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (user_id, board_id) DO UPDATE SET
                    mark_read_cutoff_post_id = GREATEST(board_read_state.mark_read_cutoff_post_id, EXCLUDED.mark_read_cutoff_post_id)",
            )
            .bind(brs.user_id)
            .bind(brs.board_id)
            .bind(brs.mark_read_cutoff_post_id.max(0))
            .execute(pool)
            .await?;
        }
    }

    for bs in &dataset.board_subscriptions {
        if valid_users.contains(&bs.user_id) && valid_boards.contains(&bs.board_id) {
            sqlx::query(
                "INSERT INTO board_subscriptions (user_id, board_id)
                 VALUES ($1, $2) ON CONFLICT DO NOTHING",
            )
            .bind(bs.user_id)
            .bind(bs.board_id)
            .execute(pool)
            .await?;
        }
    }

    for ts in &dataset.topic_subscriptions {
        if valid_users.contains(&ts.user_id) && valid_topics.contains(&ts.topic_id) {
            sqlx::query(
                "INSERT INTO topic_subscriptions (user_id, topic_id)
                 VALUES ($1, $2) ON CONFLICT DO NOTHING",
            )
            .bind(ts.user_id)
            .bind(ts.topic_id)
            .execute(pool)
            .await?;
        }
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

    for ev in &dataset.audit_events {
        let actor = ev.actor_id.filter(|id| valid_users.contains(id));
        sqlx::query(
            "INSERT INTO audit_log (
                actor_id, actor_name_snapshot, action, target_type, target_id, ip_addr, metadata, created_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(actor)
        .bind(&ev.actor_name_snapshot)
        .bind(&ev.action)
        .bind(&ev.target_type)
        .bind(ev.target_id)
        .bind(ev.ip_addr.map(IpNetwork::from))
        .bind(&ev.metadata)
        .bind(ev.created_at)
        .execute(pool)
        .await?;
    }

    Ok(())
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

fn read_payload_bytes(payload: Option<&AttachmentPayload>) -> Result<Option<Vec<u8>>, ImportError> {
    match payload {
        None => Ok(None),
        Some(AttachmentPayload::Bytes(b)) => Ok(Some(b.clone())),
        Some(AttachmentPayload::FilePath(p)) => {
            if !p.is_file() {
                return Ok(None);
            }
            Ok(Some(std::fs::read(p)?))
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
