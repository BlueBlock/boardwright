//! Full SMF 2.0 & 2.1 MySQL reader + end-to-end PostgreSQL importer orchestrator (`import smf`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

use bw_core::blob::BlobStore;
use bw_core::rbac::BOARD_MODERATOR_BUNDLE;
use bw_core::types::{AccountStatus, BodyFormat};
use bw_import::ir::{
    AttachmentPayload, ImportAttachment, ImportAuditEvent, ImportBan, ImportBanRule, ImportBoard,
    ImportBoardModerator, ImportBoardModeratorGroup, ImportBoardPermission, ImportBoardReadState,
    ImportBoardSubscription, ImportBookmark, ImportCategory, ImportCustomField,
    ImportCustomFieldValue, ImportDataset, ImportDraft, ImportGlobalPermission, ImportGroup,
    ImportMergedTopicRedirect, ImportMonthlyActivityPeak, ImportPermissionProfile, ImportPoll,
    ImportPollChoice, ImportPollVote, ImportPost, ImportPostReaction, ImportReactionType,
    ImportReport, ImportReportComment, ImportSettings, ImportSmiley, ImportTopic,
    ImportTopicRating, ImportTopicRatingSummary, ImportTopicReadState, ImportTopicSubscription,
    ImportUser, ImportWatermark,
};
use bw_import::loader::{ImportOptions, ImportSummary, load_dataset};
use bw_import::verify::{ExpectedCounts, ParityReport, verify_import};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{MySqlPool, PgPool, Row};

use crate::SmfError;
use crate::pm::{RawSmfPm, RawSmfPmLabel, RawSmfPmLabeledMsg, RawSmfPmRecipient, split_smf_pms};
use crate::schema::{SmfSchemaInfo, connect_read_only_mysql, introspect_schema};
use crate::util::{
    classify_password_hash, decode_smf_entities, parse_attachment_upload_dirs, parse_smf_ip,
    resolve_attachment_path, resolve_custom_avatar_path, slugify, to_bw_password_scheme,
};

#[derive(Debug, Clone)]
pub struct ImportSmfConfig {
    pub mysql_url: String,
    pub prefix: String,
    pub attachments_dir_overrides: Vec<(Option<i32>, PathBuf)>,
    pub custom_avatar_dir_override: Option<PathBuf>,
    pub dry_run: bool,
    pub delta: bool,
    pub users_only: bool,
    pub activity_peaks_table: Option<String>,
    pub totp_key: Option<[u8; 32]>,
    pub ts_config: String,
    pub base_path: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SmfImportResult {
    pub summary: ImportSummary,
    pub parity: Option<ParityReport>,
}

pub async fn import_smf(
    cfg: &ImportSmfConfig,
    pg_pool: &PgPool,
    blob_store: &dyn BlobStore,
) -> Result<SmfImportResult, SmfError> {
    let mysql_pool = connect_read_only_mysql(&cfg.mysql_url).await?;
    let schema = introspect_schema(&mysql_pool, &cfg.prefix).await?;

    let prev_watermark = if cfg.delta {
        load_pg_watermark(pg_pool).await?
    } else {
        ImportWatermark::default()
    };

    let (next_pm_conv_id, next_pm_msg_id) = if cfg.delta {
        let max_c: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(id), 0) FROM pm_conversations")
            .fetch_one(pg_pool)
            .await
            .unwrap_or(0);
        let max_m: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(id), 0) FROM pm_messages")
            .fetch_one(pg_pool)
            .await
            .unwrap_or(0);
        (max_c + 1, max_m + 1)
    } else {
        (1, 1)
    };

    let dataset = read_smf_dataset(
        &mysql_pool,
        &schema,
        cfg,
        &prev_watermark,
        next_pm_conv_id,
        next_pm_msg_id,
    )
    .await?;
    mysql_pool.close().await;

    let opts = ImportOptions {
        dry_run: cfg.dry_run,
        delta: cfg.delta,
        totp_key: cfg.totp_key,
        ts_config: cfg.ts_config.clone(),
        base_path: cfg.base_path.clone(),
    };
    let summary = load_dataset(pg_pool, blob_store, dataset, &opts)
        .await
        .map_err(SmfError::Import)?;

    let parity = if cfg.dry_run {
        None
    } else {
        let expected = if cfg.delta {
            None
        } else {
            Some(ExpectedCounts {
                categories: summary.categories as i64,
                boards: summary.boards as i64,
                users: summary.users as i64,
                topics: summary.topics as i64,
                posts: summary.posts as i64,
                attachments: summary.attachments_present as i64,
                polls: summary.polls as i64,
                poll_choices: summary.poll_choices as i64,
                pm_messages: summary.pm_messages as i64,
            })
        };
        let report = verify_import(pg_pool, blob_store, expected.as_ref(), 10_000)
            .await
            .map_err(SmfError::Import)?;
        Some(report)
    };

    Ok(SmfImportResult { summary, parity })
}

async fn load_pg_watermark(pg_pool: &PgPool) -> Result<ImportWatermark, SmfError> {
    let val: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT value FROM settings WHERE key = 'import.smf_watermark'")
            .fetch_optional(pg_pool)
            .await
            .map_err(|e| SmfError::Import(bw_import::ImportError::Sqlx(e)))?;
    Ok(val
        .and_then(|v| serde_json::from_value::<ImportWatermark>(v).ok())
        .unwrap_or_default())
}

async fn read_smf_dataset(
    pool: &MySqlPool,
    schema: &SmfSchemaInfo,
    cfg: &ImportSmfConfig,
    prev_wm: &ImportWatermark,
    next_pm_conv_id: i64,
    next_pm_msg_id: i64,
) -> Result<ImportDataset, SmfError> {
    let mut ds = ImportDataset {
        settings: ImportSettings {
            site_name: schema.site_name.clone(),
            allow_guest_access: Some(schema.allow_guest_access),
            recycle_board_id: if !cfg.users_only && schema.recycle_enable {
                schema.recycle_board_id
            } else {
                None
            },
        },
        watermark: prev_wm.clone(),
        ..Default::default()
    };

    if cfg.users_only {
        read_groups(pool, schema, &mut ds).await?;
        read_users(pool, schema, prev_wm.max_user_id, &mut ds).await?;
        read_global_permissions(pool, schema, &mut ds).await?;
        read_attachments(pool, schema, cfg, prev_wm.max_attach_id, &mut ds).await?;
        read_bans(pool, schema, &mut ds).await?;
        return Ok(ds);
    }

    read_categories(pool, schema, &mut ds).await?;
    read_groups(pool, schema, &mut ds).await?;
    read_users(pool, schema, prev_wm.max_user_id, &mut ds).await?;
    read_boards_and_permissions(pool, schema, &mut ds).await?;
    read_polls(pool, schema, &mut ds).await?;
    read_topics(pool, schema, prev_wm.max_topic_id, &mut ds).await?;
    read_posts(
        pool,
        schema,
        cfg.delta,
        prev_wm.max_post_id,
        prev_wm.max_edited_at,
        &mut ds,
    )
    .await?;
    read_attachments(pool, schema, cfg, prev_wm.max_attach_id, &mut ds).await?;
    read_smileys(pool, schema, &mut ds).await?;
    read_pms(
        pool,
        schema,
        prev_wm.max_pm_id,
        next_pm_conv_id,
        next_pm_msg_id,
        &mut ds,
    )
    .await?;
    read_bans_read_state_mod(pool, schema, &mut ds).await?;
    read_optional_mod_tables(pool, schema, cfg, &mut ds).await?;

    Ok(ds)
}

async fn read_categories(
    pool: &MySqlPool,
    schema: &SmfSchemaInfo,
    ds: &mut ImportDataset,
) -> Result<(), SmfError> {
    let tbl = schema.tbl("categories");
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT CAST(id_cat AS SIGNED) AS id_cat, name, CAST(cat_order AS SIGNED) AS cat_order
         FROM `{tbl}` ORDER BY cat_order ASC, id_cat ASC"
    )))
    .fetch_all(pool)
    .await?;
    for r in rows {
        let id: i64 = r.try_get("id_cat")?;
        let raw_name: String = r.try_get("name")?;
        let name = decode_smf_entities(&raw_name);
        let order: i64 = r.try_get("cat_order")?;
        ds.categories.push(ImportCategory {
            id,
            slug: slugify(&name),
            name,
            sort_order: i32::try_from(order).unwrap_or(0),
        });
    }
    Ok(())
}

async fn read_groups(
    pool: &MySqlPool,
    schema: &SmfSchemaInfo,
    ds: &mut ImportDataset,
) -> Result<(), SmfError> {
    if !schema.has_prefixed_table("membergroups") {
        return Ok(());
    }
    let tbl = schema.tbl("membergroups");
    let tfa_col = if schema.has_tfa_required {
        "CAST(tfa_required AS SIGNED) AS tfa_required"
    } else {
        "0 AS tfa_required"
    };
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT CAST(id_group AS SIGNED) AS id_group, group_name, description, online_color,
                CAST(min_posts AS SIGNED) AS min_posts, {tfa_col}
         FROM `{tbl}` ORDER BY id_group ASC"
    )))
    .fetch_all(pool)
    .await?;

    for r in rows {
        let id: i64 = r.try_get("id_group")?;
        let name = decode_smf_entities(&r.try_get::<String, _>("group_name")?);
        let description = decode_smf_entities(&r.try_get::<String, _>("description")?);
        let color_raw: String = r.try_get("online_color")?;
        let min_posts_raw: i64 = r.try_get("min_posts")?;
        let tfa_req: i64 = r.try_get("tfa_required")?;

        ds.groups.push(ImportGroup {
            id,
            name,
            description,
            badge_color: (!color_raw.trim().is_empty()).then(|| color_raw.trim().to_string()),
            min_posts: (min_posts_raw >= 0).then(|| i32::try_from(min_posts_raw).unwrap_or(0)),
            is_staff: id == 1 || id == 2,
            is_admin: id == 1,
            require_2fa: tfa_req != 0,
            sort_order: match id {
                1 => 100,
                2 => 90,
                _ => 10,
            },
        });
    }
    Ok(())
}

