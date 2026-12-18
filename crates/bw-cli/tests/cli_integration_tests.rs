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
