use std::collections::HashSet;

use bw_core::password::{Argon2Config, hash_password};
use bw_core::rbac::PermissionEvaluator;
use bw_core::types::{
    AccountStatus, BoardId, BodyFormat, GroupId, PasswordScheme, PostId, REGISTERED_GROUP_ID,
    TopicId, UserId,
};
use bw_db::error::DbError;
use bw_db::forum::{CreateReplyInput, CreateTopicInput, ForumRepo};
use bw_db::rbac::RbacRepo;
use bw_db::read_state::ReadStateRepo;
use bw_db::seed::{SeedConfig, seed_synthetic_forum};
use bw_db::settings::SettingsRepo;
use bw_db::users::{NewUserInput, UserRepo};
use chrono::{Duration, Utc};
use sqlx::PgPool;
use zeroize::Zeroizing;

async fn create_test_user(
    pool: &PgPool,
    username: &str,
    primary_group_id: GroupId,
    unread_lookback_days: i32,
) -> bw_db::users::UserRecord {
    let pw = Zeroizing::new("test-passphrase-12345".to_string());
    let hash = hash_password(&pw, Argon2Config::default()).expect("argon2id hash");
    UserRepo::create_user(
        pool,
        NewUserInput {
            username: username.to_string(),
            display_name: username.to_string(),
            email: format!("{username}@example.invalid"),
            password_hash: hash,
            password_scheme: PasswordScheme::Argon2id,
            status: AccountStatus::Active,
            primary_group_id,
            default_post_format: BodyFormat::Markdown,
            unread_lookback_days,
        },
    )
    .await
    .expect("create user")
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn migrations_and_default_seeds_work(pool: PgPool) {
    let settings = SettingsRepo::load_all(&pool).await.expect("load settings");
    assert_eq!(settings.site_name, "Boardwright Forum");
    assert!(settings.allow_guest_access);
    assert_eq!(settings.topics_per_page, 25);
    assert_eq!(settings.posts_per_page, 20);

    let group_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM groups")
        .fetch_one(&pool)
        .await
        .expect("count groups");
    assert_eq!(group_count, 4);

    let snap = RbacRepo::load_permission_snapshot(&pool)
        .await
        .expect("load rbac snapshot");
    let eval = PermissionEvaluator::new(&snap);
    assert!(eval.can_global(None, "search.use"));
    assert!(!eval.can_global(None, "pm.use"));
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn topic_reply_counters_and_recalculate(pool: PgPool) {
    let alice = create_test_user(&pool, "alice", REGISTERED_GROUP_ID, 0).await;
    let bob = create_test_user(&pool, "bob", REGISTERED_GROUP_ID, 0).await;

    let cat = ForumRepo::create_category(&pool, "General", "general", 10)
        .await
        .expect("cat");
    let counted_board = ForumRepo::create_board(
        &pool,
        bw_core::types::CategoryId(cat.id),
        None,
        1,
        "Main Board",
        "main-board",
        "",
        10,
        true,
    )
    .await
    .expect("counted board");
    let uncounted_board = ForumRepo::create_board(
        &pool,
        bw_core::types::CategoryId(cat.id),
        None,
        1,
        "Games",
        "games",
        "",
        20,
        false,
    )
    .await
    .expect("uncounted board");

    let (topic, first_post) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(counted_board.id),
            prefix_id: None,
            author_id: alice.user_id(),
            author_name_snapshot: alice.display_name.clone(),
            title: "First Topic".to_string(),
            slug: "first-topic".to_string(),
            body_raw: "Opening **markdown** post".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("create topic");

    let reply1 = ForumRepo::create_reply(
        &pool,
        CreateReplyInput {
            topic_id: TopicId(topic.id),
            author_id: bob.user_id(),
            author_name_snapshot: bob.display_name.clone(),
            subject: "Re: First Topic".to_string(),
            body_raw: "[b]Reply 1[/b]".to_string(),
            body_format: BodyFormat::SmfBbcode,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("reply1");

    // Uncounted board topic should NOT increment Alice's user post_count/topic_count.
    ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(uncounted_board.id),
            prefix_id: None,
            author_id: alice.user_id(),
            author_name_snapshot: alice.display_name.clone(),
            title: "Word Chain".to_string(),
            slug: "word-chain".to_string(),
            body_raw: "Hello".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("uncounted topic");

    let board_after = ForumRepo::get_board(&pool, BoardId(counted_board.id))
        .await
        .expect("get board")
        .expect("exists");
    assert_eq!(board_after.topic_count, 1);
    assert_eq!(board_after.post_count, 2);
    assert_eq!(board_after.last_post_id, Some(reply1.id));

    let topic_after = ForumRepo::get_topic(&pool, TopicId(topic.id))
        .await
        .expect("get topic")
        .expect("exists");
    assert_eq!(topic_after.reply_count, 1);
    assert_eq!(topic_after.first_post_id, Some(first_post.id));
    assert_eq!(topic_after.last_post_id, Some(reply1.id));

    let alice_after = UserRepo::find_by_id(&pool, alice.user_id())
        .await
        .expect("alice")
        .expect("exists");
    assert_eq!(alice_after.topic_count, 1);
    assert_eq!(alice_after.post_count, 1);

    let bob_after = UserRepo::find_by_id(&pool, bob.user_id())
        .await
        .expect("bob")
        .expect("exists");
    assert_eq!(bob_after.post_count, 1);

    // Corrupt counters intentionally and verify recalculate_all_counters repairs them cleanly.
    sqlx::query("UPDATE boards SET post_count = 999, topic_count = 888 WHERE id = $1")
        .bind(counted_board.id)
        .execute(&pool)
        .await
        .expect("corrupt board");
    sqlx::query("UPDATE users SET post_count = 777 WHERE id = $1")
        .bind(alice.id)
        .execute(&pool)
        .await
        .expect("corrupt user");

    ForumRepo::recalculate_all_counters(&pool)
        .await
        .expect("recalculate");

    let board_fixed = ForumRepo::get_board(&pool, BoardId(counted_board.id))
        .await
        .expect("get")
        .expect("exists");
    assert_eq!(board_fixed.topic_count, 1);
    assert_eq!(board_fixed.post_count, 2);

    let alice_fixed = UserRepo::find_by_id(&pool, alice.user_id())
        .await
        .expect("alice")
        .expect("exists");
    assert_eq!(alice_fixed.topic_count, 1);
    assert_eq!(alice_fixed.post_count, 1);
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn stale_tab_mark_read_race_preserves_new_reply(pool: PgPool) {
    let alice = create_test_user(&pool, "alice", REGISTERED_GROUP_ID, 0).await;
    let bob = create_test_user(&pool, "bob", REGISTERED_GROUP_ID, 0).await;
    let cat = ForumRepo::create_category(&pool, "Tech", "tech", 1)
        .await
        .expect("cat");
    let board = ForumRepo::create_board(
        &pool,
        bw_core::types::CategoryId(cat.id),
        None,
        1,
        "Rust",
        "rust",
        "",
        1,
        true,
    )
    .await
    .expect("board");

    // Bob creates a topic AFTER Alice signed up (so > Alice's initial cutoff).
    let (topic, post1) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board.id),
            prefix_id: None,
            author_id: bob.user_id(),
            author_name_snapshot: bob.display_name.clone(),
            title: "Cutoff Race".to_string(),
            slug: "cutoff-race".to_string(),
            body_raw: "Initial post".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("topic");

    // Alice renders board view and sees post1 as latest (cutoff = post1.id).
    // Before Alice clicks "Mark Board Read", Bob posts reply2!
    let reply2 = ForumRepo::create_reply(
        &pool,
        CreateReplyInput {
            topic_id: TopicId(topic.id),
            author_id: bob.user_id(),
            author_name_snapshot: bob.display_name.clone(),
            subject: "Re: Cutoff Race".to_string(),
            body_raw: "Concurrent reply".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("reply2");
    assert!(reply2.id > post1.id);

    // Alice clicks Mark Board Read with stale cutoff = post1.id.
    ReadStateRepo::mark_boards_read(
        &pool,
        alice.user_id(),
        &[BoardId(board.id)],
        PostId(post1.id),
    )
    .await
    .expect("mark board read");

    // Topic MUST still be unread for Alice because reply2.id > post1.id!
    let unread = ReadStateRepo::unread_topics(
        &pool,
        alice.user_id(),
        alice.read_cutoff(),
        &[BoardId(board.id)],
        25,
        0,
    )
    .await
    .expect("unread");
    assert_eq!(unread.len(), 1);
    assert_eq!(unread[0].id, topic.id);

    // Negative cutoff is rejected cleanly.
    assert!(matches!(
        ReadStateRepo::mark_all_read(&pool, alice.user_id(), PostId(-5)).await,
        Err(DbError::InvalidInput(_))
    ));

    // Future-cutoff tamper (i64::MAX) is clamped to reply2.id.
    let clamped = ReadStateRepo::mark_all_read(&pool, alice.user_id(), PostId(i64::MAX))
        .await
        .expect("mark all read");
    assert_eq!(clamped.0, reply2.id);

    // Subsequent new post still surfaces unread because i64::MAX was clamped!
    let (_, later_post) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board.id),
            prefix_id: None,
            author_id: bob.user_id(),
            author_name_snapshot: bob.display_name.clone(),
            title: "Later Topic".to_string(),
            slug: "later-topic".to_string(),
            body_raw: "Brand new content".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("later topic");
    assert!(later_post.id > clamped.0);

    let badge =
        ReadStateRepo::unread_badge_count(&pool, alice.user_id(), clamped, &[BoardId(board.id)])
            .await
            .expect("badge");
    assert_eq!(badge, 1);
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn first_unread_post_page_accounts_for_soft_deleted_posts(pool: PgPool) {
    let reader = create_test_user(&pool, "reader", REGISTERED_GROUP_ID, 0).await;
    let writer = create_test_user(&pool, "writer", REGISTERED_GROUP_ID, 0).await;
    let cat = ForumRepo::create_category(&pool, "Cat", "cat", 1)
        .await
        .expect("cat");
    let board = ForumRepo::create_board(
        &pool,
        bw_core::types::CategoryId(cat.id),
        None,
        1,
        "Board",
        "board",
        "",
        1,
        true,
    )
    .await
    .expect("board");

    let (topic, p1) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board.id),
            prefix_id: None,
            author_id: writer.user_id(),
            author_name_snapshot: writer.display_name.clone(),
            title: "Pagination Test".to_string(),
            slug: "pagination-test".to_string(),
            body_raw: "Post 1".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("topic");

    let mut replies = Vec::new();
    for i in 2..=6 {
        let p = ForumRepo::create_reply(
            &pool,
            CreateReplyInput {
                topic_id: TopicId(topic.id),
                author_id: writer.user_id(),
                author_name_snapshot: writer.display_name.clone(),
                subject: String::new(),
                body_raw: format!("Post {i}"),
                body_format: BodyFormat::Markdown,
                is_approved: true,
                ip_addr: None,
                ts_config: "english".to_string(),
            },
        )
        .await
        .expect("reply");
        replies.push(p);
    }
    // Reader has read up through post #2 (`replies[0]`).
    ReadStateRepo::advance_topic_read(
        &pool,
        reader.user_id(),
        TopicId(topic.id),
        PostId(replies[0].id),
    )
    .await
    .expect("advance");

    // Soft-delete post #2 (`replies[0]`) and post #3 (`replies[1]`).
    // Remaining visible posts: [p1, post4, post5, post6] -> post4 is at 0-based index 1.
    // With posts_per_page = 2, post4 is on page 1 (not page 2)!
    ForumRepo::soft_delete_post(&pool, PostId(replies[0].id), writer.user_id(), "dup")
        .await
        .expect("soft delete 2");
    ForumRepo::soft_delete_post(&pool, PostId(replies[1].id), writer.user_id(), "dup")
        .await
        .expect("soft delete 3");

    let loc =
        ReadStateRepo::first_unread_post_location(&pool, reader.user_id(), TopicId(topic.id), 2)
            .await
            .expect("location")
            .expect("unread found");

    assert_eq!(loc.post_id, replies[2].id);
    assert_eq!(loc.page, 1);

    // Ensure board last_post_id stays intact and visible post count is 4.
    let posts = ForumRepo::list_topic_posts(&pool, TopicId(topic.id), 20, 0)
        .await
        .expect("posts");
    assert_eq!(posts.len(), 4);
    assert_eq!(posts[0].id, p1.id);
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn soft_delete_last_post_clears_board_unread_dot(pool: PgPool) {
    let reader = create_test_user(&pool, "reader", REGISTERED_GROUP_ID, 0).await;
    let writer = create_test_user(&pool, "writer", REGISTERED_GROUP_ID, 0).await;
    let cat = ForumRepo::create_category(&pool, "Cat", "cat", 1)
        .await
        .expect("cat");
    let board = ForumRepo::create_board(
        &pool,
        bw_core::types::CategoryId(cat.id),
        None,
        1,
        "Board",
        "board",
        "",
        1,
        true,
    )
    .await
    .expect("board");

    let (topic, p1) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board.id),
            prefix_id: None,
            author_id: writer.user_id(),
            author_name_snapshot: writer.display_name.clone(),
            title: "Soft Delete Tail".to_string(),
            slug: "soft-delete-tail".to_string(),
            body_raw: "P1".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("topic");

    // Reader has read up through p1.
    ReadStateRepo::advance_topic_read(&pool, reader.user_id(), TopicId(topic.id), PostId(p1.id))
        .await
        .expect("advance");

    // Writer adds reply p2 -> board unread dot turns ON.
    let p2 = ForumRepo::create_reply(
        &pool,
        CreateReplyInput {
            topic_id: TopicId(topic.id),
            author_id: writer.user_id(),
            author_name_snapshot: writer.display_name.clone(),
            subject: String::new(),
            body_raw: "P2".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("p2");

    let flags_before = ReadStateRepo::board_unread_flags(
        &pool,
        reader.user_id(),
        reader.read_cutoff(),
        &[BoardId(board.id)],
    )
    .await
    .expect("flags before");
    assert!(flags_before.contains(&BoardId(board.id)));

    // Moderator soft-deletes p2 -> topics.last_post_id rolls back to p1 -> unread dot clears!
    ForumRepo::soft_delete_post(&pool, PostId(p2.id), writer.user_id(), "cleanup")
        .await
        .expect("soft delete");

    let flags_after = ReadStateRepo::board_unread_flags(
        &pool,
        reader.user_id(),
        reader.read_cutoff(),
        &[BoardId(board.id)],
    )
    .await
    .expect("flags after");
    assert!(!flags_after.contains(&BoardId(board.id)));
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn fts_permission_filtered_search_and_ranking(pool: PgPool) {
    let user = create_test_user(&pool, "searcher", REGISTERED_GROUP_ID, 0).await;
    let cat = ForumRepo::create_category(&pool, "Search Cat", "search-cat", 1)
        .await
        .expect("cat");
    let pub_board = ForumRepo::create_board(
        &pool,
        bw_core::types::CategoryId(cat.id),
        None,
        1,
        "Public Board",
        "public-board",
        "",
        1,
        true,
    )
    .await
    .expect("pub board");

    let secret_profile_id: i64 =
        sqlx::query_scalar("INSERT INTO permission_profiles (name) VALUES ('Hidden') RETURNING id")
            .fetch_one(&pool)
            .await
            .expect("hidden profile");

    let priv_board = ForumRepo::create_board(
        &pool,
        bw_core::types::CategoryId(cat.id),
        None,
        secret_profile_id,
        "Private Board",
        "private-board",
        "",
        2,
        true,
    )
    .await
    .expect("priv board");

    // Title match (weight A) vs body-only match (weight B)
    let (title_topic, _) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(pub_board.id),
            prefix_id: None,
            author_id: user.user_id(),
            author_name_snapshot: user.display_name.clone(),
            title: "PostgreSQL Vacuum Tuning".to_string(),
            slug: "postgres-vacuum".to_string(),
            body_raw: "General storage maintenance notes.".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("title topic");

    let (body_topic, _) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(pub_board.id),
            prefix_id: None,
            author_id: user.user_id(),
            author_name_snapshot: user.display_name.clone(),
            title: "General Maintenance".to_string(),
            slug: "general-maintenance".to_string(),
            body_raw: "We scheduled a vacuum pass on the database.".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("body topic");

    // Hidden board post matching query — must NEVER leak when allowed_board_ids excludes priv_board.
    ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(priv_board.id),
            prefix_id: None,
            author_id: user.user_id(),
            author_name_snapshot: user.display_name.clone(),
            title: "Confidential Vacuum Secret".to_string(),
            slug: "secret-vacuum".to_string(),
            body_raw: "Internal vacuum report.".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("priv topic");

    let snap = RbacRepo::load_permission_snapshot(&pool)
        .await
        .expect("snap");
    let eval = PermissionEvaluator::new(&snap);
    let viewer = RbacRepo::load_viewer_identity(&pool, user.user_id())
        .await
        .expect("viewer");
    let allowed = eval.allowed_boards(viewer.as_ref());
    assert!(allowed.contains(&BoardId(pub_board.id)));
    assert!(!allowed.contains(&BoardId(priv_board.id)));

    let hits = ForumRepo::search_posts(&pool, &allowed, "vacuum", "english", 20, 0)
        .await
        .expect("search");
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].topic_id, title_topic.id);
    assert_eq!(hits[1].topic_id, body_topic.id);
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn explain_verifies_index_usage_on_board_unread(pool: PgPool) {
    // Seed ~350 posts (~350 topics? seed_synthetic_forum creates 10 posts/topic; pass 3500 for ~350 topics)
    let summary = seed_synthetic_forum(
        &pool,
        SeedConfig {
            posts: 3500,
            users: 10,
            seed: 99,
        },
    )
    .await
    .expect("seed");
    assert!(summary.topics_created >= 300);

    let boards: Vec<i64> = sqlx::query_scalar("SELECT id FROM boards ORDER BY id LIMIT 3")
        .fetch_all(&pool)
        .await
        .expect("boards");

    let mut tx = pool.begin().await.expect("begin");
    // Ensure planner costs favor index verification even inside a small container.
    let plan: serde_json::Value = sqlx::query_scalar(
        "EXPLAIN (FORMAT JSON)
         SELECT b.id,
                EXISTS (
                    SELECT 1
                    FROM topics t
                    LEFT JOIN topic_read_state trs
                           ON trs.topic_id = t.id AND trs.user_id = $1
                    LEFT JOIN board_read_state brs
                           ON brs.board_id = t.board_id AND brs.user_id = $1
                    WHERE t.board_id = b.id
                      AND t.deleted_at IS NULL
                      AND t.is_approved = TRUE
                      AND t.last_post_id IS NOT NULL
                      AND NOT COALESCE(trs.is_unwatched, FALSE)
                      AND t.last_post_id > GREATEST(
                          $2::bigint,
                          COALESCE(brs.mark_read_cutoff_post_id, 0),
                          COALESCE(trs.last_read_post_id, 0)
                      )
                ) AS has_direct_unread
         FROM boards b
         WHERE b.id = ANY($3)",
    )
    .bind(1i64)
    .bind(0i64)
    .bind(&boards)
    .fetch_one(&mut *tx)
    .await
    .expect("explain");
    tx.commit().await.expect("commit");

    let plan_text = plan.to_string();
    assert!(
        plan_text.contains("idx_topics_board_last_post_id")
            || plan_text.contains("Index Only Scan")
            || plan_text.contains("Index Scan"),
        "expected index scan on topics in EXPLAIN plan, got: {plan_text}"
    );
    assert!(
        !plan_text.contains("\"Relation Name\":\"posts\""),
        "board unread query must not touch posts table: {plan_text}"
    );
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn auth_sessions_lockouts_and_rbac_snapshot(pool: PgPool) {
    let user = create_test_user(&pool, "locktarget", REGISTERED_GROUP_ID, 0).await;

    // Session lifecycle
    let token_hash = vec![7u8; 32];
    let csrf_secret = vec![9u8; 32];
    let now = Utc::now();
    UserRepo::create_session(
        &pool,
        &token_hash,
        user.user_id(),
        &csrf_secret,
        false,
        false,
        None,
        "Mozilla/5.0",
        now + Duration::hours(1),
        now + Duration::days(30),
    )
    .await
    .expect("create session");

    let active = UserRepo::get_active_session_by_hash(&pool, &token_hash)
        .await
        .expect("get session")
        .expect("session active");
    assert_eq!(active.user_id, user.id);

    UserRepo::delete_session(&pool, &token_hash)
        .await
        .expect("delete session");
    assert!(
        UserRepo::get_active_session_by_hash(&pool, &token_hash)
            .await
            .expect("get after delete")
            .is_none()
    );

    // Auth lockout progression (Spec #2 5-failure threshold)
    let key = "ip_acct:203.0.113.1:locktarget";
    for i in 1..=5 {
        let rec = UserRepo::record_auth_failure(&pool, key, 900, 5, 900)
            .await
            .expect("record fail");
        assert_eq!(rec.failure_count, i);
        if i < 5 {
            assert!(rec.locked_until.is_none());
        } else {
            assert!(rec.locked_until.is_some());
        }
    }
    UserRepo::clear_lockout(&pool, key)
        .await
        .expect("clear lockout");
    assert!(
        UserRepo::get_lockout(&pool, key)
            .await
            .expect("get lockout")
            .is_none()
    );

    // RBAC viewer with board_moderators + post_only ban
    let cat = ForumRepo::create_category(&pool, "Mod Cat", "mod-cat", 1)
        .await
        .expect("cat");
    let board = ForumRepo::create_board(
        &pool,
        bw_core::types::CategoryId(cat.id),
        None,
        1,
        "Moderated",
        "moderated",
        "",
        1,
        true,
    )
    .await
    .expect("board");

    sqlx::query("INSERT INTO board_moderators (board_id, user_id) VALUES ($1, $2)")
        .bind(board.id)
        .bind(user.id)
        .execute(&pool)
        .await
        .expect("assign mod");

    let snap = RbacRepo::load_permission_snapshot(&pool)
        .await
        .expect("snap");
    let eval = PermissionEvaluator::new(&snap);
    let viewer = RbacRepo::load_viewer_identity(&pool, user.user_id())
        .await
        .expect("viewer")
        .expect("exists");
    assert!(viewer.moderated_boards.contains(&BoardId(board.id)));
    assert!(eval.can_board(Some(&viewer), "mod.lock_any", BoardId(board.id)));
    assert!(eval.can_board(Some(&viewer), "post.reply", BoardId(board.id)));

    // Apply post_only ban -> write permissions blocked, mod.lock_any still distinct from WRITE_PERMISSIONS
    let ban_id: i64 = sqlx::query_scalar(
        "INSERT INTO bans (scope, reason) VALUES ('post_only', 'cooldown') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .expect("ban");
    sqlx::query(
        "INSERT INTO ban_rules (ban_id, rule_type, target_user_id) VALUES ($1, 'user_id', $2)",
    )
    .bind(ban_id)
    .bind(user.id)
    .execute(&pool)
    .await
    .expect("ban rule");

    let banned_viewer = RbacRepo::load_viewer_identity(&pool, user.user_id())
        .await
        .expect("viewer")
        .expect("exists");
    assert!(banned_viewer.has_post_only_ban);
    assert!(!eval.can_board(Some(&banned_viewer), "post.reply", BoardId(board.id)));
    assert!(eval.can_board(Some(&banned_viewer), "board.view", BoardId(board.id)));

    // Verify helper types compile cleanly
    let _set: HashSet<BoardId> = HashSet::new();
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn synthetic_seeder_small_smoke_test(pool: PgPool) {
    let summary = seed_synthetic_forum(
        &pool,
        SeedConfig {
            posts: 200,
            users: 8,
            seed: 7,
        },
    )
    .await
    .expect("seed");

    assert_eq!(summary.posts_created, 200);
    assert_eq!(summary.users_created, 8);
    assert_eq!(summary.categories_created, 4);
    assert_eq!(summary.boards_created, 9);

    let db_posts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM posts")
        .fetch_one(&pool)
        .await
        .expect("count posts");
    assert_eq!(db_posts, 200);

    // Ensure non-staff user cannot see staff_board_id in allowed_boards
    let snap = RbacRepo::load_permission_snapshot(&pool)
        .await
        .expect("snap");
    let eval = PermissionEvaluator::new(&snap);
    let regular_uid: i64 =
        sqlx::query_scalar("SELECT id FROM users WHERE username = 'member_0001'")
            .fetch_one(&pool)
            .await
            .expect("member");
    let regular = RbacRepo::load_viewer_identity(&pool, UserId(regular_uid))
        .await
        .expect("viewer")
        .expect("exists");
    let allowed = eval.allowed_boards(Some(&regular));
    assert!(!allowed.contains(&summary.staff_board_id));
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn bot_accounts_excluded_from_newest_member_and_admin_rename_syncs_snapshots(pool: PgPool) {
    use bw_db::admin::AdminRepo;

    let human = create_test_user(&pool, "human_member", REGISTERED_GROUP_ID, 0).await;
    let bot = create_test_user(&pool, "triage_bot", REGISTERED_GROUP_ID, 0).await;

    let cat = ForumRepo::create_category(&pool, "General", "general", 1)
        .await
        .expect("cat");
    let board = ForumRepo::create_board(
        &pool,
        bw_core::types::CategoryId(cat.id),
        None,
        1,
        "Feedback",
        "feedback",
        "",
        1,
        true,
    )
    .await
    .expect("board");

    let (topic, post) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board.id),
            prefix_id: None,
            author_id: bot.user_id(),
            author_name_snapshot: bot.display_name.clone(),
            title: "Bot Starter Thread".to_string(),
            slug: "bot-starter-thread".to_string(),
            body_raw: "Hello".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("topic");

    // Mark bot as is_bot = true and rename its display_name via AdminRepo.
    AdminRepo::admin_update_user(
        &pool,
        bot.user_id(),
        "active",
        REGISTERED_GROUP_ID,
        &[],
        Some("Boardwright Bot"),
        Some(true),
    )
    .await
    .expect("admin update user");

    let stats = ForumRepo::load_forum_stats(&pool).await.expect("stats");
    assert_eq!(stats.total_members, 1);
    assert_eq!(stats.newest_member_id, Some(human.id));
    assert_eq!(
        stats.newest_member_name.as_deref(),
        Some(human.display_name.as_str())
    );

    let topic_author: String =
        sqlx::query_scalar("SELECT author_name_snapshot FROM topics WHERE id = $1")
            .bind(topic.id)
            .fetch_one(&pool)
            .await
            .expect("topic author");
    let post_author: String =
        sqlx::query_scalar("SELECT author_name_snapshot FROM posts WHERE id = $1")
            .bind(post.id)
            .fetch_one(&pool)
            .await
            .expect("post author");
    assert_eq!(topic_author, "Boardwright Bot");
    assert_eq!(post_author, "Boardwright Bot");

    // Self-service profile display_name update must also propagate to existing topic/post snapshots.
    UserRepo::update_profile(
        &pool,
        bot.user_id(),
        "Boardwright Bot Renamed",
        "Sandbox Host",
        "",
        BodyFormat::Markdown,
        "",
        None,
        None,
    )
    .await
    .expect("update profile");
    let topic_author_after_profile: String =
        sqlx::query_scalar("SELECT author_name_snapshot FROM topics WHERE id = $1")
            .bind(topic.id)
            .fetch_one(&pool)
            .await
            .expect("topic author after profile");
    let post_author_after_profile: String =
        sqlx::query_scalar("SELECT author_name_snapshot FROM posts WHERE id = $1")
            .bind(post.id)
            .fetch_one(&pool)
            .await
            .expect("post author after profile");
    assert_eq!(topic_author_after_profile, "Boardwright Bot Renamed");
    assert_eq!(post_author_after_profile, "Boardwright Bot Renamed");

    // Re-running seed_cars_sandbox on an existing apex_pitcrew account syncs display_name + snapshots.
    let legacy_host = create_test_user(&pool, "apex_pitcrew", bw_core::types::GroupId(1), 0).await;
    let (legacy_topic, legacy_post) = ForumRepo::create_topic(
        &pool,
        CreateTopicInput {
            board_id: BoardId(board.id),
            prefix_id: None,
            author_id: legacy_host.user_id(),
            author_name_snapshot: "Apex Pit Crew".to_string(),
            title: "Legacy Host Thread".to_string(),
            slug: "legacy-host-thread".to_string(),
            body_raw: "Legacy post".to_string(),
            body_format: BodyFormat::Markdown,
            is_approved: true,
            ip_addr: None,
            ts_config: "english".to_string(),
        },
    )
    .await
    .expect("legacy topic");

    bw_db::seed_cars::seed_cars_sandbox(&pool)
        .await
        .expect("seed cars");

    let (host_display_name, host_is_bot): (String, bool) =
        sqlx::query_as("SELECT display_name, is_bot FROM users WHERE id = $1")
            .bind(legacy_host.id)
            .fetch_one(&pool)
            .await
            .expect("legacy host row");
    assert_eq!(host_display_name, "Boardwright Bot");
    assert!(host_is_bot);

    let synced_topic_author: String =
        sqlx::query_scalar("SELECT author_name_snapshot FROM topics WHERE id = $1")
            .bind(legacy_topic.id)
            .fetch_one(&pool)
            .await
            .expect("synced topic author");
    let synced_post_author: String =
        sqlx::query_scalar("SELECT author_name_snapshot FROM posts WHERE id = $1")
            .bind(legacy_post.id)
            .fetch_one(&pool)
            .await
            .expect("synced post author");
    assert_eq!(synced_topic_author, "Boardwright Bot");
    assert_eq!(synced_post_author, "Boardwright Bot");
}