async fn read_users(
    pool: &MySqlPool,
    schema: &SmfSchemaInfo,
    min_id_exclusive: i64,
    ds: &mut ImportDataset,
) -> Result<(), SmfError> {
    let tbl = schema.tbl("members");
    let tfa_col = if schema.has_tfa_secret {
        "COALESCE(tfa_secret, '') AS tfa_secret"
    } else {
        "'' AS tfa_secret"
    };
    let sql = format!(
        "SELECT CAST(id_member AS SIGNED) AS id_member, member_name, real_name, email_address, passwd,
                CAST(is_activated AS SIGNED) AS is_activated, CAST(id_group AS SIGNED) AS id_group,
                additional_groups, CAST(posts AS SIGNED) AS posts, usertitle, signature, avatar,
                CAST(date_registered AS SIGNED) AS date_registered,
                CAST(last_login AS SIGNED) AS last_login,
                {tfa_col}
         FROM `{tbl}`
         WHERE id_member > ?
         ORDER BY id_member ASC
         LIMIT 5000"
    );

    let mut cursor = min_id_exclusive;
    loop {
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .bind(cursor)
            .fetch_all(pool)
            .await?;
        if rows.is_empty() {
            break;
        }
        for r in rows {
            let id: i64 = r.try_get("id_member")?;
            cursor = id;
            ds.watermark.max_user_id = ds.watermark.max_user_id.max(id);

            let username: String = r.try_get("member_name")?;
            let real_raw: String = r.try_get("real_name")?;
            let decoded_real = decode_smf_entities(&real_raw);
            let display_name = if decoded_real.trim().is_empty() {
                username.clone()
            } else {
                decoded_real
            };
            let email: String = r.try_get("email_address")?;
            let passwd: String = r.try_get("passwd")?;
            let classified = classify_password_hash(&passwd);
            let scheme = to_bw_password_scheme(classified);
            let is_act: i64 = r.try_get("is_activated")?;
            let status = match is_act.abs() % 10 {
                1 => AccountStatus::Active,
                0 => AccountStatus::PendingEmail,
                3..=5 => AccountStatus::PendingApproval,
                _ => AccountStatus::Deactivated,
            };

            let id_group: i64 = r.try_get("id_group")?;
            let add_raw: String = r.try_get("additional_groups")?;
            let additional_group_ids: Vec<i64> = add_raw
                .split(',')
                .filter_map(|s| s.trim().parse::<i64>().ok())
                .filter(|&g| g > 0)
                .collect();

            let posts: i64 = r.try_get("posts")?;
            let usertitle = decode_smf_entities(&r.try_get::<String, _>("usertitle")?);
            let signature_raw: String = r.try_get("signature")?;
            let avatar_raw: String = r.try_get("avatar")?;
            let avatar_url = if avatar_raw.trim().starts_with("http://")
                || avatar_raw.trim().starts_with("https://")
            {
                Some(avatar_raw.trim().to_string())
            } else {
                None
            };

            let reg_ts: i64 = r.try_get("date_registered")?;
            let last_ts: i64 = r.try_get("last_login")?;
            let tfa_str: String = r.try_get("tfa_secret")?;
            let totp_secret_raw = decode_base32_opt(&tfa_str);

            ds.users.push(ImportUser {
                id,
                username,
                display_name,
                email,
                password_hash: passwd,
                password_scheme: scheme,
                status,
                primary_group_id: id_group,
                additional_group_ids,
                post_count: i32::try_from(posts.max(0)).unwrap_or(0),
                custom_title: usertitle,
                signature_raw,
                signature_format: BodyFormat::SmfBbcode,
                avatar_url,
                totp_secret_raw,
                last_login_at: (last_ts > 0)
                    .then(|| DateTime::<Utc>::from_timestamp(last_ts, 0))
                    .flatten(),
                created_at: DateTime::<Utc>::from_timestamp(reg_ts.max(0), 0)
                    .unwrap_or_else(Utc::now),
            });
        }
    }
    Ok(())
}

async fn read_global_permissions(
    pool: &MySqlPool,
    schema: &SmfSchemaInfo,
    ds: &mut ImportDataset,
) -> Result<(), SmfError> {
    if schema.has_prefixed_table("permissions") {
        let perm_tbl = schema.tbl("permissions");
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT CAST(id_group AS SIGNED) AS id_group, permission, CAST(add_deny AS SIGNED) AS add_deny
             FROM `{perm_tbl}`"
        )))
        .fetch_all(pool)
        .await?;
        for r in rows {
            let gid: i64 = r.try_get("id_group")?;
            let perm: String = r.try_get("permission")?;
            let allow = r.try_get::<i64, _>("add_deny")? != 0;
            for key in map_smf_global_perm(&perm) {
                ds.global_permissions.push(ImportGlobalPermission {
                    group_id: gid,
                    permission_key: key.to_string(),
                    allow,
                });
            }
        }
    }
    Ok(())
}

async fn read_boards_and_permissions(
    pool: &MySqlPool,
    schema: &SmfSchemaInfo,
    ds: &mut ImportDataset,
) -> Result<(), SmfError> {
    if schema.has_prefixed_table("permission_profiles") {
        let prof_tbl = schema.tbl("permission_profiles");
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT CAST(id_profile AS SIGNED) AS id_profile, profile_name
             FROM `{prof_tbl}` ORDER BY id_profile ASC"
        )))
        .fetch_all(pool)
        .await?;
        for r in rows {
            let id: i64 = r.try_get("id_profile")?;
            let name = decode_smf_entities(&r.try_get::<String, _>("profile_name")?);
            ds.permission_profiles.push(ImportPermissionProfile {
                id,
                name,
                is_system: id == 1,
            });
        }
    }

    read_global_permissions(pool, schema, ds).await?;

    let mut base_profile_perms: HashMap<i64, Vec<(i64, String, bool)>> = HashMap::new();
    if schema.has_prefixed_table("board_permissions") {
        let bp_tbl = schema.tbl("board_permissions");
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT CAST(id_profile AS SIGNED) AS id_profile, CAST(id_group AS SIGNED) AS id_group,
                    permission, CAST(add_deny AS SIGNED) AS add_deny
             FROM `{bp_tbl}`"
        )))
        .fetch_all(pool)
        .await?;
        for r in rows {
            let pid: i64 = r.try_get("id_profile")?;
            let gid: i64 = r.try_get("id_group")?;
            let perm: String = r.try_get("permission")?;
            let allow = r.try_get::<i64, _>("add_deny")? != 0;
            for key in map_smf_board_perm(&perm) {
                base_profile_perms
                    .entry(pid)
                    .or_default()
                    .push((gid, key.to_string(), allow));
            }
        }
    }

    // View permissions: SMF 2.1 `board_permissions_view` (keyed by `id_board`) or SMF 2.0 `boards.member_groups` CSVs
    let mut board_view_rules: HashMap<i64, Vec<(i64, bool)>> = HashMap::new();
    if schema.has_board_permissions_view {
        let bpv_tbl = schema.tbl("board_permissions_view");
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT CAST(id_board AS SIGNED) AS id_board, CAST(id_group AS SIGNED) AS id_group,
                    CAST(deny AS SIGNED) AS deny
             FROM `{bpv_tbl}`"
        )))
        .fetch_all(pool)
        .await?;
        for r in rows {
            let bid: i64 = r.try_get("id_board")?;
            let gid: i64 = r.try_get("id_group")?;
            let deny = r.try_get::<i64, _>("deny")? != 0;
            board_view_rules.entry(bid).or_default().push((gid, !deny));
        }
    }

    let board_tbl = schema.tbl("boards");
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT CAST(id_board AS SIGNED) AS id_board, CAST(id_cat AS SIGNED) AS id_cat,
                CAST(id_parent AS SIGNED) AS id_parent, CAST(id_profile AS SIGNED) AS id_profile,
                name, description, CAST(board_order AS SIGNED) AS board_order,
                CAST(count_posts AS SIGNED) AS count_posts, redirect,
                member_groups, COALESCE(deny_member_groups, '') AS deny_member_groups
         FROM `{board_tbl}` ORDER BY board_order ASC, id_board ASC"
    )))
    .fetch_all(pool)
    .await?;

    let mut max_profile_id: i64 = ds
        .permission_profiles
        .iter()
        .map(|p| p.id)
        .max()
        .unwrap_or(1)
        .max(1);
    let mut view_profile_cache: HashMap<(i64, BTreeMap<i64, bool>), i64> = HashMap::new();

    for r in rows {
        let id: i64 = r.try_get("id_board")?;
        let cat_id: i64 = r.try_get("id_cat")?;
        let parent_raw: i64 = r.try_get("id_parent")?;
        let smf_pid: i64 = r.try_get("id_profile")?;
        let name = decode_smf_entities(&r.try_get::<String, _>("name")?);
        let desc = decode_smf_entities(&r.try_get::<String, _>("description")?);
        let order: i64 = r.try_get("board_order")?;
        // CRITICAL SMF Inversion: 0 means count posts, 1 means do not count posts!
        let smf_count_posts: i64 = r.try_get("count_posts")?;
        let count_posts = smf_count_posts == 0;
        let redirect_raw: String = r.try_get("redirect")?;
        let redirect_url =
            (!redirect_raw.trim().is_empty()).then(|| redirect_raw.trim().to_string());

        let member_groups_csv: String = r.try_get("member_groups")?;
        let deny_groups_csv: String = r.try_get("deny_member_groups")?;

        let mut view_map: BTreeMap<i64, bool> = BTreeMap::new();
        if let Some(rules) = board_view_rules.get(&id) {
            for &(gid, allow) in rules {
                // Deny wins if both allow and deny rows exist for the same group.
                view_map
                    .entry(gid)
                    .and_modify(|existing| *existing = *existing && allow)
                    .or_insert(allow);
            }
        } else {
            for part in member_groups_csv.split(',') {
                if let Ok(gid) = part.trim().parse::<i64>() {
                    view_map.insert(gid, true);
                }
            }
            for part in deny_groups_csv.split(',') {
                if let Ok(gid) = part.trim().parse::<i64>() {
                    view_map.insert(gid, false);
                }
            }
        }

        let final_profile_id =
            if let Some(&cached_pid) = view_profile_cache.get(&(smf_pid, view_map.clone())) {
                cached_pid
            } else {
                let assigned_pid = if view_profile_cache.keys().all(|(p, _)| *p != smf_pid) {
                    smf_pid.max(1)
                } else {
                    max_profile_id += 1;
                    ds.permission_profiles.push(ImportPermissionProfile {
                        id: max_profile_id,
                        name: format!("Imported Profile {} ({})", smf_pid, name),
                        is_system: false,
                    });
                    max_profile_id
                };
                view_profile_cache.insert((smf_pid, view_map.clone()), assigned_pid);
                if let Some(perms) = base_profile_perms.get(&smf_pid) {
                    for (gid, key, allow) in perms {
                        ds.board_permissions.push(ImportBoardPermission {
                            profile_id: assigned_pid,
                            group_id: *gid,
                            permission_key: key.clone(),
                            allow: *allow,
                        });
                    }
                }
                for (gid, allow) in view_map {
                    ds.board_permissions.push(ImportBoardPermission {
                        profile_id: assigned_pid,
                        group_id: gid,
                        permission_key: "board.view".to_string(),
                        allow,
                    });
                }
                assigned_pid
            };

        ds.boards.push(ImportBoard {
            id,
            category_id: cat_id,
            parent_board_id: (parent_raw > 0).then_some(parent_raw),
            permission_profile_id: final_profile_id,
            slug: slugify(&name),
            name,
            description: desc,
            sort_order: i32::try_from(order).unwrap_or(0),
            count_posts,
            is_recycle_bin: schema.recycle_enable && schema.recycle_board_id == Some(id),
            redirect_url,
        });
    }

    if schema.has_prefixed_table("moderators") {
        let mod_tbl = schema.tbl("moderators");
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT CAST(id_board AS SIGNED) AS id_board, CAST(id_member AS SIGNED) AS id_member
             FROM `{mod_tbl}`"
        )))
        .fetch_all(pool)
        .await?;
        for r in rows {
            ds.board_moderators.push(ImportBoardModerator {
                board_id: r.try_get("id_board")?,
                user_id: r.try_get("id_member")?,
            });
        }
    }

    if schema.has_prefixed_table("moderator_groups") {
        let mg_tbl = schema.tbl("moderator_groups");
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT CAST(id_board AS SIGNED) AS id_board, CAST(id_group AS SIGNED) AS id_group
             FROM `{mg_tbl}`"
        )))
        .fetch_all(pool)
        .await?;
        for r in rows {
            ds.board_moderator_groups.push(ImportBoardModeratorGroup {
                board_id: r.try_get("id_board")?,
                group_id: r.try_get("id_group")?,
            });
        }
    }

    Ok(())
}

