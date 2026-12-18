//! End-to-end CLI binary integration tests invoking the compiled `boardwright` executable.

use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use sqlx::PgPool;
use tempfile::TempDir;
use url::Url;

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_boardwright")
}

fn themes_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("themes")
}

async fn isolated_db_url(pool: &PgPool) -> String {
    let base = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set for sqlx::test");
    let db_name: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(pool)
        .await
        .expect("current_database");
    let mut parsed = Url::parse(&base).expect("parse DATABASE_URL");
    parsed.set_path(&format!("/{db_name}"));
    parsed.to_string()
}

fn reserve_free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().expect("local_addr").port()
}

#[test]
fn cli_help_status_and_invalid_subcommand_exit_codes() {
    let help = Command::new(bin_path())
        .arg("--help")
        .output()
        .expect("run --help");
    assert!(help.status.success(), "--help must exit 0");
    let stdout = String::from_utf8_lossy(&help.stdout);
    assert!(stdout.contains("Boardwright classic forum CLI"));
    assert!(stdout.contains("serve"));
    assert!(stdout.contains("setup"));

    let status = Command::new(bin_path())
        .arg("status")
        .output()
        .expect("run status");
    assert!(status.status.success(), "status must exit 0");

    let bad = Command::new(bin_path())
        .arg("not-a-real-subcommand")
        .output()
        .expect("run invalid subcommand");
    assert!(!bad.status.success(), "unknown subcommand must fail");
}

#[test]
fn cli_serve_fails_fast_on_missing_required_config() {
    let tmp = TempDir::new().expect("tmp");
    let bad_cfg = tmp.path().join("bad.toml");
    std::fs::write(&bad_cfg, "[site]\npublic_url = \"http://127.0.0.1:8080\"\n")
        .expect("write bad cfg");

    let out = Command::new(bin_path())
        .args(["serve", "--config"])
        .arg(&bad_cfg)
        .env_remove("DATABASE_URL")
        .env_remove("BW__DATABASE__URL")
        .env_remove("BW__SECURITY__TOTP_ENCRYPTION_KEY")
        .env_remove("BW__SECURITY__WEBHOOK_ENCRYPTION_KEY")
        .output()
        .expect("run serve bad cfg");

    assert!(
        !out.status.success(),
        "serve must exit non-zero when required DB/keys are missing"
    );
}

