//! 100% synthetic scale seeder (`boardwright dev seed`) for testing SSR, FTS, and unread speed.

use bw_bbcode::{RenderContext, render_bbcode, render_markdown};
use bw_core::password::{Argon2Config, hash_password};
use bw_core::types::BoardId;
use chrono::{DateTime, Duration, Utc};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use sqlx::PgPool;
use zeroize::Zeroizing;

use crate::error::DbError;
use crate::forum::ForumRepo;

#[derive(Debug, Clone)]
pub struct SeedConfig {
    pub posts: usize,
    pub users: usize,
    pub seed: u64,
}

impl Default for SeedConfig {
    fn default() -> Self {
        Self {
            posts: 1000,
            users: 50,
            seed: 42,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SeedSummary {
    pub categories_created: usize,
    pub boards_created: usize,
    pub users_created: usize,
    pub topics_created: usize,
    pub posts_created: usize,
    pub staff_board_id: BoardId,
}

const TOPICS_SUBJECTS: &[&str] = &[
    "PostgreSQL partial index benchmarks for forum read state",
    "Classic two-column thread layout readability tips",
    "Retro Amber CRT stylesheet contrast tuning notes",
    "Hardware build log: fanless home server chassis",
    "Rust async trait patterns without extra allocations",
    "Troubleshooting intermittent serial console dropouts",
    "Best practices for multi-page technical documentation",
    "Weekly off-topic mechanical keyboard showcase",
    "Storage engine comparison for archival media blobs",
    "How to structure moderator runbooks cleanly",
];

const TOPIC_TAGS: &[&str] = &[
    "postgresql",
    "indexing",
    "typography",
    "rust",
    "storage",
    "hardware",
    "css",
    "benchmarks",
    "moderation",
    "archival",
];

const MD_BODIES: &[&str] = &[
    "Measured steady throughput after adding a **partial index** on `(board_id, last_post_id DESC)`.\n\n- Cold cache latency stayed under 8ms\n- Sequential scans dropped to zero\n\n```sql\nEXPLAIN ANALYZE SELECT 1 FROM topics WHERE board_id = 1;\n```",
    "I prefer high information density with crisp `1px` borders and readable `14px` body copy. Wide padded cards waste half the vertical viewport on desktop displays.",
    "> Keeping historical markup intact makes future theme updates straightforward.\n\nCompletely agree—storing both raw source and cached HTML keeps rendering predictable.",
    "Tested the `amber-crt` and `green-phosphor` schemes across 1080p and ultrawide monitors. Monospace tabular numerals in the stats column align cleanly without layout shift.",
    "Quick checklist for archiving long-lived community threads:\n\n1. Preserve chronological post IDs\n2. Keep original attachments addressable by ID\n3. Verify weighted full-text search vectors",
];

const BBCODE_BODIES: &[&str] = &[
    "[b]Benchmark update:[/b] Running on synthetic data with [i]mixed[/i] formatting works smoothly.\n[quote author=member_0001]Keep the topic list tight and scannable.[/quote]\n[code]cargo test --workspace[/code]",
    "[url=https://example.invalid/docs/setup]Setup notes[/url] are updated. Let us know if the [color=teal]pagination[/color] bar looks clean on mobile viewports.",
    "[list][*]Verify unread cutoffs[*]Check index usage[*]Run counter recalculation[/list]All steps completed in under two seconds.",
    "Legacy posts authored in [b]BBCode[/b] render directly through [code]bw-bbcode[/code] with strict tag sanitization and no lossy conversion.",
];

/// Populates PostgreSQL with 100% synthetic categories, boards, users, topics, and posts.
pub async fn seed_synthetic_forum(pool: &PgPool, cfg: SeedConfig) -> Result<SeedSummary, DbError> {
    let user_count = cfg.users.max(3);
    let post_target = cfg.posts.max(1);
    let mut rng = StdRng::seed_from_u64(cfg.seed);

    let (cat_ids, board_ids, staff_board_id) = ensure_taxonomy(pool).await?;
    let user_rows = ensure_users(pool, user_count).await?;

    let ctx = RenderContext::default();

    let md_rendered: Vec<(String, String)> = MD_BODIES
        .iter()
        .map(|b| {
            let out = render_markdown(b, &ctx);
            (out.html, out.plain_text)
        })
        .collect();
    let bb_rendered: Vec<(String, String)> = BBCODE_BODIES
        .iter()
        .map(|b| {
            let out = render_bbcode(b, &ctx, &[]);
            (out.html, out.plain_text)
        })
        .collect();

    // Average ~10 posts per topic while capping small seeds cleanly.
    let target_topics = (post_target / 10).clamp(1, post_target);
    let base_posts_per_topic = post_target / target_topics;
    let remainder = post_target % target_topics;

    let now = Utc::now();
    let total_span_secs = i64::try_from(post_target.max(100) * 60).unwrap_or(6_000_000);
    let mut next_ts_offset = total_span_secs;

    struct TopicSeedSpec {
        post_count: usize,
        board_id: i64,
        author_id: i64,
        author_name: String,
        title: String,
        slug: String,
        created_at: DateTime<Utc>,
        is_sticky: bool,
    }

    // Step 1: Batch insert topics.
    let mut topic_specs: Vec<TopicSeedSpec> = Vec::with_capacity(target_topics);
    for t_idx in 0..target_topics {
        let board_id = if t_idx % 25 == 0 {
            staff_board_id.0
        } else {
            let public_boards = &board_ids[..board_ids.len() - 1];
            public_boards[rng.gen_range(0..public_boards.len())]
        };
        let (author_id, ref author_name) = user_rows[rng.gen_range(0..user_rows.len())];
        let subj = TOPICS_SUBJECTS[t_idx % TOPICS_SUBJECTS.len()];
        let tag = TOPIC_TAGS[(t_idx / TOPICS_SUBJECTS.len()) % TOPIC_TAGS.len()];
        let title = format!("[{tag}] {subj} #{}", t_idx + 1);
        let slug = format!("topic-{tag}-{}", t_idx + 1);
        let p_cnt = base_posts_per_topic + usize::from(t_idx < remainder);
        let created_at = now - Duration::seconds(next_ts_offset);
        next_ts_offset = (next_ts_offset - 30).max(1);
        topic_specs.push(TopicSeedSpec {
            post_count: p_cnt,
            board_id,
            author_id,
            author_name: author_name.clone(),
            title,
            slug,
            created_at,
            is_sticky: t_idx % 40 == 0,
        });
    }

    let mut inserted_topics: Vec<(i64, i64, String, DateTime<Utc>, usize)> =
        Vec::with_capacity(target_topics);

    for chunk in topic_specs.chunks(1000) {
        let mut b_ids = Vec::with_capacity(chunk.len());
        let mut a_ids = Vec::with_capacity(chunk.len());
        let mut a_names = Vec::with_capacity(chunk.len());
        let mut titles = Vec::with_capacity(chunk.len());
        let mut slugs = Vec::with_capacity(chunk.len());
        let mut createds = Vec::with_capacity(chunk.len());
        let mut stickies = Vec::with_capacity(chunk.len());

        for spec in chunk {
            b_ids.push(spec.board_id);
            a_ids.push(spec.author_id);
            a_names.push(spec.author_name.clone());
            titles.push(spec.title.clone());
            slugs.push(spec.slug.clone());
            createds.push(spec.created_at);
            stickies.push(spec.is_sticky);
        }

        let rows: Vec<(i64,)> = sqlx::query_as(
            "INSERT INTO topics (
                board_id, author_id, author_name_snapshot, title, slug,
                is_sticky, last_post_at, created_at, updated_at
             )
             SELECT b_id, a_id, a_name, title, slug, sticky, created_at, created_at, created_at
             FROM UNNEST(
                 $1::bigint[], $2::bigint[], $3::text[], $4::text[],
                 $5::text[], $6::bool[], $7::timestamptz[]
             ) AS v(b_id, a_id, a_name, title, slug, sticky, created_at)
             RETURNING id",
        )
        .bind(&b_ids)
        .bind(&a_ids)
        .bind(&a_names)
        .bind(&titles)
        .bind(&slugs)
        .bind(&stickies)
        .bind(&createds)
        .fetch_all(pool)
        .await?;

        for ((tid,), spec) in rows.into_iter().zip(chunk.iter()) {
            inserted_topics.push((
                tid,
                spec.board_id,
                spec.title.clone(),
                spec.created_at,
                spec.post_count,
            ));
        }
    }

    // Step 2: Batch insert posts (with pre-rendered HTML & weighted search_tsv).
    const POST_BATCH: usize = 1000;
    let mut t_ids = Vec::with_capacity(POST_BATCH);
    let mut b_ids = Vec::with_capacity(POST_BATCH);
    let mut a_ids = Vec::with_capacity(POST_BATCH);
    let mut a_names = Vec::with_capacity(POST_BATCH);
    let mut subjects = Vec::with_capacity(POST_BATCH);
    let mut raws = Vec::with_capacity(POST_BATCH);
    let mut formats = Vec::with_capacity(POST_BATCH);
    let mut htmls = Vec::with_capacity(POST_BATCH);
    let mut plains = Vec::with_capacity(POST_BATCH);
    let mut createds = Vec::with_capacity(POST_BATCH);

    let mut posts_created = 0usize;
    let mut global_post_seq = 0usize;

    for (tid, bid, title, t_created, p_cnt) in &inserted_topics {
        for p_idx in 0..*p_cnt {
            let (aid, ref aname) = user_rows[rng.gen_range(0..user_rows.len())];
            let use_bbcode = rng.gen_bool(0.35);
            let (raw, html, plain, fmt) = if use_bbcode {
                let idx = global_post_seq % BBCODE_BODIES.len();
                (
                    BBCODE_BODIES[idx],
                    &bb_rendered[idx].0,
                    &bb_rendered[idx].1,
                    "smf_bbcode",
                )
            } else {
                let idx = global_post_seq % MD_BODIES.len();
                (
                    MD_BODIES[idx],
                    &md_rendered[idx].0,
                    &md_rendered[idx].1,
                    "markdown",
                )
            };

            let subj = if p_idx == 0 {
                title.clone()
            } else {
                format!("Re: {title}")
            };
            let post_time = *t_created + Duration::seconds(i64::try_from(p_idx * 45).unwrap_or(0));

            t_ids.push(*tid);
            b_ids.push(*bid);
            a_ids.push(aid);
            a_names.push(aname.clone());
            subjects.push(subj);
            raws.push(raw.to_string());
            formats.push(fmt.to_string());
            htmls.push(html.clone());
            plains.push(plain.clone());
            createds.push(post_time);

            posts_created += 1;
            global_post_seq += 1;

            if t_ids.len() >= POST_BATCH {
                flush_post_batch(
                    pool, &t_ids, &b_ids, &a_ids, &a_names, &subjects, &raws, &formats, &htmls,
                    &plains, &createds,
                )
                .await?;
                t_ids.clear();
                b_ids.clear();
                a_ids.clear();
                a_names.clear();
                subjects.clear();
                raws.clear();
                formats.clear();
                htmls.clear();
                plains.clear();
                createds.clear();
            }
        }
    }

    if !t_ids.is_empty() {
        flush_post_batch(
            pool, &t_ids, &b_ids, &a_ids, &a_names, &subjects, &raws, &formats, &htmls, &plains,
            &createds,
        )
        .await?;
    }

    ForumRepo::recalculate_all_counters(pool).await?;
    sqlx::query("ANALYZE categories, boards, topics, posts, users")
        .execute(pool)
        .await?;

    Ok(SeedSummary {
        categories_created: cat_ids.len(),
        boards_created: board_ids.len(),
        users_created: user_rows.len(),
        topics_created: inserted_topics.len(),
        posts_created,
        staff_board_id,
    })
}

#[allow(clippy::too_many_arguments)]
async fn flush_post_batch(
    pool: &PgPool,
    t_ids: &[i64],
    b_ids: &[i64],
    a_ids: &[i64],
    a_names: &[String],
    subjects: &[String],
    raws: &[String],
    formats: &[String],
    htmls: &[String],
    plains: &[String],
    createds: &[DateTime<Utc>],
) -> Result<(), DbError> {
    sqlx::query(
        "INSERT INTO posts (
            topic_id, board_id, author_id, author_name_snapshot,
            subject, body_raw, body_format, body_html_cache, render_version,
            created_at, search_tsv
         )
         SELECT v.tid, v.bid, v.aid, v.aname,
                v.subj, v.raw, v.fmt, v.html, 1,
                v.created_at,
                setweight(to_tsvector('english'::regconfig, COALESCE(v.subj, '')), 'A') ||
                setweight(to_tsvector('english'::regconfig, COALESCE(v.plain, '')), 'B')
         FROM UNNEST(
             $1::bigint[], $2::bigint[], $3::bigint[], $4::text[],
             $5::text[], $6::text[], $7::text[], $8::text[],
             $9::text[], $10::timestamptz[]
         ) AS v(tid, bid, aid, aname, subj, raw, fmt, html, plain, created_at)",
    )
    .bind(t_ids)
    .bind(b_ids)
    .bind(a_ids)
    .bind(a_names)
    .bind(subjects)
    .bind(raws)
    .bind(formats)
    .bind(htmls)
    .bind(plains)
    .bind(createds)
    .execute(pool)
    .await?;
    Ok(())
}

async fn ensure_taxonomy(pool: &PgPool) -> Result<(Vec<i64>, Vec<i64>, BoardId), DbError> {
    let existing_boards: Vec<i64> = sqlx::query_scalar("SELECT id FROM boards ORDER BY id ASC")
        .fetch_all(pool)
        .await?;
    if !existing_boards.is_empty() {
        let cat_ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM categories ORDER BY id ASC")
            .fetch_all(pool)
            .await?;
        let staff_id = existing_boards.last().copied().unwrap_or(1);
        return Ok((cat_ids, existing_boards, BoardId(staff_id)));
    }

    // Create a staff-only permission profile for the restricted board.
    let staff_profile_id: i64 = sqlx::query_scalar(
        "INSERT INTO permission_profiles (name, is_system)
         VALUES ('Staff Only', FALSE)
         ON CONFLICT DO NOTHING
         RETURNING id",
    )
    .fetch_optional(pool)
    .await?
    .unwrap_or(1);

    if staff_profile_id != 1 {
        sqlx::query(
            "INSERT INTO board_permissions (profile_id, group_id, permission_key, effect)
             VALUES
                 ($1, -1, 'board.view', 'deny'),
                 ($1, 0, 'board.view', 'deny'),
                 ($1, 2, 'board.view', 'allow'),
                 ($1, 2, 'topic.create', 'allow'),
                 ($1, 2, 'post.reply', 'allow')
             ON CONFLICT DO NOTHING",
        )
        .bind(staff_profile_id)
        .execute(pool)
        .await?;
    }

    let cats_spec = [
        ("Community & News", "community-news", 10),
        ("Engineering & Systems", "engineering-systems", 20),
        ("Showcase & Builds", "showcase-builds", 30),
        ("Staff Operations", "staff-operations", 40),
    ];

    let mut cat_ids = Vec::with_capacity(cats_spec.len());
    for (name, slug, sort_order) in cats_spec {
        let cat = ForumRepo::create_category(pool, name, slug, sort_order).await?;
        cat_ids.push(cat.id);
    }

    let mut board_ids = Vec::new();
    let b1 = ForumRepo::create_board(
        pool,
        bw_core::types::CategoryId(cat_ids[0]),
        None,
        1,
        "Announcements",
        "announcements",
        "Release notes, maintenance schedules, and community updates.",
        10,
        true,
    )
    .await?;
    board_ids.push(b1.id);

    let b2 = ForumRepo::create_board(
        pool,
        bw_core::types::CategoryId(cat_ids[0]),
        None,
        1,
        "General Discussion",
        "general-discussion",
        "Open conversation for forum members.",
        20,
        true,
    )
    .await?;
    board_ids.push(b2.id);

    let b3 = ForumRepo::create_board(
        pool,
        bw_core::types::CategoryId(cat_ids[0]),
        Some(BoardId(b2.id)),
        1,
        "Off-Topic Lounge",
        "off-topic-lounge",
        "Casual threads (does not increment user post counts).",
        25,
        false,
    )
    .await?;
    board_ids.push(b3.id);

    let b4 = ForumRepo::create_board(
        pool,
        bw_core::types::CategoryId(cat_ids[1]),
        None,
        1,
        "PostgreSQL & Storage",
        "postgres-storage",
        "Query tuning, schema design, and backup verification.",
        10,
        true,
    )
    .await?;
    board_ids.push(b4.id);

    let b5 = ForumRepo::create_board(
        pool,
        bw_core::types::CategoryId(cat_ids[1]),
        None,
        1,
        "Rust & Web Architecture",
        "rust-web",
        "Server-rendered HTML, HTMX, and clean-room parsers.",
        20,
        true,
    )
    .await?;
    board_ids.push(b5.id);

    let b6 = ForumRepo::create_board(
        pool,
        bw_core::types::CategoryId(cat_ids[1]),
        Some(BoardId(b5.id)),
        1,
        "Themes & CSS",
        "themes-css",
        "Classic palettes, Amber CRT themes, and typography.",
        25,
        true,
    )
    .await?;
    board_ids.push(b6.id);

    let b7 = ForumRepo::create_board(
        pool,
        bw_core::types::CategoryId(cat_ids[2]),
        None,
        1,
        "Hardware & Homelabs",
        "hardware-homelabs",
        "Workstation builds, rack gear, and quiet cooling setups.",
        10,
        true,
    )
    .await?;
    board_ids.push(b7.id);

    let b8 = ForumRepo::create_board(
        pool,
        bw_core::types::CategoryId(cat_ids[2]),
        None,
        1,
        "Retro Terminals",
        "retro-terminals",
        "Amber monitors, mechanical switches, and serial consoles.",
        20,
        true,
    )
    .await?;
    board_ids.push(b8.id);

    let b9 = ForumRepo::create_board(
        pool,
        bw_core::types::CategoryId(cat_ids[3]),
        None,
        staff_profile_id,
        "Staff Private Lounge",
        "staff-lounge",
        "Internal moderation discussion restricted to staff.",
        10,
        false,
    )
    .await?;
    board_ids.push(b9.id);

    Ok((cat_ids, board_ids, BoardId(b9.id)))
}

async fn ensure_users(pool: &PgPool, count: usize) -> Result<Vec<(i64, String)>, DbError> {
    let existing: Vec<(i64, String)> =
        sqlx::query_as("SELECT id, display_name FROM users ORDER BY id ASC")
            .fetch_all(pool)
            .await?;
    if !existing.is_empty() {
        return Ok(existing);
    }

    // Hash one synthetic dev password once so creating N synthetic users stays instantaneous.
    let dummy_pw = Zeroizing::new("synthetic-dev-password".to_string());
    let dummy_hash = hash_password(&dummy_pw, Argon2Config::default())
        .map_err(|e| DbError::InvalidInput(e.to_string()))?;

    let mut usernames = Vec::with_capacity(count);
    let mut display_names = Vec::with_capacity(count);
    let mut emails = Vec::with_capacity(count);
    let mut hashes = Vec::with_capacity(count);
    let mut groups = Vec::with_capacity(count);

    for i in 0..count {
        if i == 0 {
            usernames.push("admin".to_string());
            display_names.push("Site Admin".to_string());
            emails.push("admin@example.invalid".to_string());
            hashes.push(dummy_hash.clone());
            groups.push(1i64);
        } else if i == 1 {
            usernames.push("moderator".to_string());
            display_names.push("Forum Moderator".to_string());
            emails.push("moderator@example.invalid".to_string());
            hashes.push(dummy_hash.clone());
            groups.push(2i64);
        } else {
            let num = i - 1;
            usernames.push(format!("member_{num:04}"));
            display_names.push(format!("Member {num:04}"));
            emails.push(format!("member_{num:04}@example.invalid"));
            hashes.push(dummy_hash.clone());
            groups.push(0i64);
        }
    }

    let rows: Vec<(i64, String)> = sqlx::query_as(
        "INSERT INTO users (
            username, display_name, email, password_hash, password_scheme,
            status, primary_group_id
         )
         SELECT u, d, e, h, 'argon2id', 'active', g
         FROM UNNEST($1::text[], $2::text[], $3::text[], $4::text[], $5::bigint[])
              AS v(u, d, e, h, g)
         RETURNING id, display_name",
    )
    .bind(&usernames)
    .bind(&display_names)
    .bind(&emails)
    .bind(&hashes)
    .bind(&groups)
    .fetch_all(pool)
    .await?;

    Ok(rows)
}