async fn read_polls(
    pool: &MySqlPool,
    schema: &SmfSchemaInfo,
    ds: &mut ImportDataset,
) -> Result<(), SmfError> {
    if !schema.has_prefixed_table("polls") {
        return Ok(());
    }
    let polls_tbl = schema.tbl("polls");
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT CAST(id_poll AS SIGNED) AS id_poll, question, CAST(voting_locked AS SIGNED) AS voting_locked,
                CAST(max_votes AS SIGNED) AS max_votes, CAST(expire_time AS SIGNED) AS expire_time,
                CAST(hide_results AS SIGNED) AS hide_results, CAST(change_vote AS SIGNED) AS change_vote,
                CAST(guest_vote AS SIGNED) AS guest_vote, CAST(id_member AS SIGNED) AS id_member
         FROM `{polls_tbl}` ORDER BY id_poll ASC"
    )))
    .fetch_all(pool)
    .await?;

    for r in rows {
        let id: i64 = r.try_get("id_poll")?;
        let question = decode_smf_entities(&r.try_get::<String, _>("question")?);
        let locked = r.try_get::<i64, _>("voting_locked")? != 0;
        let max_votes = i16::try_from(r.try_get::<i64, _>("max_votes")?.max(1)).unwrap_or(1);
        let expire_ts: i64 = r.try_get("expire_time")?;
        let hide_mode = match r.try_get::<i64, _>("hide_results")? {
            1 => "after_vote",
            2 => "after_expiry",
            _ => "always_visible",
        }
        .to_string();
        let change_vote = r.try_get::<i64, _>("change_vote")? != 0;
        let guest_vote = r.try_get::<i64, _>("guest_vote")? != 0;
        let author_raw: i64 = r.try_get("id_member")?;

        ds.polls.push(ImportPoll {
            id,
            question,
            author_id: (author_raw > 0).then_some(author_raw),
            max_votes,
            change_vote,
            hide_results_mode: hide_mode,
            guest_vote,
            is_locked: locked,
            expires_at: (expire_ts > 0)
                .then(|| DateTime::<Utc>::from_timestamp(expire_ts, 0))
                .flatten(),
        });
    }

    if schema.has_prefixed_table("poll_choices") {
        let ch_tbl = schema.tbl("poll_choices");
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT CAST(id_poll AS SIGNED) AS id_poll, CAST(id_choice AS SIGNED) AS id_choice, label
             FROM `{ch_tbl}` ORDER BY id_poll ASC, id_choice ASC"
        )))
        .fetch_all(pool)
        .await?;
        for r in rows {
            let pid: i64 = r.try_get("id_poll")?;
            let idx = i32::try_from(r.try_get::<i64, _>("id_choice")?).unwrap_or(0);
            let label = decode_smf_entities(&r.try_get::<String, _>("label")?);
            ds.poll_choices.push(ImportPollChoice {
                poll_id: pid,
                source_choice_index: idx,
                label,
                sort_order: idx,
            });
        }
    }

    if schema.has_prefixed_table("log_polls") {
        let lp_tbl = schema.tbl("log_polls");
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT CAST(id_poll AS SIGNED) AS id_poll, CAST(id_member AS SIGNED) AS id_member,
                    CAST(id_choice AS SIGNED) AS id_choice
             FROM `{lp_tbl}` WHERE id_member > 0"
        )))
        .fetch_all(pool)
        .await?;
        for r in rows {
            ds.poll_votes.push(ImportPollVote {
                poll_id: r.try_get("id_poll")?,
                source_choice_index: i32::try_from(r.try_get::<i64, _>("id_choice")?).unwrap_or(0),
                user_id: r.try_get("id_member")?,
            });
        }
    }

    Ok(())
}

async fn read_topics(
    pool: &MySqlPool,
    schema: &SmfSchemaInfo,
    min_id_exclusive: i64,
    ds: &mut ImportDataset,
) -> Result<(), SmfError> {
    let t_tbl = schema.tbl("topics");
    let m_tbl = schema.tbl("messages");
    let sql = format!(
        "SELECT CAST(t.id_topic AS SIGNED) AS id_topic, CAST(t.id_board AS SIGNED) AS id_board,
                CAST(t.id_member_started AS SIGNED) AS id_member_started,
                CAST(t.is_sticky AS SIGNED) AS is_sticky, CAST(t.locked AS SIGNED) AS locked,
                CAST(t.approved AS SIGNED) AS approved, CAST(t.num_views AS SIGNED) AS num_views,
                CAST(t.id_poll AS SIGNED) AS id_poll, CAST(t.id_redirect_topic AS SIGNED) AS id_redirect_topic,
                COALESCE(m.subject, '') AS op_subject,
                COALESCE(m.poster_name, 'Guest') AS op_author_name,
                CAST(COALESCE(m.poster_time, 0) AS SIGNED) AS op_time
         FROM `{t_tbl}` t
         LEFT JOIN `{m_tbl}` m ON m.id_msg = t.id_first_msg
         WHERE t.id_topic > ?
         ORDER BY t.id_topic ASC
         LIMIT 5000"
    );

    let mut cursor = min_id_exclusive;
    loop {
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .bind(cursor)
            .fetch_all(pool)
            .await?;
        if rows.is_empty() {
            break;
        }
        for r in rows {
            let id: i64 = r.try_get("id_topic")?;
            cursor = id;
            ds.watermark.max_topic_id = ds.watermark.max_topic_id.max(id);

            let redir: i64 = r.try_get("id_redirect_topic")?;
            if redir > 0 {
                ds.merged_topic_redirects.push(ImportMergedTopicRedirect {
                    legacy_topic_id: id,
                    target_topic_id: redir,
                });
                continue;
            }

            let title_raw: String = r.try_get("op_subject")?;
            let title = {
                let d = decode_smf_entities(&title_raw);
                if d.trim().is_empty() {
                    format!("Topic #{id}")
                } else {
                    d
                }
            };
            let author_raw: i64 = r.try_get("id_member_started")?;
            let poll_raw: i64 = r.try_get("id_poll")?;
            let op_time: i64 = r.try_get("op_time")?;

            ds.topics.push(ImportTopic {
                id,
                board_id: r.try_get("id_board")?,
                author_id: (author_raw > 0).then_some(author_raw),
                author_name_snapshot: decode_smf_entities(
                    &r.try_get::<String, _>("op_author_name")?,
                ),
                slug: slugify(&title),
                title,
                is_sticky: r.try_get::<i64, _>("is_sticky")? != 0,
                is_locked: r.try_get::<i64, _>("locked")? != 0,
                is_approved: r.try_get::<i64, _>("approved")? != 0,
                view_count: r.try_get::<i64, _>("num_views")?.max(0),
                poll_id: (poll_raw > 0).then_some(poll_raw),
                created_at: DateTime::<Utc>::from_timestamp(op_time.max(0), 0)
                    .unwrap_or_else(Utc::now),
            });
        }
    }
    Ok(())
}