#[sqlx::test(migrations = false)]
async fn cli_setup_seed_maintain_archive_and_serve_end_to_end(pool: PgPool) {
    let db_url = isolated_db_url(&pool).await;
    let tmp = TempDir::new().expect("tmp");
    let cfg_path = tmp.path().join("boardwright.toml");
    let data_dir = tmp.path().join("data");
    let archive_dir = tmp.path().join("archive");
    std::fs::create_dir_all(&data_dir).expect("mkdir data");

    // 1. `boardwright setup` generates config + v2 keys, applies migrations, creates admin
    let setup_out = Command::new(bin_path())
        .args([
            "setup",
            "--config",
            cfg_path.to_str().expect("cfg path"),
            "--database-url",
            &db_url,
            "--site-name",
            "CLI Test Forum",
            "--public-url",
            "http://127.0.0.1:18080",
            "--admin-user",
            "cliadmin",
            "--admin-email",
            "cliadmin@example.invalid",
            "--admin-password",
            "CliAdminPass123!",
        ])
        .output()
        .expect("run setup");
    assert!(
        setup_out.status.success(),
        "setup failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&setup_out.stdout),
        String::from_utf8_lossy(&setup_out.stderr)
    );
    let cfg_text = std::fs::read_to_string(&cfg_path).expect("read generated toml");
    assert!(
        cfg_text.contains("totp_encryption_key = \"v1:")
            || cfg_text.contains("totp_encryption_key = \"v2:")
    );
    assert!(
        cfg_text.contains("webhook_encryption_key = \"v1:")
            || cfg_text.contains("webhook_encryption_key = \"v2:")
    );

    // 2. `boardwright migrate` is idempotent on already-migrated DB
    let mig_out = Command::new(bin_path())
        .args(["migrate", "--database-url", &db_url])
        .output()
        .expect("run migrate");
    assert!(
        mig_out.status.success(),
        "migrate failed: {}",
        String::from_utf8_lossy(&mig_out.stderr)
    );

    // 3. `boardwright dev seed --preset cars` populates synthetic content and flags bot users
    let seed_out = Command::new(bin_path())
        .args(["dev", "seed", "--database-url", &db_url, "--preset", "cars"])
        .output()
        .expect("run dev seed");
    assert!(
        seed_out.status.success(),
        "dev seed failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&seed_out.stdout),
        String::from_utf8_lossy(&seed_out.stderr)
    );

    let post_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM posts")
        .fetch_one(&pool)
        .await
        .expect("post count");
    assert!(post_count > 0, "cars preset should create synthetic posts");

    let bot_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE is_bot = TRUE")
        .fetch_one(&pool)
        .await
        .expect("bot count");
    assert!(
        bot_count > 0,
        "cars preset should flag synthetic demo accounts as is_bot=TRUE"
    );

    // 4. `boardwright maintain` subcommands succeed cleanly
    for sub in [
        "recalculate-counters",
        "rerender-posts",
        "rebuild-fts",
        "prune-sessions",
    ] {
        let out = Command::new(bin_path())
            .args(["maintain", sub, "--database-url", &db_url])
            .output()
            .expect("run maintain");
        assert!(
            out.status.success(),
            "maintain {sub} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // 5. `boardwright archive export` writes static HTML index
    let arch_out = Command::new(bin_path())
        .args([
            "archive",
            "export",
            "--database-url",
            &db_url,
            "--out-dir",
            archive_dir.to_str().expect("archive path"),
        ])
        .output()
        .expect("run archive export");
    assert!(
        arch_out.status.success(),
        "archive export failed: {}",
        String::from_utf8_lossy(&arch_out.stderr)
    );
    assert!(
        archive_dir.join("index.html").exists(),
        "archive export must write index.html"
    );

    // 6. `boardwright serve` boots on ephemeral loopback port and answers /healthz & /readyz
    let port = reserve_free_port();
    let bind = format!("127.0.0.1:{port}");
    let mut child = Command::new(bin_path())
        .args(["serve", "--config"])
        .arg(&cfg_path)
        .args(["--bind", &bind])
        .env("BW__THEME__THEMES_DIR", themes_dir())
        .env("BW__STORAGE__DATA_DIR", &data_dir)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn boardwright serve");

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()
        .expect("http client");

    let mut ready = false;
    for _ in 0..40 {
        if let Ok(resp) = client.get(format!("http://{bind}/readyz")).send().await
            && resp.status().is_success()
        {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }

    let health_ok = if ready {
        client
            .get(format!("http://{bind}/healthz"))
            .send()
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false)
    } else {
        false
    };

    let home_ok = if ready {
        client
            .get(format!("http://{bind}/"))
            .send()
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false)
    } else {
        false
    };

    let _ = child.kill();
    let child_out = child.wait_with_output().expect("wait child");

    assert!(
        ready && health_ok && home_ok,
        "boardwright serve failed readiness (ready={ready}, health={health_ok}, home={home_ok}), stderr={}",
        String::from_utf8_lossy(&child_out.stderr)
    );
}

#[test]
fn cli_plugin_init_pack_verify_and_sandbox_test() {
    let tmp = TempDir::new().expect("tmp");
    let work = tmp.path();

    // 1. Scaffold rust, js, go plugins and reject invalid ID
    for (id, lang, expected_file) in [
        ("hello_rust", "rust", "Cargo.toml"),
        ("hello_js", "js", "index.js"),
        ("hello_go", "go", "main.go"),
    ] {
        let out = Command::new(bin_path())
            .args(["plugin", "init", id, "--lang", lang, "--out-dir"])
            .arg(work)
            .output()
            .expect("plugin init");
        assert!(
            out.status.success(),
            "plugin init {lang} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(work.join(id).join("plugin.toml").is_file());
        assert!(work.join(id).join("AGENTS.md").is_file());
        assert!(work.join(id).join(expected_file).is_file());
    }

    for invalid in ["../evil", "hello-hyphen"] {
        let bad_id = Command::new(bin_path())
            .args(["plugin", "init", invalid, "--out-dir"])
            .arg(work)
            .output()
            .expect("bad plugin id");
        assert!(
            !bad_id.status.success(),
            "invalid plugin id '{invalid}' must fail"
        );
    }

    // 2. Drop a minimal valid Extism WASM binary (compiled from WAT) into hello_rust/
    let wasm_bytes = wat::parse_str(
        r#"(module
            (memory (export "memory") 1)
            (func (export "bw_on_event") (result i32)
                i32.const 0)
        )"#,
    )
    .expect("compile wat");
    let plugin_dir = work.join("hello_rust");
    std::fs::write(plugin_dir.join("plugin.wasm"), &wasm_bytes).expect("write wasm");

    // 3. Test directory inside real Extism sandbox
    let test_dir_out = Command::new(bin_path())
        .args(["plugin", "test"])
        .arg(&plugin_dir)
        .output()
        .expect("plugin test dir");
    assert!(
        test_dir_out.status.success(),
        "plugin test dir failed: {}",
        String::from_utf8_lossy(&test_dir_out.stderr)
    );

    // 4. Generate dual PQ keys, pack + sign .bwp, verify with require_dual_pqc, and test .bwp
    let keys_dir = work.join("keys");
    let keygen = Command::new(bin_path())
        .args(["plugin", "keygen", "--algo", "dual", "--out-dir"])
        .arg(&keys_dir)
        .output()
        .expect("plugin keygen");
    assert!(
        keygen.status.success(),
        "keygen failed: {}",
        String::from_utf8_lossy(&keygen.stderr)
    );

    let bwp_path = work.join("hello_rust-0.1.0.bwp");
    let pack = Command::new(bin_path())
        .args(["plugin", "pack"])
        .arg(&plugin_dir)
        .arg("--out")
        .arg(&bwp_path)
        .arg("--mldsa87-key")
        .arg(keys_dir.join("mldsa87.key"))
        .arg("--slhdsa256f-key")
        .arg(keys_dir.join("slhdsa256f.key"))
        .output()
        .expect("plugin pack");
    assert!(
        pack.status.success(),
        "plugin pack failed: {}\nstdout={}",
        String::from_utf8_lossy(&pack.stderr),
        String::from_utf8_lossy(&pack.stdout)
    );
    assert!(bwp_path.is_file());

    let mldsa_pk = std::fs::read_to_string(keys_dir.join("mldsa87.pub"))
        .expect("read mldsa pk")
        .trim()
        .to_string();
    let slh_pk = std::fs::read_to_string(keys_dir.join("slhdsa256f.pub"))
        .expect("read slh pk")
        .trim()
        .to_string();

    let verify = Command::new(bin_path())
        .args(["plugin", "verify"])
        .arg(&bwp_path)
        .args([
            "--trusted-key",
            &mldsa_pk,
            "--trusted-key",
            &slh_pk,
            "--policy",
            "require_dual_pqc",
        ])
        .output()
        .expect("plugin verify");
    assert!(
        verify.status.success(),
        "plugin verify failed: {}",
        String::from_utf8_lossy(&verify.stderr)
    );

    let test_bwp_out = Command::new(bin_path())
        .args(["plugin", "test"])
        .arg(&bwp_path)
        .output()
        .expect("plugin test bwp");
    assert!(
        test_bwp_out.status.success(),
        "plugin test .bwp failed: {}",
        String::from_utf8_lossy(&test_bwp_out.stderr)
    );
}

#[test]
fn cli_theme_init_validate_and_cdn_syntax_guards() {
    let tmp = TempDir::new().expect("tmp");
    let root = tmp.path();

    // Built-in themes pass validation
    for builtin in ["default", "retro-bbs"] {
        let out = Command::new(bin_path())
            .args(["theme", "validate"])
            .arg(themes_dir().join(builtin))
            .arg("--themes-dir")
            .arg(themes_dir())
            .output()
            .expect("validate builtin theme");
        assert!(
            out.status.success(),
            "builtin theme '{builtin}' failed validation: {}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // Scaffold and validate child theme
    let init = Command::new(bin_path())
        .args([
            "theme",
            "init",
            "ocean-dark",
            "--extends",
            "default",
            "--out-dir",
        ])
        .arg(root)
        .output()
        .expect("theme init");
    assert!(
        init.status.success(),
        "theme init failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    let theme_dir = root.join("ocean-dark");
    assert!(theme_dir.join("AGENTS.md").is_file());

    let val_ok = Command::new(bin_path())
        .args(["theme", "validate"])
        .arg(&theme_dir)
        .output()
        .expect("validate child theme");
    assert!(
        val_ok.status.success(),
        "scaffolded theme failed validation: {}",
        String::from_utf8_lossy(&val_ok.stderr)
    );

    // Inject external CDN @import -> must fail validation
    std::fs::write(
        theme_dir.join("assets").join("theme.css"),
        "@import url('https://cdn.example.invalid/font.css');\n",
    )
    .expect("write cdn css");
    let val_cdn = Command::new(bin_path())
        .args(["theme", "validate"])
        .arg(&theme_dir)
        .output()
        .expect("validate cdn css");
    assert!(
        !val_cdn.status.success(),
        "external CDN CSS must fail validation"
    );

    // Restore clean CSS and inject broken MiniJinja template -> must fail validation
    std::fs::write(theme_dir.join("assets").join("theme.css"), ":root {}\n").expect("restore css");
    std::fs::create_dir_all(theme_dir.join("pages")).expect("pages dir");
    std::fs::write(
        theme_dir.join("pages").join("board_index.html"),
        "{% if unclosed %}<div>broken</div>",
    )
    .expect("write broken template");
    let val_syntax = Command::new(bin_path())
        .args(["theme", "validate"])
        .arg(&theme_dir)
        .output()
        .expect("validate broken template");
    assert!(
        !val_syntax.status.success(),
        "broken MiniJinja syntax must fail validation"
    );
}

#[test]
fn cli_schema_and_config_validate() {
    for target in ["config", "plugin", "theme", "features"] {
        let out = Command::new(bin_path())
            .args(["schema", target])
            .output()
            .expect("schema");
        assert!(
            out.status.success(),
            "schema {target} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let parsed: serde_json::Value =
            serde_json::from_slice(&out.stdout).expect("schema output must be valid JSON");
        assert!(parsed.get("$schema").is_some());
        if target == "features" {
            let hide_stats = parsed["features"]
                .as_array()
                .expect("features array")
                .iter()
                .find(|f| f["id"] == "site.hide_stats_from_guests")
                .expect("hide_stats_from_guests feature");
            assert_eq!(
                hide_stats["default_enabled"],
                serde_json::Value::Bool(true),
                "BP-044: hide_stats_from_guests must default to true in schema"
            );
        }
    }

    let tmp = TempDir::new().expect("tmp");
    let valid_toml = tmp.path().join("boardwright.toml");
    std::fs::write(
        &valid_toml,
        "[server]\nbind = \"127.0.0.1:8080\"\n[site]\npublic_url = \"http://127.0.0.1:8080\"\nbase_path = \"/\"\n",
    )
    .expect("write valid toml");

    let ok = Command::new(bin_path())
        .args(["config", "validate"])
        .arg(&valid_toml)
        .output()
        .expect("config validate ok");
    assert!(
        ok.status.success(),
        "config validate failed: {}",
        String::from_utf8_lossy(&ok.stderr)
    );

    let missing_secrets = Command::new(bin_path())
        .args(["config", "validate", "--require-secrets"])
        .arg(&valid_toml)
        .env_remove("DATABASE_URL")
        .env_remove("BW__DATABASE__URL")
        .output()
        .expect("config validate require-secrets");
    assert!(
        !missing_secrets.status.success(),
        "--require-secrets must fail when database.url/keys are missing"
    );
}

#[sqlx::test(migrator = "bw_db::MIGRATOR")]
async fn cli_config_export_and_apply_dry_run_idempotent(pool: PgPool) {
    let db_url = isolated_db_url(&pool).await;
    let tmp = TempDir::new().expect("tmp");
    let exported_path = tmp.path().join("forum-config.toml");

    // 1. Export baseline config
    let exp = Command::new(bin_path())
        .args(["config", "export", "--database-url", &db_url, "--out"])
        .arg(&exported_path)
        .output()
        .expect("config export");
    assert!(
        exp.status.success(),
        "config export failed: {}",
        String::from_utf8_lossy(&exp.stderr)
    );
    let raw = std::fs::read_to_string(&exported_path).expect("read exported toml");
    assert!(raw.contains("schema_version = 1"));

    // 2. Write declarative config adding a category, prefix, board, and setting
    let desired_path = tmp.path().join("desired.toml");
    let desired_toml = r#"
schema_version = 1

[settings]
"site.name" = "Declarative Test Forum"

[[categories]]
slug = "general-cat"
name = "General Category"
sort_order = 1

[[topic_prefixes]]
slug = "guide"
name = "Guide"
css_class = "bw-prefix-info"
sort_order = 1

[[boards]]
slug = "announcements"
name = "Announcements"
category_slug = "general-cat"
permission_profile = "Standard"
description = "Official updates"
sort_order = 1
prefixes = ["guide"]
"#;
    std::fs::write(&desired_path, desired_toml).expect("write desired toml");

    // 3. Dry-run reports planned changes without mutating DB
    let dry = Command::new(bin_path())
        .args(["config", "apply", "--dry-run", "--database-url", &db_url])
        .arg(&desired_path)
        .output()
        .expect("config apply dry-run");
    assert!(
        dry.status.success(),
        "config apply --dry-run failed: {}",
        String::from_utf8_lossy(&dry.stderr)
    );
    let dry_stdout = String::from_utf8_lossy(&dry.stdout);
    assert!(dry_stdout.contains("Dry run complete"));
    let cat_count_after_dry: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM categories WHERE slug = 'general-cat'")
            .fetch_one(&pool)
            .await
            .expect("count cats");
    assert_eq!(cat_count_after_dry, 0, "dry-run must not mutate database");

    // 4. Real apply commits changes and writes audit_log entry
    let apply = Command::new(bin_path())
        .args(["config", "apply", "--database-url", &db_url])
        .arg(&desired_path)
        .output()
        .expect("config apply");
    assert!(
        apply.status.success(),
        "config apply failed: {}",
        String::from_utf8_lossy(&apply.stderr)
    );
    let board_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM boards WHERE slug = 'announcements'")
            .fetch_one(&pool)
            .await
            .expect("count boards");
    assert_eq!(board_count, 1);
    let audit_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_log WHERE action = 'config.apply'")
            .fetch_one(&pool)
            .await
            .expect("count audit");
    assert_eq!(audit_count, 1);

    // 5. Re-applying the same file is a no-op
    let apply2 = Command::new(bin_path())
        .args(["config", "apply", "--database-url", &db_url])
        .arg(&desired_path)
        .output()
        .expect("config apply idempotent");
    assert!(apply2.status.success());
    let stdout2 = String::from_utf8_lossy(&apply2.stdout);
    assert!(
        stdout2.contains("No changes needed"),
        "re-apply must be idempotent, got: {stdout2}"
    );
}