async fn read_posts(
    pool: &MySqlPool,
    schema: &SmfSchemaInfo,
    delta: bool,
    min_id_exclusive: i64,
    min_edited_at: i64,
    ds: &mut ImportDataset,
) -> Result<(), SmfError> {
    let m_tbl = schema.tbl("messages");
    let sql = if delta {
        format!(
            "SELECT CAST(id_msg AS SIGNED) AS id_msg, CAST(id_topic AS SIGNED) AS id_topic,
                    CAST(id_board AS SIGNED) AS id_board, CAST(id_member AS SIGNED) AS id_member,
                    poster_name, subject, body, CAST(approved AS SIGNED) AS approved,
                    CAST(poster_time AS SIGNED) AS poster_time,
                    CAST(modified_time AS SIGNED) AS modified_time,
                    COALESCE(modified_reason, '') AS modified_reason, poster_ip
             FROM `{m_tbl}`
             WHERE id_msg > ? AND (id_msg > ? OR modified_time >= ?)
             ORDER BY id_msg ASC
             LIMIT 5000"
        )
    } else {
        format!(
            "SELECT CAST(id_msg AS SIGNED) AS id_msg, CAST(id_topic AS SIGNED) AS id_topic,
                    CAST(id_board AS SIGNED) AS id_board, CAST(id_member AS SIGNED) AS id_member,
                    poster_name, subject, body, CAST(approved AS SIGNED) AS approved,
                    CAST(poster_time AS SIGNED) AS poster_time,
                    CAST(modified_time AS SIGNED) AS modified_time,
                    COALESCE(modified_reason, '') AS modified_reason, poster_ip
             FROM `{m_tbl}`
             WHERE id_msg > ?
             ORDER BY id_msg ASC
             LIMIT 5000"
        )
    };

    let mut cursor = if delta { 0 } else { min_id_exclusive };
    loop {
        let rows = if delta {
            sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
                .bind(cursor)
                .bind(min_id_exclusive)
                .bind(min_edited_at)
                .fetch_all(pool)
                .await?
        } else {
            sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
                .bind(cursor)
                .fetch_all(pool)
                .await?
        };
        if rows.is_empty() {
            break;
        }
        for r in rows {
            let id: i64 = r.try_get("id_msg")?;
            cursor = id;
            ds.watermark.max_post_id = ds.watermark.max_post_id.max(id);

            let mod_ts: i64 = r.try_get("modified_time")?;
            if mod_ts > 0 {
                ds.watermark.max_edited_at = ds.watermark.max_edited_at.max(mod_ts);
            }
            let poster_ts: i64 = r.try_get("poster_time")?;
            let author_raw: i64 = r.try_get("id_member")?;
            let ip_bytes: Vec<u8> = r
                .try_get::<Option<Vec<u8>>, _>("poster_ip")?
                .unwrap_or_default();

            ds.posts.push(ImportPost {
                id,
                topic_id: r.try_get("id_topic")?,
                board_id: r.try_get("id_board")?,
                author_id: (author_raw > 0).then_some(author_raw),
                author_name_snapshot: decode_smf_entities(&r.try_get::<String, _>("poster_name")?),
                subject: decode_smf_entities(&r.try_get::<String, _>("subject")?),
                body_raw: r.try_get("body")?,
                body_format: BodyFormat::SmfBbcode,
                is_approved: r.try_get::<i64, _>("approved")? != 0,
                edited_at: (mod_ts > 0)
                    .then(|| DateTime::<Utc>::from_timestamp(mod_ts, 0))
                    .flatten(),
                edit_reason: decode_smf_entities(&r.try_get::<String, _>("modified_reason")?),
                ip_addr: parse_smf_ip(&ip_bytes, schema.poster_ip_is_binary),
                created_at: DateTime::<Utc>::from_timestamp(poster_ts.max(0), 0)
                    .unwrap_or_else(Utc::now),
            });
        }
    }
    Ok(())
}

async fn read_attachments(
    pool: &MySqlPool,
    schema: &SmfSchemaInfo,
    cfg: &ImportSmfConfig,
    min_id_exclusive: i64,
    ds: &mut ImportDataset,
) -> Result<(), SmfError> {
    if !schema.has_prefixed_table("attachments") {
        return Ok(());
    }
    let dirs = parse_attachment_upload_dirs(
        schema.attachment_upload_dir_raw.as_deref(),
        &cfg.attachments_dir_overrides,
    );
    let custom_avatar_dir = cfg
        .custom_avatar_dir_override
        .clone()
        .or_else(|| schema.custom_avatar_dir_raw.as_deref().map(PathBuf::from));
    let att_tbl = schema.tbl("attachments");
    let type_filter = if cfg.users_only {
        "AND attachment_type = 1"
    } else {
        ""
    };
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT CAST(id_attach AS SIGNED) AS id_attach, CAST(id_thumb AS SIGNED) AS id_thumb,
                CAST(id_msg AS SIGNED) AS id_msg, CAST(id_member AS SIGNED) AS id_member,
                CAST(id_folder AS SIGNED) AS id_folder, CAST(attachment_type AS SIGNED) AS attachment_type,
                filename, file_hash, mime_type, CAST(size AS SIGNED) AS size,
                CAST(width AS SIGNED) AS width, CAST(height AS SIGNED) AS height,
                CAST(downloads AS SIGNED) AS downloads
         FROM `{att_tbl}` WHERE id_attach > ? {type_filter} ORDER BY id_attach ASC"
    )))
    .bind(min_id_exclusive)
    .fetch_all(pool)
    .await?;

    struct RawAtt {
        id: i64,
        id_thumb: i64,
        id_msg: i64,
        id_member: i64,
        att_type: i64,
        filename: String,
        mime: String,
        expected_size: Option<i64>,
        width: Option<i32>,
        height: Option<i32>,
        downloads: i32,
        disk_path: Option<PathBuf>,
    }

    let mut raw_list = Vec::with_capacity(rows.len());
    let mut thumb_paths: HashMap<i64, PathBuf> = HashMap::new();

    for r in rows {
        let id: i64 = r.try_get("id_attach")?;
        ds.watermark.max_attach_id = ds.watermark.max_attach_id.max(id);
        let att_type: i64 = r.try_get("attachment_type")?;
        let id_folder = i32::try_from(r.try_get::<i64, _>("id_folder")?).unwrap_or(1);
        let filename: String = r.try_get("filename")?;
        let file_hash: String = r.try_get("file_hash")?;
        let path = if att_type == 1 {
            resolve_custom_avatar_path(
                custom_avatar_dir.as_deref(),
                &dirs,
                id_folder,
                id,
                &file_hash,
                &filename,
            )
        } else {
            resolve_attachment_path(&dirs, id_folder, id, &file_hash, &filename)
        };

        if att_type == 3 {
            if let Some(p) = path {
                thumb_paths.insert(id, p);
            }
            continue;
        }
        let w = r.try_get::<i64, _>("width")?;
        let h = r.try_get::<i64, _>("height")?;
        let sz = r.try_get::<i64, _>("size").unwrap_or(0);
        raw_list.push(RawAtt {
            id,
            id_thumb: r.try_get("id_thumb")?,
            id_msg: r.try_get("id_msg")?,
            id_member: r.try_get("id_member")?,
            att_type,
            filename,
            mime: r.try_get("mime_type")?,
            expected_size: (sz > 0).then_some(sz),
            width: (w > 0).then(|| i32::try_from(w).unwrap_or(0)),
            height: (h > 0).then(|| i32::try_from(h).unwrap_or(0)),
            downloads: i32::try_from(r.try_get::<i64, _>("downloads")?.max(0)).unwrap_or(0),
            disk_path: path,
        });
    }

    for item in raw_list {
        let is_avatar = item.att_type == 1 && item.id_member > 0;
        if !is_avatar && item.id_msg <= 0 {
            continue;
        }
        let thumb_payload = (item.id_thumb > 0)
            .then(|| thumb_paths.get(&item.id_thumb).cloned())
            .flatten()
            .map(AttachmentPayload::FilePath);

        ds.attachments.push(ImportAttachment {
            id: item.id,
            post_id: (!is_avatar).then_some(item.id_msg),
            uploader_id: (item.id_member > 0).then_some(item.id_member),
            avatar_user_id: is_avatar.then_some(item.id_member),
            is_avatar,
            filename: item.filename,
            mime_hint: item.mime,
            width: item.width,
            height: item.height,
            expected_size_bytes: item.expected_size,
            download_count: item.downloads,
            payload: item.disk_path.map(AttachmentPayload::FilePath),
            thumbnail_payload: thumb_payload,
            created_at: Utc::now(),
        });
    }
    Ok(())
}

async fn read_smileys(
    pool: &MySqlPool,
    schema: &SmfSchemaInfo,
    ds: &mut ImportDataset,
) -> Result<(), SmfError> {
    if !schema.has_prefixed_table("smileys") {
        return Ok(());
    }
    let sm_tbl = schema.tbl("smileys");
    if schema.has_smiley_files {
        let sf_tbl = schema.tbl("smiley_files");
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT s.code, COALESCE(MIN(sf.filename), '') AS filename, s.description,
                    CAST(s.smiley_order AS SIGNED) AS smiley_order, CAST(s.hidden AS SIGNED) AS hidden
             FROM `{sm_tbl}` s
             LEFT JOIN `{sf_tbl}` sf ON sf.id_smiley = s.id_smiley
             GROUP BY s.id_smiley, s.code, s.description, s.smiley_order, s.hidden
             ORDER BY s.smiley_order ASC"
        )))
        .fetch_all(pool)
        .await?;
        for r in rows {
            let code: String = r.try_get("code")?;
            let filename: String = r.try_get("filename")?;
            if filename.is_empty() {
                continue;
            }
            ds.smiley_map.insert(code.clone(), filename.clone());
            ds.smileys.push(ImportSmiley {
                code,
                filename,
                description: r.try_get("description")?,
                sort_order: i32::try_from(r.try_get::<i64, _>("smiley_order")?).unwrap_or(0),
                show_in_toolbar: r.try_get::<i64, _>("hidden")? == 0,
            });
        }
    } else {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT code, filename, description, CAST(smiley_order AS SIGNED) AS smiley_order,
                    CAST(hidden AS SIGNED) AS hidden
             FROM `{sm_tbl}` ORDER BY smiley_order ASC"
        )))
        .fetch_all(pool)
        .await?;
        for r in rows {
            let code: String = r.try_get("code")?;
            let filename: String = r.try_get("filename")?;
            ds.smiley_map.insert(code.clone(), filename.clone());
            ds.smileys.push(ImportSmiley {
                code,
                filename,
                description: r.try_get("description")?,
                sort_order: i32::try_from(r.try_get::<i64, _>("smiley_order")?).unwrap_or(0),
                show_in_toolbar: r.try_get::<i64, _>("hidden")? == 0,
            });
        }
    }
    Ok(())
}

async fn read_pms(
    pool: &MySqlPool,
    schema: &SmfSchemaInfo,
    min_pm_id: i64,
    next_pm_conv_id: i64,
    next_pm_msg_id: i64,
    ds: &mut ImportDataset,
) -> Result<(), SmfError> {
    if !schema.has_prefixed_table("personal_messages")
        || !schema.has_prefixed_table("pm_recipients")
    {
        return Ok(());
    }

    let pm_tbl = schema.tbl("personal_messages");
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT CAST(id_pm AS SIGNED) AS id_pm, CAST(id_pm_head AS SIGNED) AS id_pm_head,
                CAST(id_member_from AS SIGNED) AS id_member_from, from_name,
                CAST(msgtime AS SIGNED) AS msgtime, subject, body
         FROM `{pm_tbl}` WHERE id_pm > ? ORDER BY id_pm ASC"
    )))
    .bind(min_pm_id)
    .fetch_all(pool)
    .await?;

    let mut raw_pms = Vec::with_capacity(rows.len());
    let mut max_pm_id = min_pm_id;
    for r in rows {
        let id_pm: i64 = r.try_get("id_pm")?;
        max_pm_id = max_pm_id.max(id_pm);
        ds.watermark.max_pm_id = ds.watermark.max_pm_id.max(id_pm);
        raw_pms.push(RawSmfPm {
            id_pm,
            id_pm_head: r.try_get("id_pm_head")?,
            id_member_from: r.try_get("id_member_from")?,
            from_name: decode_smf_entities(&r.try_get::<String, _>("from_name")?),
            created_at: DateTime::<Utc>::from_timestamp(r.try_get::<i64, _>("msgtime")?.max(0), 0)
                .unwrap_or_else(Utc::now),
            subject: decode_smf_entities(&r.try_get::<String, _>("subject")?),
            body: r.try_get("body")?,
            ip_addr: None,
        });
    }
    if raw_pms.is_empty() {
        return Ok(());
    }

    let pr_tbl = schema.tbl("pm_recipients");
    let rec_rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT CAST(id_pm AS SIGNED) AS id_pm, CAST(id_member AS SIGNED) AS id_member,
                CAST(bcc AS SIGNED) AS bcc, CAST(is_read AS SIGNED) AS is_read,
                CAST(deleted AS SIGNED) AS deleted
         FROM `{pr_tbl}` WHERE id_pm > ?"
    )))
    .bind(min_pm_id)
    .fetch_all(pool)
    .await?;
    let mut raw_recips = Vec::with_capacity(rec_rows.len());
    for r in rec_rows {
        raw_recips.push(RawSmfPmRecipient {
            id_pm: r.try_get("id_pm")?,
            id_member: r.try_get("id_member")?,
            bcc: r.try_get::<i64, _>("bcc")? != 0,
            is_read: r.try_get::<i64, _>("is_read")? != 0,
            deleted: r.try_get::<i64, _>("deleted")? != 0,
        });
    }

    let mut raw_labels = Vec::new();
    if schema.has_prefixed_table("pm_labels") {
        let lbl_tbl = schema.tbl("pm_labels");
        let lrows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT CAST(id_label AS SIGNED) AS id_label, CAST(id_member AS SIGNED) AS id_member, name
             FROM `{lbl_tbl}`"
        )))
        .fetch_all(pool)
        .await?;
        for r in lrows {
            raw_labels.push(RawSmfPmLabel {
                id_label: r.try_get("id_label")?,
                id_member: r.try_get("id_member")?,
                name: decode_smf_entities(&r.try_get::<String, _>("name")?),
            });
        }
    }

    let mut raw_labeled = Vec::new();
    if schema.has_prefixed_table("pm_labeled_messages") && schema.has_prefixed_table("pm_labels") {
        let lm_tbl = schema.tbl("pm_labeled_messages");
        let lbl_tbl = schema.tbl("pm_labels");
        let lmrows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT CAST(lm.id_label AS SIGNED) AS id_label, CAST(lm.id_pm AS SIGNED) AS id_pm,
                    CAST(l.id_member AS SIGNED) AS id_member
             FROM `{lm_tbl}` lm
             INNER JOIN `{lbl_tbl}` l ON l.id_label = lm.id_label
             WHERE lm.id_pm > ?"
        )))
        .bind(min_pm_id)
        .fetch_all(pool)
        .await?;
        for r in lmrows {
            raw_labeled.push(RawSmfPmLabeledMsg {
                id_label: r.try_get("id_label")?,
                id_pm: r.try_get("id_pm")?,
                id_member: r.try_get("id_member")?,
            });
        }
    }

    let split = split_smf_pms(
        &raw_pms,
        &raw_recips,
        &raw_labels,
        &raw_labeled,
        next_pm_conv_id,
        next_pm_msg_id.max(max_pm_id + 1),
    );
    ds.pm_conversations = split.conversations;
    ds.pm_participants = split.participants;
    ds.pm_messages = split.messages;
    ds.pm_labels = split.labels;
    ds.pm_conversation_labels = split.conversation_labels;

    Ok(())
}

async fn read_bans(
    pool: &MySqlPool,
    schema: &SmfSchemaInfo,
    ds: &mut ImportDataset,
) -> Result<(), SmfError> {
    // 1. Bans + IP ranges
    if schema.has_prefixed_table("ban_groups") && schema.has_prefixed_table("ban_items") {
        let bg_tbl = schema.tbl("ban_groups");
        let bi_tbl = schema.tbl("ban_items");

        let g_rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT CAST(id_ban_group AS SIGNED) AS id_ban_group,
                    COALESCE(reason, '') AS reason, COALESCE(notes, '') AS notes,
                    CAST(ban_time AS SIGNED) AS ban_time,
                    CAST(COALESCE(expire_time, 0) AS SIGNED) AS expire_time,
                    CAST(cannot_access AS SIGNED) AS cannot_access,
                    CAST(cannot_post AS SIGNED) AS cannot_post,
                    CAST(cannot_register AS SIGNED) AS cannot_register,
                    CAST(cannot_login AS SIGNED) AS cannot_login
             FROM `{bg_tbl}` ORDER BY id_ban_group ASC"
        )))
        .fetch_all(pool)
        .await?;

        let mut items_by_group: HashMap<i64, Vec<ImportBanRule>> = HashMap::new();
        let i_sql = if schema.ban_ip_is_binary {
            format!(
                "SELECT CAST(id_ban_group AS SIGNED) AS id_ban_group, ip_low, ip_high,
                        email_address, CAST(id_member AS SIGNED) AS id_member
                 FROM `{bi_tbl}`"
            )
        } else {
            format!(
                "SELECT CAST(id_ban_group AS SIGNED) AS id_ban_group,
                        CAST(ip_low1 AS SIGNED) AS l1, CAST(ip_low2 AS SIGNED) AS l2,
                        CAST(ip_low3 AS SIGNED) AS l3, CAST(ip_low4 AS SIGNED) AS l4,
                        CAST(ip_high1 AS SIGNED) AS h1, CAST(ip_high2 AS SIGNED) AS h2,
                        CAST(ip_high3 AS SIGNED) AS h3, CAST(ip_high4 AS SIGNED) AS h4,
                        email_address, CAST(id_member AS SIGNED) AS id_member
                 FROM `{bi_tbl}`"
            )
        };
        let i_rows = sqlx::query(sqlx::AssertSqlSafe(i_sql))
            .fetch_all(pool)
            .await?;
        for r in i_rows {
            let gid: i64 = r.try_get("id_ban_group")?;
            let uid: i64 = r.try_get("id_member")?;
            let email: String = r.try_get("email_address")?;
            let rules = items_by_group.entry(gid).or_default();
            if uid > 0 {
                rules.push(ImportBanRule::UserId(uid));
            }
            if !email.trim().is_empty() {
                rules.push(ImportBanRule::EmailPattern(email.trim().to_string()));
            }
            if schema.ban_ip_is_binary {
                let low_b: Vec<u8> = r
                    .try_get::<Option<Vec<u8>>, _>("ip_low")?
                    .unwrap_or_default();
                let high_b: Vec<u8> = r
                    .try_get::<Option<Vec<u8>>, _>("ip_high")?
                    .unwrap_or_default();
                if let (Some(low), Some(high)) =
                    (parse_smf_ip(&low_b, true), parse_smf_ip(&high_b, true))
                {
                    for net in crate::util::ip_range_to_cidrs(low, high) {
                        rules.push(ImportBanRule::IpCidr(net));
                    }
                }
            } else {
                let l = [
                    r.try_get::<i64, _>("l1")?,
                    r.try_get::<i64, _>("l2")?,
                    r.try_get::<i64, _>("l3")?,
                    r.try_get::<i64, _>("l4")?,
                ];
                let h = [
                    r.try_get::<i64, _>("h1")?,
                    r.try_get::<i64, _>("h2")?,
                    r.try_get::<i64, _>("h3")?,
                    r.try_get::<i64, _>("h4")?,
                ];
                if l.iter().all(|&x| (0..=255).contains(&x))
                    && h.iter().all(|&x| (0..=255).contains(&x))
                    && (l.iter().any(|&x| x > 0) || h.iter().any(|&x| x > 0))
                {
                    let low = std::net::IpAddr::V4(std::net::Ipv4Addr::new(
                        l[0] as u8, l[1] as u8, l[2] as u8, l[3] as u8,
                    ));
                    let high = std::net::IpAddr::V4(std::net::Ipv4Addr::new(
                        h[0] as u8, h[1] as u8, h[2] as u8, h[3] as u8,
                    ));
                    for net in crate::util::ip_range_to_cidrs(low, high) {
                        rules.push(ImportBanRule::IpCidr(net));
                    }
                }
            }
        }

        for r in g_rows {
            let id: i64 = r.try_get("id_ban_group")?;
            let ca = r.try_get::<i64, _>("cannot_access")? != 0;
            let cl = r.try_get::<i64, _>("cannot_login")? != 0;
            let cp = r.try_get::<i64, _>("cannot_post")? != 0;
            let cr = r.try_get::<i64, _>("cannot_register")? != 0;
            let scope = if ca || cl {
                "full"
            } else if cp {
                "post_only"
            } else if cr {
                "register_only"
            } else {
                "post_only"
            }
            .to_string();
            let ban_ts: i64 = r.try_get("ban_time")?;
            let exp_ts: i64 = r.try_get("expire_time")?;
            ds.bans.push(ImportBan {
                id,
                scope,
                reason: decode_smf_entities(&r.try_get::<String, _>("reason")?),
                staff_notes: decode_smf_entities(&r.try_get::<String, _>("notes")?),
                expires_at: (exp_ts > 0)
                    .then(|| DateTime::<Utc>::from_timestamp(exp_ts, 0))
                    .flatten(),
                created_at: DateTime::<Utc>::from_timestamp(ban_ts.max(0), 0)
                    .unwrap_or_else(Utc::now),
                rules: items_by_group.remove(&id).unwrap_or_default(),
            });
        }
    }
    Ok(())
}

async fn read_bans_read_state_mod(
    pool: &MySqlPool,
    schema: &SmfSchemaInfo,
    ds: &mut ImportDataset,
) -> Result<(), SmfError> {
    read_bans(pool, schema, ds).await?;

    // 2. Read state (`log_topics`, `log_boards`, `log_mark_read`)
    if schema.has_prefixed_table("log_topics") {
        let lt_tbl = schema.tbl("log_topics");
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT CAST(id_member AS SIGNED) AS id_member, CAST(id_topic AS SIGNED) AS id_topic,
                    CAST(id_msg AS SIGNED) AS id_msg, CAST(unwatched AS SIGNED) AS unwatched
             FROM `{lt_tbl}` WHERE id_member > 0"
        )))
        .fetch_all(pool)
        .await?;
        for r in rows {
            ds.topic_read_states.push(ImportTopicReadState {
                user_id: r.try_get("id_member")?,
                topic_id: r.try_get("id_topic")?,
                last_read_post_id: r.try_get("id_msg")?,
                is_unwatched: r.try_get::<i64, _>("unwatched")? != 0,
            });
        }
    }

    let mut board_cutoffs: HashMap<(i64, i64), i64> = HashMap::new();
    for stem in ["log_boards", "log_mark_read"] {
        if schema.has_prefixed_table(stem) {
            let tbl = schema.tbl(stem);
            let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT CAST(id_member AS SIGNED) AS id_member, CAST(id_board AS SIGNED) AS id_board,
                        CAST(id_msg AS SIGNED) AS id_msg
                 FROM `{tbl}` WHERE id_member > 0"
            )))
            .fetch_all(pool)
            .await?;
            for r in rows {
                let uid: i64 = r.try_get("id_member")?;
                let bid: i64 = r.try_get("id_board")?;
                let mid: i64 = r.try_get("id_msg")?;
                let e = board_cutoffs.entry((uid, bid)).or_insert(0);
                *e = (*e).max(mid);
            }
        }
    }
    for ((uid, bid), cutoff) in board_cutoffs {
        ds.board_read_states.push(ImportBoardReadState {
            user_id: uid,
            board_id: bid,
            mark_read_cutoff_post_id: cutoff,
        });
    }

    // 3. Notify subscriptions (`log_notify`)
    if schema.has_prefixed_table("log_notify") {
        let ln_tbl = schema.tbl("log_notify");
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT CAST(id_member AS SIGNED) AS id_member, CAST(id_topic AS SIGNED) AS id_topic,
                    CAST(id_board AS SIGNED) AS id_board
             FROM `{ln_tbl}` WHERE id_member > 0"
        )))
        .fetch_all(pool)
        .await?;
        for r in rows {
            let uid: i64 = r.try_get("id_member")?;
            let tid: i64 = r.try_get("id_topic")?;
            let bid: i64 = r.try_get("id_board")?;
            if tid > 0 {
                ds.topic_subscriptions.push(ImportTopicSubscription {
                    user_id: uid,
                    topic_id: tid,
                });
            } else if bid > 0 {
                ds.board_subscriptions.push(ImportBoardSubscription {
                    user_id: uid,
                    board_id: bid,
                });
            }
        }
    }

    // 4. Custom fields + values (`custom_fields` + `themes` where `id_theme = 1`)
    if schema.has_prefixed_table("custom_fields") {
        let cf_tbl = schema.tbl("custom_fields");
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT CAST(id_field AS SIGNED) AS id_field, col_name, field_name, field_desc,
                    field_type, field_options,
                    COALESCE(CAST(show_profile AS CHAR), '') AS show_profile,
                    CAST(show_display AS SIGNED) AS show_display,
                    CAST(field_order AS SIGNED) AS field_order
             FROM `{cf_tbl}` WHERE active <> 0 ORDER BY field_order ASC, id_field ASC"
        )))
        .fetch_all(pool)
        .await?;

        let mut col_to_field_id = HashMap::new();
        for r in rows {
            let id: i64 = r.try_get("id_field")?;
            let col_name: String = r.try_get("col_name")?;
            col_to_field_id.insert(col_name.clone(), id);
            let ftype_raw: String = r.try_get("field_type")?;
            let field_type = match ftype_raw.as_str() {
                "textarea" => "textarea",
                "select" | "radio" => "select",
                "check" => "checkbox",
                _ => "text",
            }
            .to_string();
            let opts_raw: String = r.try_get("field_options")?;
            let opts: Vec<String> = opts_raw
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();

            let show_profile_raw: String = r.try_get("show_profile")?;
            let sp = show_profile_raw.trim().to_ascii_lowercase();
            let show_on_profile = !sp.is_empty() && sp != "none" && sp != "0";

            ds.custom_fields.push(ImportCustomField {
                id,
                slug: slugify(&col_name),
                name: decode_smf_entities(&r.try_get::<String, _>("field_name")?),
                description: decode_smf_entities(&r.try_get::<String, _>("field_desc")?),
                field_type,
                options_json: serde_json::json!(opts),
                show_on_profile,
                show_on_post: r.try_get::<i64, _>("show_display")? != 0,
                sort_order: i32::try_from(r.try_get::<i64, _>("field_order")?).unwrap_or(0),
            });
        }

        if !col_to_field_id.is_empty() && schema.has_prefixed_table("themes") {
            let th_tbl = schema.tbl("themes");
            let val_rows = sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT CAST(id_member AS SIGNED) AS id_member, variable, value
                 FROM `{th_tbl}` WHERE id_theme = 1 AND id_member > 0"
            )))
            .fetch_all(pool)
            .await?;
            for r in val_rows {
                let var: String = r.try_get("variable")?;
                if let Some(&fid) = col_to_field_id.get(&var) {
                    ds.custom_field_values.push(ImportCustomFieldValue {
                        user_id: r.try_get("id_member")?,
                        field_id: fid,
                        value: decode_smf_entities(&r.try_get::<String, _>("value")?),
                    });
                }
            }
        }
    }

    // 5. Drafts (SMF 2.1)
    if schema.has_user_drafts {
        let dr_tbl = schema.tbl("user_drafts");
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT CAST(id_member AS SIGNED) AS id_member, CAST(id_board AS SIGNED) AS id_board,
                    CAST(id_topic AS SIGNED) AS id_topic, subject, body,
                    CAST(poster_time AS SIGNED) AS poster_time
             FROM `{dr_tbl}` WHERE id_member > 0"
        )))
        .fetch_all(pool)
        .await?;
        for r in rows {
            let bid: i64 = r.try_get("id_board")?;
            let tid: i64 = r.try_get("id_topic")?;
            let ts: i64 = r.try_get("poster_time")?;
            ds.drafts.push(ImportDraft {
                user_id: r.try_get("id_member")?,
                board_id: (bid > 0).then_some(bid),
                topic_id: (tid > 0).then_some(tid),
                subject: decode_smf_entities(&r.try_get::<String, _>("subject")?),
                body_raw: r.try_get("body")?,
                body_format: BodyFormat::SmfBbcode,
                updated_at: DateTime::<Utc>::from_timestamp(ts.max(0), 0).unwrap_or_else(Utc::now),
            });
        }
    }

    // 6. Reports + Comments
    if schema.has_prefixed_table("log_reported") {
        let rep_tbl = schema.tbl("log_reported");
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT CAST(id_report AS SIGNED) AS id_report, CAST(id_msg AS SIGNED) AS id_msg,
                    CAST(id_board AS SIGNED) AS id_board, CAST(id_member AS SIGNED) AS id_member,
                    COALESCE(body, '') AS body, CAST(time_started AS SIGNED) AS time_started,
                    CAST(closed AS SIGNED) AS closed, CAST(ignore_all AS SIGNED) AS ignore_all
             FROM `{rep_tbl}`"
        )))
        .fetch_all(pool)
        .await?;
        for r in rows {
            let closed = r.try_get::<i64, _>("closed")? != 0;
            let ignored = r.try_get::<i64, _>("ignore_all")? != 0;
            let status = if ignored {
                "dismissed"
            } else if closed {
                "resolved"
            } else {
                "open"
            }
            .to_string();
            let bid: i64 = r.try_get("id_board")?;
            let rep: i64 = r.try_get("id_member")?;
            let ts: i64 = r.try_get("time_started")?;
            ds.reports.push(ImportReport {
                id: r.try_get("id_report")?,
                target_type: "post".to_string(),
                target_id: r.try_get("id_msg")?,
                board_id: (bid > 0).then_some(bid),
                reporter_id: (rep > 0).then_some(rep),
                reason: decode_smf_entities(&r.try_get::<String, _>("body")?),
                status,
                created_at: DateTime::<Utc>::from_timestamp(ts.max(0), 0).unwrap_or_else(Utc::now),
            });
        }
    }

    if schema.has_prefixed_table("log_reported_comments") {
        let rc_tbl = schema.tbl("log_reported_comments");
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT CAST(id_comment AS SIGNED) AS id_comment, CAST(id_report AS SIGNED) AS id_report,
                    CAST(id_member AS SIGNED) AS id_member, comment,
                    CAST(time_sent AS SIGNED) AS time_sent
             FROM `{rc_tbl}`"
        )))
        .fetch_all(pool)
        .await?;
        for r in rows {
            let author: i64 = r.try_get("id_member")?;
            let ts: i64 = r.try_get("time_sent")?;
            ds.report_comments.push(ImportReportComment {
                id: r.try_get("id_comment")?,
                report_id: r.try_get("id_report")?,
                author_id: (author > 0).then_some(author),
                body: decode_smf_entities(&r.try_get::<String, _>("comment")?),
                created_at: DateTime::<Utc>::from_timestamp(ts.max(0), 0).unwrap_or_else(Utc::now),
            });
        }
    }

    // 7. Audit Log (`log_actions`)
    if schema.has_prefixed_table("log_actions") {
        let act_tbl = schema.tbl("log_actions");
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT CAST(id_member AS SIGNED) AS id_member, CAST(id_board AS SIGNED) AS id_board,
                    CAST(id_topic AS SIGNED) AS id_topic, CAST(id_msg AS SIGNED) AS id_msg,
                    action, CAST(log_time AS SIGNED) AS log_time
             FROM `{act_tbl}` ORDER BY id_action ASC LIMIT 5000"
        )))
        .fetch_all(pool)
        .await?;
        for r in rows {
            let actor: i64 = r.try_get("id_member")?;
            let bid: i64 = r.try_get("id_board")?;
            let tid: i64 = r.try_get("id_topic")?;
            let mid: i64 = r.try_get("id_msg")?;
            let ts: i64 = r.try_get("log_time")?;
            let (target_type, target_id) = if mid > 0 {
                ("post", Some(mid))
            } else if tid > 0 {
                ("topic", Some(tid))
            } else if bid > 0 {
                ("board", Some(bid))
            } else {
                ("system", None)
            };
            ds.audit_events.push(ImportAuditEvent {
                actor_id: (actor > 0).then_some(actor),
                actor_name_snapshot: format!("member#{actor}"),
                action: format!("smf.{}", r.try_get::<String, _>("action")?),
                target_type: target_type.to_string(),
                target_id,
                ip_addr: None,
                metadata: serde_json::json!({}),
                created_at: DateTime::<Utc>::from_timestamp(ts.max(0), 0).unwrap_or_else(Utc::now),
            });
        }
    }

    Ok(())
}

async fn read_optional_mod_tables(
    pool: &MySqlPool,
    schema: &SmfSchemaInfo,
    cfg: &ImportSmfConfig,
    ds: &mut ImportDataset,
) -> Result<(), SmfError> {
    read_optional_smf_reactions(pool, schema, ds).await?;
    read_optional_smf_bookmarks(pool, schema, ds).await?;
    read_optional_smf_topic_ratings(pool, schema, ds).await?;
    if let Some(ref peaks_tbl) = cfg.activity_peaks_table {
        read_optional_activity_peaks(pool, schema, peaks_tbl, ds).await?;
    }
    Ok(())
}

async fn table_columns(
    pool: &MySqlPool,
    db: &str,
    table: &str,
) -> Result<HashSet<String>, SmfError> {
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT LOWER(COLUMN_NAME)
         FROM information_schema.COLUMNS
         WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?",
    )
    .bind(db)
    .bind(table)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().collect())
}

fn pick_col(cols: &HashSet<String>, candidates: &[&'static str]) -> Option<&'static str> {
    candidates.iter().copied().find(|&c| cols.contains(c))
}

fn validate_sql_ident(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn default_reaction_emoji(label: &str) -> &'static str {
    let lower = label.to_ascii_lowercase();
    if lower.contains("like") || lower.contains("thumb") || lower.contains("agree") {
        "\u{1F44D}"
    } else if lower.contains("love") || lower.contains("heart") {
        "\u{2764}\u{FE0F}"
    } else if lower.contains("laugh") || lower.contains("funny") || lower.contains("haha") {
        "\u{1F602}"
    } else if lower.contains("thank") || lower.contains("pray") {
        "\u{1F64F}"
    } else if lower.contains("help") || lower.contains("useful") || lower.contains("info") {
        "\u{1F4A1}"
    } else if lower.contains("win") || lower.contains("celebrat") || lower.contains("star") {
        "\u{1F389}"
    } else if lower.contains("disagree") || lower.contains("dislike") || lower.contains("down") {
        "\u{1F44E}"
    } else if lower.contains("sad") || lower.contains("cry") {
        "\u{1F622}"
    } else if lower.contains("wow") || lower.contains("shock") {
        "\u{1F62E}"
    } else if lower.contains("fire") || lower.contains("hot") {
        "\u{1F525}"
    } else {
        "\u{2B50}"
    }
}

async fn read_optional_smf_reactions(
    pool: &MySqlPool,
    schema: &SmfSchemaInfo,
    ds: &mut ImportDataset,
) -> Result<(), SmfError> {
    if !schema.has_prefixed_table("rates_types") || !schema.has_prefixed_table("rates") {
        return Ok(());
    }
    let types_tbl = schema.tbl("rates_types");
    let rates_tbl = schema.tbl("rates");
    let tcols = table_columns(pool, &schema.database_name, &types_tbl).await?;
    let rcols = table_columns(pool, &schema.database_name, &rates_tbl).await?;

    let Some(t_id_col) = pick_col(&tcols, &["id_type", "id_rate_type", "id"]) else {
        return Ok(());
    };
    let t_label_col = pick_col(&tcols, &["name", "title", "label", "description"]);
    let t_emoji_col = pick_col(&tcols, &["emoji", "symbol", "unicode"]);
    let t_order_col = pick_col(&tcols, &["sort_order", "position", "rate_order"]);

    let label_expr = t_label_col.map_or_else(
        || "'' AS rlabel".to_string(),
        |c| format!("COALESCE(CAST(`{c}` AS CHAR), '') AS rlabel"),
    );
    let emoji_expr = t_emoji_col.map_or_else(
        || "'' AS remoji".to_string(),
        |c| format!("COALESCE(CAST(`{c}` AS CHAR), '') AS remoji"),
    );
    let order_expr = t_order_col.map_or_else(
        || "0 AS rorder".to_string(),
        |c| format!("CAST(COALESCE(`{c}`, 0) AS SIGNED) AS rorder"),
    );

    let t_rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT CAST(`{t_id_col}` AS SIGNED) AS rid, {label_expr}, {emoji_expr}, {order_expr}
         FROM `{types_tbl}` ORDER BY rid ASC"
    )))
    .fetch_all(pool)
    .await?;

    let mut type_key_map: HashMap<i64, String> = HashMap::new();
    for (idx, r) in t_rows.iter().enumerate() {
        let rid: i64 = r.try_get("rid")?;
        let raw_label: String = r.try_get("rlabel")?;
        let label = {
            let decoded = decode_smf_entities(raw_label.trim());
            if decoded.is_empty() {
                format!("Reaction {rid}")
            } else {
                decoded
            }
        };
        let raw_emoji: String = r.try_get("remoji")?;
        let emoji = if raw_emoji.trim().is_empty() {
            default_reaction_emoji(&label).to_string()
        } else {
            raw_emoji.trim().chars().take(8).collect()
        };
        let order_raw: i64 = r.try_get("rorder")?;
        let slug = slugify(&label);
        let reaction_key = if slug.is_empty() {
            format!("smf_rate_{rid}")
        } else {
            format!("smf_{slug}_{rid}")
        };
        type_key_map.insert(rid, reaction_key.clone());
        ds.reaction_types.push(ImportReactionType {
            reaction_key,
            emoji,
            label,
            sort_order: i32::try_from(order_raw).unwrap_or(idx as i32 + 10),
            is_enabled: true,
        });
    }

    let Some(r_post_col) = pick_col(&rcols, &["id_msg", "id_post"]) else {
        return Ok(());
    };
    let Some(r_user_col) = pick_col(&rcols, &["id_member", "id_user"]) else {
        return Ok(());
    };
    let Some(r_type_col) = pick_col(&rcols, &["id_type", "id_rate_type", "rate_type", "type"])
    else {
        return Ok(());
    };
    let r_time_col = pick_col(&rcols, &["rate_time", "created_at", "time", "log_time"]);
    let time_expr = r_time_col.map_or_else(
        || "0 AS rtime".to_string(),
        |c| format!("CAST(COALESCE(`{c}`, 0) AS SIGNED) AS rtime"),
    );

    const PAGE: i64 = 10_000;
    let mut offset = 0i64;
    loop {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT CAST(`{r_post_col}` AS SIGNED) AS pid,
                    CAST(`{r_user_col}` AS SIGNED) AS uid,
                    CAST(`{r_type_col}` AS SIGNED) AS tid,
                    {time_expr}
             FROM `{rates_tbl}`
             LIMIT ? OFFSET ?"
        )))
        .bind(PAGE)
        .bind(offset)
        .fetch_all(pool)
        .await?;
        if rows.is_empty() {
            break;
        }
        let fetched = rows.len() as i64;
        for r in rows {
            let pid: i64 = r.try_get("pid")?;
            let uid: i64 = r.try_get("uid")?;
            let tid: i64 = r.try_get("tid")?;
            let ts: i64 = r.try_get("rtime")?;
            if pid <= 0 || uid <= 0 {
                continue;
            }
            let key = type_key_map.entry(tid).or_insert_with(|| {
                let fallback_key = format!("smf_rate_{tid}");
                ds.reaction_types.push(ImportReactionType {
                    reaction_key: fallback_key.clone(),
                    emoji: "\u{2B50}".to_string(),
                    label: format!("Reaction {tid}"),
                    sort_order: 99,
                    is_enabled: true,
                });
                fallback_key
            });
            ds.post_reactions.push(ImportPostReaction {
                post_id: pid,
                user_id: uid,
                reaction_key: key.clone(),
                created_at: if ts > 0 {
                    DateTime::<Utc>::from_timestamp(ts, 0).unwrap_or_else(Utc::now)
                } else {
                    Utc::now()
                },
            });
        }
        offset += fetched;
        if fetched < PAGE {
            break;
        }
    }
    Ok(())
}

async fn read_optional_smf_bookmarks(
    pool: &MySqlPool,
    schema: &SmfSchemaInfo,
    ds: &mut ImportDataset,
) -> Result<(), SmfError> {
    if !schema.has_prefixed_table("message_bookmarks") {
        return Ok(());
    }
    let bm_tbl = schema.tbl("message_bookmarks");
    let cols = table_columns(pool, &schema.database_name, &bm_tbl).await?;
    let Some(u_col) = pick_col(&cols, &["id_member", "id_user"]) else {
        return Ok(());
    };
    let Some(p_col) = pick_col(&cols, &["id_msg", "id_post"]) else {
        return Ok(());
    };
    let note_col = pick_col(&cols, &["note", "description", "comment"]);
    let time_col = pick_col(&cols, &["created_at", "bookmark_time", "time", "log_time"]);

    let note_expr = note_col.map_or_else(
        || "'' AS bnote".to_string(),
        |c| format!("COALESCE(CAST(`{c}` AS CHAR), '') AS bnote"),
    );
    let time_expr = time_col.map_or_else(
        || "0 AS btime".to_string(),
        |c| format!("CAST(COALESCE(`{c}`, 0) AS SIGNED) AS btime"),
    );

    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT CAST(`{u_col}` AS SIGNED) AS uid,
                CAST(`{p_col}` AS SIGNED) AS pid,
                {note_expr}, {time_expr}
         FROM `{bm_tbl}`"
    )))
    .fetch_all(pool)
    .await?;

    for r in rows {
        let uid: i64 = r.try_get("uid")?;
        let pid: i64 = r.try_get("pid")?;
        let note: String = r.try_get("bnote")?;
        let ts: i64 = r.try_get("btime")?;
        if uid > 0 && pid > 0 {
            ds.bookmarks.push(ImportBookmark {
                user_id: uid,
                post_id: pid,
                note: decode_smf_entities(note.trim()),
                created_at: if ts > 0 {
                    DateTime::<Utc>::from_timestamp(ts, 0).unwrap_or_else(Utc::now)
                } else {
                    Utc::now()
                },
            });
        }
    }
    Ok(())
}

async fn read_optional_smf_topic_ratings(
    pool: &MySqlPool,
    schema: &SmfSchemaInfo,
    ds: &mut ImportDataset,
) -> Result<(), SmfError> {
    if !schema.has_prefixed_table("topic_ratings") {
        return Ok(());
    }
    let tr_tbl = schema.tbl("topic_ratings");
    let cols = table_columns(pool, &schema.database_name, &tr_tbl).await?;
    let Some(t_col) = pick_col(&cols, &["id_topic", "topic_id", "id"]) else {
        return Ok(());
    };

    if let (Some(u_col), Some(r_col)) = (
        pick_col(&cols, &["id_member", "id_user"]),
        pick_col(&cols, &["rating", "rate", "value", "score"]),
    ) {
        let time_col = pick_col(&cols, &["rate_time", "created_at", "time", "log_time"]);
        let time_expr = time_col.map_or_else(
            || "0 AS rtime".to_string(),
            |c| format!("CAST(COALESCE(`{c}`, 0) AS SIGNED) AS rtime"),
        );
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT CAST(`{t_col}` AS SIGNED) AS tid,
                    CAST(`{u_col}` AS SIGNED) AS uid,
                    CAST(`{r_col}` AS SIGNED) AS rval,
                    {time_expr}
             FROM `{tr_tbl}`"
        )))
        .fetch_all(pool)
        .await?;
        for r in rows {
            let tid: i64 = r.try_get("tid")?;
            let uid: i64 = r.try_get("uid")?;
            let rval: i64 = r.try_get("rval")?;
            let ts: i64 = r.try_get("rtime")?;
            if tid > 0 && uid > 0 && (1..=5).contains(&rval) {
                ds.topic_ratings.push(ImportTopicRating {
                    topic_id: tid,
                    user_id: uid,
                    rating: rval as i16,
                    created_at: if ts > 0 {
                        DateTime::<Utc>::from_timestamp(ts, 0).unwrap_or_else(Utc::now)
                    } else {
                        Utc::now()
                    },
                });
            }
        }
    } else if let (Some(votes_col), Some(val_col)) = (
        pick_col(
            &cols,
            &["total_votes", "votes", "num_votes", "rating_count"],
        ),
        pick_col(&cols, &["total_value", "total_rating", "value"]),
    ) {
        // Classic aggregate SMF Topic Rating Bar schema: (id, total_votes, total_value)
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT CAST(`{t_col}` AS SIGNED) AS tid,
                    CAST(COALESCE(`{votes_col}`, 0) AS SIGNED) AS tvotes,
                    CAST(COALESCE(`{val_col}`, 0) AS SIGNED) AS tval
             FROM `{tr_tbl}`"
        )))
        .fetch_all(pool)
        .await?;
        for r in rows {
            let tid: i64 = r.try_get("tid")?;
            let votes: i64 = r.try_get("tvotes")?;
            let val: i64 = r.try_get("tval")?;
            if tid > 0 && votes > 0 && val > 0 {
                let avg = (val as f32 / votes as f32).clamp(1.0, 5.0);
                ds.topic_rating_summaries.push(ImportTopicRatingSummary {
                    topic_id: tid,
                    rating_avg: avg,
                    rating_count: i32::try_from(votes).unwrap_or(i32::MAX),
                });
            }
        }
    }
    Ok(())
}

async fn read_optional_activity_peaks(
    pool: &MySqlPool,
    schema: &SmfSchemaInfo,
    raw_table: &str,
    ds: &mut ImportDataset,
) -> Result<(), SmfError> {
    let trimmed = raw_table.trim();
    if !validate_sql_ident(trimmed) {
        return Err(SmfError::InvalidArgs(format!(
            "invalid --import-activity-peaks-table name: '{trimmed}'"
        )));
    }
    let resolved = if schema.table_names.contains(&trimmed.to_ascii_lowercase()) {
        trimmed.to_string()
    } else if schema.has_prefixed_table(trimmed) {
        schema.tbl(trimmed)
    } else {
        return Ok(());
    };

    let cols = table_columns(pool, &schema.database_name, &resolved).await?;
    let Some(peak_col) = pick_col(
        &cols,
        &[
            "peak_members_online",
            "max_online",
            "peak_online",
            "most_on",
            "members_peak",
        ],
    ) else {
        return Ok(());
    };
    let avg_col = pick_col(&cols, &["avg_members_online", "avg_online", "members_avg"]);
    let board_col = pick_col(&cols, &["board_id", "id_board"]);

    let avg_expr = avg_col.map_or_else(
        || "0.0 AS avg_val".to_string(),
        |c| format!("CAST(COALESCE(`{c}`, 0) AS DOUBLE) AS avg_val"),
    );
    let board_expr = board_col.map_or_else(
        || "0 AS bid".to_string(),
        |c| format!("CAST(COALESCE(`{c}`, 0) AS SIGNED) AS bid"),
    );

    if let Some(ym_col) = pick_col(&cols, &["year_month", "month_key", "ym"]) {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT CAST(`{ym_col}` AS CHAR) AS ym, {board_expr},
                    CAST(COALESCE(`{peak_col}`, 0) AS SIGNED) AS peak_val, {avg_expr}
             FROM `{resolved}`"
        )))
        .fetch_all(pool)
        .await?;
        for r in rows {
            let ym: String = r.try_get("ym")?;
            let bid: i64 = r.try_get("bid")?;
            let peak: i64 = r.try_get("peak_val")?;
            let avg: f64 = r.try_get("avg_val")?;
            ds.monthly_activity_peaks.push(ImportMonthlyActivityPeak {
                year_month: ym.trim().chars().take(7).collect(),
                board_id: bid.max(0),
                peak_members_online: i32::try_from(peak.max(0)).unwrap_or(0),
                avg_members_online: avg.max(0.0) as f32,
            });
        }
    } else if cols.contains("year") && cols.contains("month") {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT CAST(`year` AS SIGNED) AS yr, CAST(`month` AS SIGNED) AS mo, {board_expr},
                    CAST(COALESCE(`{peak_col}`, 0) AS SIGNED) AS peak_val, {avg_expr}
             FROM `{resolved}`"
        )))
        .fetch_all(pool)
        .await?;
        for r in rows {
            let yr: i64 = r.try_get("yr")?;
            let mo: i64 = r.try_get("mo")?;
            if !(1970..=2200).contains(&yr) || !(1..=12).contains(&mo) {
                continue;
            }
            let bid: i64 = r.try_get("bid")?;
            let peak: i64 = r.try_get("peak_val")?;
            let avg: f64 = r.try_get("avg_val")?;
            ds.monthly_activity_peaks.push(ImportMonthlyActivityPeak {
                year_month: format!("{yr:04}-{mo:02}"),
                board_id: bid.max(0),
                peak_members_online: i32::try_from(peak.max(0)).unwrap_or(0),
                avg_members_online: avg.max(0.0) as f32,
            });
        }
    }
    Ok(())
}

fn map_smf_global_perm(perm: &str) -> &'static [&'static str] {
    match perm {
        "view_mlist" | "view_members" => &["members.view"],
        "search_posts" => &["search.use"],
        "pm_read" | "pm_send" => &["pm.use"],
        "moderate_forum" => &["mod.access"],
        _ => &[],
    }
}

fn map_smf_board_perm(perm: &str) -> &'static [&'static str] {
    match perm {
        "post_new" => &["topic.create"],
        "post_reply_any" | "post_reply_own" => &["post.reply"],
        "modify_own" => &["post.edit_own"],
        "delete_own" => &["post.delete_own"],
        "poll_vote" => &["poll.vote"],
        "poll_post" => &["topic.create_poll"],
        "view_attachments" => &["attachment.download", "attachment.view_inline"],
        "post_attachment" => &["attachment.upload"],
        "report_any" => &["post.report"],
        "lock_own" => &["topic.lock_own"],
        "approve_posts" => &["mod.approve_posts"],
        "modify_any" => &["mod.edit_any"],
        "delete_any" => &["mod.delete_any"],
        "lock_any" => &["mod.lock_any"],
        "make_sticky" => &["mod.sticky"],
        "move_any" => &["mod.move"],
        "split_any" | "merge_any" => &["mod.split_merge"],
        "moderate_board" => BOARD_MODERATOR_BUNDLE,
        _ => &[],
    }
}

fn decode_base32_opt(raw: &str) -> Option<Vec<u8>> {
    let cleaned: String = raw
        .trim()
        .to_ascii_uppercase()
        .chars()
        .filter(|&c| c != '=' && !c.is_ascii_whitespace())
        .collect();
    if cleaned.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity((cleaned.len() * 5) / 8);
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    for ch in cleaned.chars() {
        let val: u32 = match ch {
            'A'..='Z' => u32::from(ch as u8 - b'A'),
            '2'..='7' => u32::from(ch as u8 - b'2') + 26,
            _ => return None,
        };
        buf = (buf << 5) | val;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    (!out.is_empty()).then_some(out)
}
