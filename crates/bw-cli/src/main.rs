mod config_ops;
mod ext_tools;
mod schema_cmd;
mod storage_ops;

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use axum::body::Body;
use base64::Engine as _;
use bw_bbcode::{RenderContext, render_bbcode, render_markdown};
use bw_core::password::{Argon2Config, hash_password};
use bw_core::types::{AccountStatus, BoardId, BodyFormat, GroupId, PasswordScheme};
use bw_db::blob::LocalBlobStore;
use bw_db::forum::ForumRepo;
use bw_db::jobs::JobsRepo;
use bw_db::plugins::InstalledPluginRepo;
use bw_db::pool::{connect_pool, run_migrations, run_plugin_migrations};
use bw_db::seed::{SeedConfig, seed_synthetic_forum};
use bw_db::seed_cars::seed_cars_sandbox;
use bw_db::settings::SettingsRepo;
use bw_db::users::{NewUserInput, UserRepo};
use bw_import::verify::verify_import;
use bw_import_discourse::{
    AuditDiscourseConfig, ImportDiscourseConfig, audit_discourse, import_discourse,
};
use bw_import_mybb::{AuditMybbConfig, ImportMybbConfig, audit_mybb, import_mybb};
use bw_import_phpbb::{AuditPhpbbConfig, ImportPhpbbConfig, audit_phpbb, import_phpbb};
use bw_import_smf::SmfError;
use bw_import_smf::audit::{AuditSmfConfig, audit_smf};
use bw_import_smf::reader::{ImportSmfConfig, import_smf};
use bw_import_smf::util::{mask_dsn_password, parse_attachment_dir_arg, validate_prefix};
use bw_import_xenforo::{AuditXenforoConfig, ImportXenforoConfig, audit_xenforo, import_xenforo};
use bw_plugins::wasm::scan_disk_wasm_plugins;
use bw_web::config::{AppConfig, validate_32byte_key};
use bw_web::forum_handlers::resource_path;
use bw_web::router::build_router;
use bw_web::state::AppState;
use clap::{Args, Parser, Subcommand};
use http::{Request, StatusCode};
use rand::RngCore as _;
use tower::ServiceExt as _;
use tracing_subscriber::EnvFilter;
use zeroize::Zeroizing;

#[derive(Debug, Parser)]
#[command(name = "boardwright", version, about = "Boardwright classic forum CLI")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Print workspace component readiness status
    Status,
    /// Start the Boardwright HTTP server
    Serve {
        /// Path to boardwright.toml (defaults to ./boardwright.toml if present)
        #[arg(long)]
        config: Option<PathBuf>,
        /// Override HTTP bind address (e.g. 127.0.0.1:8080)
        #[arg(long)]
        bind: Option<String>,
        /// Enable loopback-only header user switcher for local development
        #[arg(long, default_value_t = false)]
        dev_switcher: bool,
    },
    /// Apply pending PostgreSQL database migrations
    Migrate(DbArgs),
    /// Generate boardwright.toml, keys, apply migrations, and create initial Administrator
    Setup {
        #[arg(long, default_value = "./boardwright.toml")]
        config: PathBuf,
        #[arg(long, env = "DATABASE_URL")]
        database_url: String,
        #[arg(long, default_value = "Boardwright Forum")]
        site_name: String,
        #[arg(long, default_value = "http://127.0.0.1:8080")]
        public_url: String,
        #[arg(long, default_value = "/")]
        base_path: String,
        #[arg(long, default_value = "admin")]
        admin_user: String,
        #[arg(long, default_value = "admin@example.invalid")]
        admin_email: String,
        #[arg(long)]
        admin_password: Option<String>,
        #[arg(long, default_value_t = false)]
        private: bool,
    },
    /// Maintenance operations
    Maintain {
        #[command(subcommand)]
        action: MaintainCommand,
    },
    /// Manage disk WASM plugins and .bwp bundles
    Plugin {
        #[command(subcommand)]
        action: PluginCommand,
    },
    /// Scaffold and validate custom Boardwright themes
    Theme {
        #[command(subcommand)]
        action: ThemeCommand,
    },
    /// Validate boardwright.toml or export/apply declarative forum configuration
    Config {
        #[command(subcommand)]
        action: ConfigCommand,
    },
    /// Print authoritative machine-readable JSON Schemas (config, plugin, theme, features)
    Schema {
        /// Schema target: config | plugin | theme | features
        target: String,
    },
    /// Export a self-contained static HTML "Time Capsule" archive of public boards
    Archive {
        #[command(subcommand)]
        action: ArchiveCommand,
    },
    /// Migrate and verify attachments/blobs across local disk and S3/R2 backends
    Storage {
        #[command(subcommand)]
        action: StorageCommand,
    },
    /// Audit a source forum database prior to migration
    Audit {
        #[command(subcommand)]
        source: AuditCommand,
    },
    /// Import data from an external forum database or verify an existing import
    Import {
        #[command(subcommand)]
        target: ImportCommand,
    },
    /// Development utilities (synthetic seeding, benchmarks)
    Dev {
        #[command(subcommand)]
        action: DevCommand,
    },
}

#[derive(Debug, Subcommand)]
enum ArchiveCommand {
    /// Export all guest-readable public boards, topics, posts, and attachments to static HTML
    Export {
        /// PostgreSQL connection URL (or set DATABASE_URL)
        #[arg(long, env = "DATABASE_URL")]
        database_url: String,
        /// Target output directory for the static HTML archive
        #[arg(long, default_value = "./archive-export")]
        out_dir: PathBuf,
        /// Optional boardwright.toml to use configured BlobStore (local or S3/R2)
        #[arg(long)]
        config: Option<PathBuf>,
        /// Local BlobStore data directory to copy referenced attachments from (optional)
        #[arg(long)]
        data_dir: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum StorageCommand {
    /// Migrate all DB-referenced blobs between local disk and S3/R2 storage backends
    Migrate {
        /// Source backend: local | s3
        #[arg(long)]
        from: String,
        /// Destination backend: local | s3
        #[arg(long)]
        to: String,
        /// Path to boardwright.toml defining local_dir and S3 credentials
        #[arg(short, long, default_value = "boardwright.toml")]
        config: PathBuf,
        /// PostgreSQL connection URL (overrides config database.url if set)
        #[arg(long, env = "DATABASE_URL")]
        database_url: Option<String>,
        /// Report what would be copied without writing to destination
        #[arg(long, default_value_t = false)]
        dry_run: bool,
        /// Read back copied blobs and verify SHA-256 checksums
        #[arg(long, default_value_t = false)]
        verify: bool,
    },
    /// Verify every DB-referenced blob exists in the configured BlobStore and matches SHA-256
    Verify {
        /// Path to boardwright.toml defining active storage backend
        #[arg(short, long, default_value = "boardwright.toml")]
        config: PathBuf,
        /// PostgreSQL connection URL (overrides config database.url if set)
        #[arg(long, env = "DATABASE_URL")]
        database_url: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum AuditCommand {
    /// Inspect an SMF 2.0/2.1 MySQL database strictly read-only
    Smf {
        /// MySQL/MariaDB connection string (or env BW_SMF_MYSQL_URL)
        #[arg(long, env = "BW_SMF_MYSQL_URL")]
        mysql_url: String,
        /// SMF table prefix
        #[arg(long, default_value = "smf_")]
        prefix: String,
        /// Override attachment folder(s): <PATH> or <folder_id>=<PATH> (repeatable)
        #[arg(long = "attachments-dir", value_name = "SPEC")]
        attachments_dir: Vec<String>,
        /// Override SMF custom uploaded avatars directory (`custom_avatar_dir`)
        #[arg(long)]
        custom_avatar_dir: Option<PathBuf>,
        /// Write Markdown audit report to FILE (or '-' for stdout)
        #[arg(long)]
        output_md: Option<PathBuf>,
        /// Write machine-readable JSON report to FILE (or '-' for stdout)
        #[arg(long)]
        output_json: Option<PathBuf>,
        /// Worker threads for streaming BBCode corpus scan
        #[arg(long)]
        bbcode_workers: Option<usize>,
        /// Return exit code 2 if missing attachment files exceed 0
        #[arg(long, default_value_t = false)]
        fail_on_missing_attach: bool,
    },
    /// Inspect a phpBB 3.x MySQL/MariaDB database strictly read-only
    Phpbb {
        /// MySQL/MariaDB connection string (or env BW_PHPBB_MYSQL_URL)
        #[arg(long, env = "BW_PHPBB_MYSQL_URL")]
        mysql_url: String,
        /// phpBB table prefix
        #[arg(long, default_value = "phpbb_")]
        prefix: String,
        /// Optional path to phpBB `files/` attachment folder
        #[arg(long)]
        files_dir: Option<PathBuf>,
        /// Write Markdown audit report to FILE (or '-' for stdout)
        #[arg(long)]
        output_md: Option<PathBuf>,
        /// Write machine-readable JSON report to FILE (or '-' for stdout)
        #[arg(long)]
        output_json: Option<PathBuf>,
    },
    /// Inspect a MyBB 1.8 MySQL/MariaDB database strictly read-only
    Mybb {
        /// MySQL/MariaDB connection string (or env BW_MYBB_MYSQL_URL)
        #[arg(long, env = "BW_MYBB_MYSQL_URL")]
        mysql_url: String,
        /// MyBB table prefix
        #[arg(long, default_value = "mybb_")]
        prefix: String,
        /// Optional path to MyBB `uploads/` attachment folder
        #[arg(long)]
        uploads_dir: Option<PathBuf>,
        /// Write Markdown audit report to FILE (or '-' for stdout)
        #[arg(long)]
        output_md: Option<PathBuf>,
        /// Write machine-readable JSON report to FILE (or '-' for stdout)
        #[arg(long)]
        output_json: Option<PathBuf>,
    },
    /// Inspect a Discourse PostgreSQL database strictly read-only
    Discourse {
        #[arg(long, env = "BW_DISCOURSE_PG_URL")]
        source_pg_url: String,
        #[arg(long)]
        output_md: Option<PathBuf>,
        #[arg(long)]
        output_json: Option<PathBuf>,
    },
    /// Inspect a XenForo 2.x MySQL/MariaDB database strictly read-only
    Xenforo {
        #[arg(long, env = "BW_XENFORO_MYSQL_URL")]
        mysql_url: String,
        #[arg(long, default_value = "xf_")]
        prefix: String,
        #[arg(long)]
        output_md: Option<PathBuf>,
        #[arg(long)]
        output_json: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum ImportCommand {
    /// Migrate an SMF 2.0/2.1 MySQL database into Boardwright PostgreSQL
    Smf {
        /// Source MySQL/MariaDB connection string (or env BW_SMF_MYSQL_URL)
        #[arg(long, env = "BW_SMF_MYSQL_URL")]
        mysql_url: String,
        /// Target PostgreSQL connection URL (or env DATABASE_URL)
        #[arg(long, env = "DATABASE_URL")]
        database_url: String,
        /// SMF table prefix
        #[arg(long, default_value = "smf_")]
        prefix: String,
        /// Override attachment folder(s): <PATH> or <folder_id>=<PATH> (repeatable)
        #[arg(long = "attachments-dir", value_name = "SPEC")]
        attachments_dir: Vec<String>,
        /// Override SMF custom uploaded avatars directory (`custom_avatar_dir`)
        #[arg(long)]
        custom_avatar_dir: Option<PathBuf>,
        /// Optional boardwright.toml to write blobs to configured storage backend (local or S3/R2)
        #[arg(long)]
        config: Option<PathBuf>,
        /// Boardwright local attachment/blob storage directory (fallback when --config is omitted)
        #[arg(long, default_value = "./data")]
        data_dir: PathBuf,
        /// Validate, check collisions, and count records without modifying PostgreSQL or BlobStore
        #[arg(long, default_value_t = false)]
        dry_run: bool,
        /// Incremental cutover sync since last stored import watermark
        #[arg(long, default_value_t = false)]
        delta: bool,
        /// Import only user accounts, groups, password hashes, 2FA secrets, bans, and custom avatars (no boards, topics, posts, PMs, or post attachments)
        #[arg(long, default_value_t = false)]
        users_only: bool,
        /// Optional source table name (with or without prefix) holding historical monthly online-peak rows to import into `plg_activity_monthly`
        #[arg(long)]
        import_activity_peaks_table: Option<String>,
        /// Optional 32-byte key (hex or base64) to re-encrypt imported SMF 2.1 TOTP secrets
        #[arg(long, env = "BW__SECURITY__TOTP_ENCRYPTION_KEY")]
        totp_encryption_key: Option<String>,
        /// Optional path to write JSON import & parity summary
        #[arg(long)]
        output_json: Option<PathBuf>,
    },
    /// Verify post-import row counts, sequences, counters, BlobStore integrity, and FTS vectors
    Verify {
        /// PostgreSQL connection URL (or env DATABASE_URL)
        #[arg(long, env = "DATABASE_URL")]
        database_url: String,
        /// Optional boardwright.toml to write blobs to configured storage backend (local or S3/R2)
        #[arg(long)]
        config: Option<PathBuf>,
        /// Boardwright local attachment/blob storage directory (fallback when --config is omitted)
        #[arg(long, default_value = "./data")]
        data_dir: PathBuf,
    },
    /// Migrate a phpBB 3.x MySQL/MariaDB database into Boardwright PostgreSQL
    Phpbb {
        /// Source MySQL/MariaDB connection string (or env BW_PHPBB_MYSQL_URL)
        #[arg(long, env = "BW_PHPBB_MYSQL_URL")]
        mysql_url: String,
        /// Target PostgreSQL connection URL (or env DATABASE_URL)
        #[arg(long, env = "DATABASE_URL")]
        database_url: String,
        /// phpBB table prefix
        #[arg(long, default_value = "phpbb_")]
        prefix: String,
        /// Optional path to phpBB `files/` attachment folder
        #[arg(long)]
        files_dir: Option<PathBuf>,
        /// Optional boardwright.toml to write blobs to configured storage backend (local or S3/R2)
        #[arg(long)]
        config: Option<PathBuf>,
        /// Boardwright local attachment/blob storage directory (fallback when --config is omitted)
        #[arg(long, default_value = "./data")]
        data_dir: PathBuf,
        /// Validate, check collisions, and count records without modifying PostgreSQL
        #[arg(long, default_value_t = false)]
        dry_run: bool,
    },
    /// Migrate a MyBB 1.8 MySQL/MariaDB database into Boardwright PostgreSQL
    Mybb {
        /// Source MySQL/MariaDB connection string (or env BW_MYBB_MYSQL_URL)
        #[arg(long, env = "BW_MYBB_MYSQL_URL")]
        mysql_url: String,
        /// Target PostgreSQL connection URL (or env DATABASE_URL)
        #[arg(long, env = "DATABASE_URL")]
        database_url: String,
        /// MyBB table prefix
        #[arg(long, default_value = "mybb_")]
        prefix: String,
        /// Optional path to MyBB `uploads/` attachment folder
        #[arg(long)]
        uploads_dir: Option<PathBuf>,
        /// Optional boardwright.toml to write blobs to configured storage backend (local or S3/R2)
        #[arg(long)]
        config: Option<PathBuf>,
        /// Boardwright local attachment/blob storage directory (fallback when --config is omitted)
        #[arg(long, default_value = "./data")]
        data_dir: PathBuf,
        /// Validate, check collisions, and count records without modifying PostgreSQL
        #[arg(long, default_value_t = false)]
        dry_run: bool,
    },
    /// Migrate a Discourse PostgreSQL database into Boardwright PostgreSQL
    Discourse {
        #[arg(long, env = "BW_DISCOURSE_PG_URL")]
        source_pg_url: String,
        #[arg(long, env = "DATABASE_URL")]
        database_url: String,
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long, default_value = "./data")]
        data_dir: PathBuf,
        #[arg(long, default_value_t = false)]
        dry_run: bool,
    },
    /// Migrate a XenForo 2.x MySQL/MariaDB database into Boardwright PostgreSQL
    Xenforo {
        #[arg(long, env = "BW_XENFORO_MYSQL_URL")]
        mysql_url: String,
        #[arg(long, env = "DATABASE_URL")]
        database_url: String,
        #[arg(long, default_value = "xf_")]
        prefix: String,
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long, default_value = "./data")]
        data_dir: PathBuf,
        #[arg(long, default_value_t = false)]
        dry_run: bool,
    },
}

#[derive(Debug, Args)]
struct DbArgs {
    /// PostgreSQL connection URL (or set DATABASE_URL)
    #[arg(long, env = "DATABASE_URL")]
    database_url: String,
}

#[derive(Debug, Subcommand)]
enum MaintainCommand {
    /// Recompute all topic, board, and user counters from ground-truth posts
    RecalculateCounters(DbArgs),
    /// Re-render cached post HTML from raw Markdown/BBCode
    RerenderPosts(DbArgs),
    /// Rebuild PostgreSQL FTS vectors across all posts
    RebuildFts(DbArgs),
    /// Prune expired sessions, tokens, 2FA challenges, lockouts, and abandoned drafts
    PruneSessions(DbArgs),
    /// Online re-encryption of TOTP and webhook secrets to the active key and Dual-AEAD cipher suite
    RotateSecrets {
        /// Path to boardwright.toml (or configure via BW__* env vars)
        #[arg(short, long, default_value = "boardwright.toml")]
        config: PathBuf,
    },
    /// Stream all approved posts to the configured external Meilisearch index in 500-post batches
    ReindexSearch {
        #[arg(short, long, default_value = "boardwright.toml")]
        config: PathBuf,
    },
    /// Backfill rich media & X/Twitter embed cards across imported/historical posts
    BackfillEmbeds {
        #[arg(long, env = "DATABASE_URL")]
        database_url: String,
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long, default_value_t = 500)]
        limit: i64,
        #[arg(long, default_value_t = false)]
        fetch_metadata: bool,
        #[arg(long, default_value_t = false)]
        x_fallback: bool,
    },
    /// Mirror surviving external images in historical posts into local BlobStore cache
    MirrorExternalImages {
        #[arg(short, long, default_value = "boardwright.toml")]
        config: PathBuf,
        #[arg(long, default_value_t = 500)]
        limit: i64,
    },
}

#[derive(Debug, Subcommand)]
enum PluginCommand {
    /// List discovered WASM plugins and DB activation state
    List {
        #[arg(long, env = "DATABASE_URL")]
        database_url: String,
        #[arg(long, default_value = "./plugins")]
        plugins_dir: PathBuf,
    },
    /// Generate post-quantum signing keypairs for .bwp bundles (ML-DSA-87 lattice and/or SLH-DSA-SHAKE-256f hash-based)
    Keygen {
        /// Output directory where signing key files will be written
        #[arg(long, default_value = ".")]
        out_dir: PathBuf,
        /// Algorithm set: "dual" (default: both ML-DSA-87 + SLH-DSA-SHAKE-256f), "mldsa87", or "slhdsa256f"
        #[arg(long, default_value = "dual")]
        algo: String,
    },
    /// Verify a .bwp bundle manifest and post-quantum signatures (ML-DSA-87 / SLH-DSA-SHAKE-256f)
    Verify {
        bwp_path: PathBuf,
        #[arg(long = "trusted-key")]
        trusted_keys: Vec<String>,
        /// Policy: "any_pqc" (default) or "require_dual_pqc" (require both lattice + hash-based signatures)
        #[arg(long, default_value = "any_pqc")]
        policy: String,
    },
    /// Verify and extract a .bwp bundle into plugins_dir
    Install {
        bwp_path: PathBuf,
        #[arg(long, default_value = "./plugins")]
        plugins_dir: PathBuf,
        #[arg(long = "trusted-key")]
        trusted_keys: Vec<String>,
        #[arg(long, default_value_t = false)]
        allow_unsigned: bool,
        /// Policy: "any_pqc" (default) or "require_dual_pqc" (require both lattice + hash-based signatures)
        #[arg(long, default_value = "any_pqc")]
        policy: String,
    },
    /// Disable an installed WASM plugin
    Disable {
        plugin_id: String,
        #[arg(long, env = "DATABASE_URL")]
        database_url: String,
    },
    /// Build and post-quantum sign a static Community Center plugin registry index.json
    RegistryBuild {
        /// Directory containing .bwp plugin bundles
        #[arg(long)]
        bwp_dir: PathBuf,
        /// Base download URL prefix for .bwp files
        #[arg(long, default_value = "")]
        base_url: String,
        /// Display name of the plugin registry
        #[arg(long, default_value = "Boardwright Community Registry")]
        name: String,
        /// Output path for the signed registry envelope JSON
        #[arg(long, default_value = "./index.json")]
        out: PathBuf,
        /// Path to ML-DSA-87 secret key file (hex)
        #[arg(long)]
        mldsa87_key: Option<PathBuf>,
        /// Path to SLH-DSA-SHAKE-256f secret key file (hex)
        #[arg(long)]
        slhdsa256f_key: Option<PathBuf>,
    },
    /// Verify a signed static plugin registry index.json against trusted PQ public keys
    RegistryVerify {
        /// Path to signed registry index.json
        #[arg(long)]
        index: PathBuf,
        #[arg(long = "trusted-key")]
        trusted_keys: Vec<String>,
        /// Policy: "any_pqc" (default) or "require_dual_pqc"
        #[arg(long, default_value = "any_pqc")]
        policy: String,
    },
    /// Scaffold a new starter WASM plugin directory (plugin.toml, source template, AGENTS.md)
    Init {
        /// Plugin identifier (lowercase slug, e.g. my-banner)
        id: String,
        /// Parent directory where <id>/ will be created
        #[arg(long, default_value = ".")]
        out_dir: PathBuf,
        /// Starter language template: rust | js | go
        #[arg(long, default_value = "rust")]
        lang: String,
    },
    /// Package a plugin directory into a deterministic .bwp bundle (with optional PQ signatures)
    Pack {
        /// Plugin directory containing plugin.toml and plugin.wasm
        dir: PathBuf,
        /// Output .bwp file path (defaults to <id>-<version>.bwp)
        #[arg(long)]
        out: Option<PathBuf>,
        /// Path to ML-DSA-87 secret key hex file
        #[arg(long)]
        mldsa87_key: Option<PathBuf>,
        /// Path to SLH-DSA-SHAKE-256f secret key hex file
        #[arg(long)]
        slhdsa256f_key: Option<PathBuf>,
    },
    /// Run a WASM plugin directory or .bwp bundle inside the Extism sandbox against synthetic inputs
    Test {
        /// Path to plugin directory or .bwp bundle
        target: PathBuf,
        /// Hook to test: all | render_slot | before_post_create | before_user_register | on_post_rendered | on_event
        #[arg(long, default_value = "all")]
        hook: String,
    },
}

#[derive(Debug, Subcommand)]
enum ThemeCommand {
    /// Scaffold a disk-overridable child theme (theme.toml, assets/theme.css, AGENTS.md)
    Init {
        /// Theme identifier (lowercase slug, e.g. my-theme)
        id: String,
        /// Parent themes directory where <id>/ will be created
        #[arg(long, default_value = "./themes")]
        out_dir: PathBuf,
        /// Parent theme ID to inherit from
        #[arg(long, default_value = "default")]
        extends: String,
    },
    /// Validate theme.toml, inheritance, MiniJinja templates, zero-CDN rules, and data-bw-* hooks
    Validate {
        /// Path to theme directory containing theme.toml
        dir: PathBuf,
        /// Optional themes root directory for resolving parent inheritance
        #[arg(long)]
        themes_dir: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigCommand {
    /// Validate boardwright.toml (plus BW__* env overrides) without starting the server
    Validate {
        /// Path to boardwright.toml
        #[arg(default_value = "./boardwright.toml")]
        config: PathBuf,
        /// Also verify database.url and 32-byte TOTP/webhook encryption keys
        #[arg(long, default_value_t = false)]
        require_secrets: bool,
    },
    /// Export non-secret forum structure (categories, boards, permissions, prefixes, settings) to TOML
    Export {
        /// PostgreSQL connection URL (or set DATABASE_URL)
        #[arg(long, env = "DATABASE_URL")]
        database_url: String,
        /// Output TOML file path (writes to stdout when omitted)
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Apply a declarative forum TOML configuration idempotently in a transaction (with --dry-run diff)
    Apply {
        /// Path to declarative forum config TOML file
        file: PathBuf,
        /// PostgreSQL connection URL (or set DATABASE_URL)
        #[arg(long, env = "DATABASE_URL")]
        database_url: String,
        /// Preview diff without committing any database changes
        #[arg(long, default_value_t = false)]
        dry_run: bool,
    },
}

#[derive(Debug, Subcommand)]
enum DevCommand {
    /// Populate the database with 100% synthetic categories, boards, users, topics, and posts
    Seed {
        /// PostgreSQL connection URL (or set DATABASE_URL)
        #[arg(long, env = "DATABASE_URL")]
        database_url: String,
        /// Target number of synthetic posts to generate
        #[arg(long, default_value_t = 1000)]
        posts: usize,
        /// Number of synthetic users to create if none exist
        #[arg(long, default_value_t = 50)]
        users: usize,
        /// Deterministic PRNG seed
        #[arg(long, default_value_t = 42)]
        seed: u64,
        /// Seed content preset: "default" (generic scale seed) or "cars" (car-community beta sandbox)
        #[arg(long, default_value = "default")]
        preset: String,
    },
    /// Benchmark warm SSR and FTS latency directly against PostgreSQL
    Bench {
        /// PostgreSQL connection URL (or set DATABASE_URL)
        #[arg(long, env = "DATABASE_URL")]
        database_url: String,
        /// Timed iterations per endpoint
        #[arg(long, default_value_t = 100)]
        iterations: usize,
        /// Warmup requests per endpoint
        #[arg(long, default_value_t = 10)]
        warmup: usize,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    match Box::pin(run(cli)).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(RunError::Blocked(msg)) => {
            eprintln!("Blocked: {msg}");
            ExitCode::from(2)
        }
        Err(RunError::Config(msg)) => {
            eprintln!("Configuration error: {msg}");
            ExitCode::from(3)
        }
        Err(RunError::Runtime(err)) => {
            eprintln!("Error: {err:#}");
            ExitCode::FAILURE
        }
    }
}

enum RunError {
    Blocked(String),
    Config(String),
    Runtime(anyhow::Error),
}

impl From<anyhow::Error> for RunError {
    fn from(err: anyhow::Error) -> Self {
        Self::Runtime(err)
    }
}

impl From<bw_db::error::DbError> for RunError {
    fn from(err: bw_db::error::DbError) -> Self {
        Self::Runtime(anyhow::Error::from(err))
    }
}

async fn run(cli: Cli) -> Result<(), RunError> {
    match cli.command {
        Some(Command::Status) | None => {
            println!(
                "boardwright {}: core={}, db={}, plugins={}, web={}",
                env!("CARGO_PKG_VERSION"),
                bw_core::CRATE_NAME,
                bw_db::CRATE_NAME,
                bw_plugins::CRATE_NAME,
                bw_web::CRATE_NAME
            );
        }
        Some(Command::Serve {
            config,
            bind,
            dev_switcher,
        }) => {
            let mut cfg =
                AppConfig::load(config.as_deref()).map_err(|e| RunError::Config(e.to_string()))?;
            if let Some(bind_addr) = bind {
                cfg.server.bind = bind_addr;
            }
            if let Err(e) = cfg.validate(true) {
                return Err(RunError::Config(e.to_string()));
            }
            if dev_switcher && let Err(e) = cfg.validate_dev_switcher_loopback() {
                return Err(RunError::Config(e.to_string()));
            }
            bw_web::server::serve_with_options(cfg, dev_switcher).await?;
        }
        Some(Command::Migrate(args)) => {
            let pool = connect_pool(&args.database_url, 5).await?;
            run_migrations(&pool).await?;
            let reg = bw_plugins::build_first_party_registry(pool.clone());
            run_plugin_migrations(&pool, &reg).await?;
            println!("Migrations applied successfully.");
        }
        Some(Command::Setup {
            config,
            database_url,
            site_name,
            public_url,
            base_path,
            admin_user,
            admin_email,
            admin_password,
            private,
        }) => {
            run_setup(
                &config,
                &database_url,
                &site_name,
                &public_url,
                &base_path,
                &admin_user,
                &admin_email,
                admin_password.as_deref(),
                private,
            )
            .await?;
        }
        Some(Command::Maintain {
            action: MaintainCommand::RecalculateCounters(args),
        }) => {
            let pool = connect_pool(&args.database_url, 5).await?;
            let summary = ForumRepo::recalculate_all_counters(&pool).await?;
            println!(
                "Recalculated counters: topics={}, boards={}, users={}",
                summary.topics_updated, summary.boards_updated, summary.users_updated
            );
        }
        Some(Command::Maintain {
            action: MaintainCommand::RerenderPosts(args),
        }) => {
            let pool = connect_pool(&args.database_url, 5).await?;
            let updated = rerender_all_posts(&pool).await?;
            println!("Re-rendered {updated} posts.");
        }
        Some(Command::Maintain {
            action: MaintainCommand::RebuildFts(args),
        }) => {
            let pool = connect_pool(&args.database_url, 5).await?;
            let settings = SettingsRepo::load_all(&pool).await?;
            let res = sqlx::query(
                "UPDATE posts
                 SET search_tsv = setweight(to_tsvector($1::regconfig, COALESCE(subject, '')), 'A') ||
                                  setweight(to_tsvector($1::regconfig, COALESCE(body_raw, '')), 'B')",
            )
            .bind(&settings.search_ts_config)
            .execute(&pool)
            .await
            .map_err(anyhow::Error::from)?;
            println!("Rebuilt FTS vectors for {} posts.", res.rows_affected());
        }
        Some(Command::Maintain {
            action: MaintainCommand::PruneSessions(args),
        }) => {
            let pool = connect_pool(&args.database_url, 5).await?;
            let p = JobsRepo::prune_expired_auth_state(&pool).await?;
            let keys = JobsRepo::prune_abandoned_attachments(&pool, 24).await?;
            println!(
                "Pruned sessions={}, tokens={}, challenges={}, lockouts={}, draft_blobs={}",
                p.sessions_deleted,
                p.auth_tokens_deleted,
                p.pending_2fa_deleted,
                p.lockouts_deleted,
                keys.len()
            );
        }
        Some(Command::Maintain {
            action: MaintainCommand::RotateSecrets { config },
        }) => {
            let cfg =
                AppConfig::load(Some(&config)).map_err(|e| RunError::Config(e.to_string()))?;
            cfg.validate(true)
                .map_err(|e| RunError::Config(e.to_string()))?;
            let suite =
                bw_core::crypto::SecretCipherSuite::from_config_str(&cfg.security.secret_cipher)
                    .map_err(|e| RunError::Config(e.to_string()))?;
            let totp_ring = bw_web::config::validate_keyring(
                "security.totp_encryption_key",
                &cfg.security.totp_encryption_key,
                &cfg.security.totp_previous_keys,
                suite,
            )
            .map_err(|e| RunError::Config(e.to_string()))?;
            let webhook_ring = bw_web::config::validate_keyring(
                "security.webhook_encryption_key",
                &cfg.security.webhook_encryption_key,
                &cfg.security.webhook_previous_keys,
                suite,
            )
            .map_err(|e| RunError::Config(e.to_string()))?;
            let pool = connect_pool(&cfg.database.url, 4).await?;
            let summary =
                JobsRepo::rotate_encrypted_secrets(&pool, &totp_ring, &webhook_ring).await?;
            println!(
                "Secret rotation complete (suite={:?}): totp={}/{} rotated, webhooks={}/{} rotated.",
                suite,
                summary.totp_rotated,
                summary.totp_checked,
                summary.webhooks_rotated,
                summary.webhooks_checked
            );
        }
        Some(Command::Maintain {
            action: MaintainCommand::ReindexSearch { config },
        }) => {
            let cfg =
                AppConfig::load(Some(&config)).map_err(|e| RunError::Config(e.to_string()))?;
            let pool = connect_pool(&cfg.database.url, 4).await?;
            let count = bw_web::search_backend::reindex_all_to_meilisearch(&pool, &cfg.search)
                .await
                .map_err(|e| RunError::Runtime(anyhow::anyhow!(e)))?;
            println!(
                "Reindexed {count} posts to Meilisearch index '{}'.",
                cfg.search.meilisearch_index
            );
        }
        Some(Command::Maintain {
            action:
                MaintainCommand::BackfillEmbeds {
                    database_url,
                    config,
                    limit,
                    fetch_metadata,
                    x_fallback,
                },
        }) => {
            let pool = connect_pool(&database_url, 4).await?;
            let blob_store = if let Some(ref cfg_path) = config {
                Some(
                    storage_ops::build_blob_store(Some(cfg_path), std::path::Path::new("./data"))
                        .map_err(|e| RunError::Config(e.to_string()))?
                        .0,
                )
            } else {
                None
            };
            let opts = bw_plugins::embeds::EmbedOptions {
                mode: if fetch_metadata {
                    bw_plugins::embeds::EmbedMode::CachedThumbnails
                } else {
                    bw_plugins::embeds::EmbedMode::Offline
                },
                fetch_metadata,
                x_fallback_enabled: x_fallback,
                blob_store,
                ..bw_plugins::embeds::EmbedOptions::default()
            };
            let s = bw_plugins::embeds::backfill_post_embeds(&pool, &opts, limit).await?;
            println!(
                "Embed backfill complete: scanned {} posts, updated {}.",
                s.posts_scanned, s.posts_updated
            );
        }
        Some(Command::Maintain {
            action: MaintainCommand::MirrorExternalImages { config, limit },
        }) => {
            let cfg =
                AppConfig::load(Some(&config)).map_err(|e| RunError::Config(e.to_string()))?;
            let pool = connect_pool(&cfg.database.url, 4).await?;
            let state = bw_web::state::AppState::build(cfg, pool, None, false)?;
            let s = bw_web::v156_handlers::backfill_external_images(&state, limit)
                .await
                .map_err(|e| anyhow::anyhow!(e))?;
            println!(
                "External image mirror complete: scanned {} posts, {} unique URLs, {} mirrored, {} skipped/failed.",
                s.posts_scanned, s.urls_seen, s.mirrored_ok, s.skipped_or_failed
            );
        }
        Some(Command::Plugin { action }) => {
            run_plugin_cli(action).await?;
        }
        Some(Command::Archive {
            action:
                ArchiveCommand::Export {
                    database_url,
                    out_dir,
                    config,
                    data_dir,
                },
        }) => {
            let blob_store = if let Some(ref cfg_path) = config {
                Some(
                    storage_ops::build_blob_store(Some(cfg_path), std::path::Path::new("./data"))
                        .map_err(|e| RunError::Config(e.to_string()))?
                        .0,
                )
            } else {
                data_dir.as_deref().map(|d| {
                    std::sync::Arc::new(LocalBlobStore::new(d.to_path_buf()))
                        as std::sync::Arc<dyn bw_core::blob::BlobStore>
                })
            };
            export_static_archive(&database_url, &out_dir, blob_store.as_deref()).await?;
        }
        Some(Command::Storage {
            action:
                StorageCommand::Migrate {
                    from,
                    to,
                    config,
                    database_url,
                    dry_run,
                    verify,
                },
        }) => {
            let cfg =
                AppConfig::load(Some(&config)).map_err(|e| RunError::Config(e.to_string()))?;
            let db_url = database_url.as_deref().unwrap_or(&cfg.database.url);
            let pool = connect_pool(db_url, 4).await?;
            let report = storage_ops::run_storage_migrate(&pool, &from, &to, &cfg, dry_run, verify)
                .await
                .map_err(RunError::Runtime)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&report).map_err(anyhow::Error::from)?
            );
            if report.checksum_mismatches > 0 || report.missing_in_source > 0 {
                return Err(RunError::Blocked(report.errors.join("; ")));
            }
        }
        Some(Command::Storage {
            action:
                StorageCommand::Verify {
                    config,
                    database_url,
                },
        }) => {
            let cfg =
                AppConfig::load(Some(&config)).map_err(|e| RunError::Config(e.to_string()))?;
            let db_url = database_url.as_deref().unwrap_or(&cfg.database.url);
            let pool = connect_pool(db_url, 4).await?;
            let report = storage_ops::run_storage_verify(&pool, &cfg)
                .await
                .map_err(RunError::Runtime)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&report).map_err(anyhow::Error::from)?
            );
            if !report.passed {
                return Err(RunError::Blocked(format!(
                    "{} missing, {} checksum mismatches",
                    report.missing, report.checksum_mismatches
                )));
            }
        }
        Some(Command::Audit {
            source:
                AuditCommand::Smf {
                    mysql_url,
                    prefix,
                    attachments_dir,
                    custom_avatar_dir,
                    output_md,
                    output_json,
                    bbcode_workers,
                    fail_on_missing_attach,
                },
        }) => {
            validate_prefix(&prefix).map_err(|e| RunError::Config(e.to_string()))?;
            let mut overrides = Vec::with_capacity(attachments_dir.len());
            for spec in &attachments_dir {
                let parsed =
                    parse_attachment_dir_arg(spec).map_err(|e| RunError::Config(e.to_string()))?;
                if !parsed.1.is_dir() {
                    return Err(RunError::Config(format!(
                        "unreadable --attachments-dir path: {}",
                        parsed.1.display()
                    )));
                }
                overrides.push(parsed);
            }
            if let Some(ref dir) = custom_avatar_dir
                && !dir.is_dir()
            {
                return Err(RunError::Config(format!(
                    "unreadable --custom-avatar-dir path: {}",
                    dir.display()
                )));
            }
            eprintln!(
                "Auditing SMF database at {}...",
                mask_dsn_password(&mysql_url)
            );
            let report = audit_smf(&AuditSmfConfig {
                mysql_url,
                prefix,
                attachments_dir_overrides: overrides,
                custom_avatar_dir_override: custom_avatar_dir,
                bbcode_workers,
                fail_on_missing_attach,
            })
            .await
            .map_err(map_smf_err)?;

            let md = report.to_markdown();
            if let Some(ref md_path) = output_md {
                if md_path.as_os_str() == "-" {
                    println!("{md}");
                } else {
                    std::fs::write(md_path, &md).map_err(anyhow::Error::from)?;
                }
            } else if output_json.is_none() {
                println!("{md}");
            }

            if let Some(ref json_path) = output_json {
                let json_str =
                    serde_json::to_string_pretty(&report).map_err(anyhow::Error::from)?;
                if json_path.as_os_str() == "-" {
                    println!("{json_str}");
                } else {
                    std::fs::write(json_path, json_str).map_err(anyhow::Error::from)?;
                }
            }

            if !report.blocking_issues.is_empty() {
                return Err(RunError::Blocked(report.blocking_issues.join("; ")));
            }
        }
        Some(Command::Audit {
            source:
                AuditCommand::Phpbb {
                    mysql_url,
                    prefix,
                    files_dir,
                    output_md,
                    output_json,
                },
        }) => {
            eprintln!(
                "Auditing phpBB database at {}...",
                mask_dsn_password(&mysql_url)
            );
            let report = audit_phpbb(&AuditPhpbbConfig {
                mysql_url,
                prefix,
                files_dir,
            })
            .await
            .map_err(|e| RunError::Runtime(anyhow::Error::from(e)))?;

            let md = report.to_markdown();
            if let Some(ref md_path) = output_md {
                if md_path.as_os_str() == "-" {
                    println!("{md}");
                } else {
                    std::fs::write(md_path, &md).map_err(anyhow::Error::from)?;
                }
            } else if output_json.is_none() {
                println!("{md}");
            }
            if let Some(ref json_path) = output_json {
                let json_str =
                    serde_json::to_string_pretty(&report).map_err(anyhow::Error::from)?;
                if json_path.as_os_str() == "-" {
                    println!("{json_str}");
                } else {
                    std::fs::write(json_path, json_str).map_err(anyhow::Error::from)?;
                }
            }
        }
        Some(Command::Import {
            target:
                ImportCommand::Phpbb {
                    mysql_url,
                    database_url,
                    prefix,
                    files_dir,
                    config,
                    data_dir,
                    dry_run,
                },
        }) => {
            let pg_pool = connect_pool(&database_url, 12).await?;
            if !dry_run {
                run_migrations(&pg_pool).await?;
                let plugin_reg = bw_plugins::build_first_party_registry(pg_pool.clone());
                run_plugin_migrations(&pg_pool, &plugin_reg).await?;
            }
            let (blob_store, _) = storage_ops::build_blob_store(config.as_deref(), &data_dir)
                .map_err(|e| RunError::Config(e.to_string()))?;
            let summary = import_phpbb(
                &ImportPhpbbConfig {
                    mysql_url,
                    prefix,
                    files_dir,
                    dry_run,
                },
                &pg_pool,
                blob_store.as_ref(),
            )
            .await
            .map_err(|e| RunError::Runtime(anyhow::Error::from(e)))?;
            println!(
                "{}",
                serde_json::to_string_pretty(&summary).map_err(anyhow::Error::from)?
            );
        }
        Some(Command::Audit {
            source:
                AuditCommand::Mybb {
                    mysql_url,
                    prefix,
                    uploads_dir,
                    output_md,
                    output_json,
                },
        }) => {
            eprintln!(
                "Auditing MyBB database at {}...",
                mask_dsn_password(&mysql_url)
            );
            let report = audit_mybb(&AuditMybbConfig {
                mysql_url,
                prefix,
                uploads_dir,
            })
            .await
            .map_err(|e| RunError::Runtime(anyhow::Error::from(e)))?;

            let md = report.to_markdown();
            if let Some(ref md_path) = output_md {
                if md_path.as_os_str() == "-" {
                    println!("{md}");
                } else {
                    std::fs::write(md_path, &md).map_err(anyhow::Error::from)?;
                }
            } else if output_json.is_none() {
                println!("{md}");
            }
            if let Some(ref json_path) = output_json {
                let json_str =
                    serde_json::to_string_pretty(&report).map_err(anyhow::Error::from)?;
                if json_path.as_os_str() == "-" {
                    println!("{json_str}");
                } else {
                    std::fs::write(json_path, json_str).map_err(anyhow::Error::from)?;
                }
            }
        }
        Some(Command::Import {
            target:
                ImportCommand::Mybb {
                    mysql_url,
                    database_url,
                    prefix,
                    uploads_dir,
                    config,
                    data_dir,
                    dry_run,
                },
        }) => {
            let pg_pool = connect_pool(&database_url, 12).await?;
            if !dry_run {
                run_migrations(&pg_pool).await?;
                let plugin_reg = bw_plugins::build_first_party_registry(pg_pool.clone());
                run_plugin_migrations(&pg_pool, &plugin_reg).await?;
            }
            let (blob_store, _) = storage_ops::build_blob_store(config.as_deref(), &data_dir)
                .map_err(|e| RunError::Config(e.to_string()))?;
            let summary = import_mybb(
                &ImportMybbConfig {
                    mysql_url,
                    prefix,
                    uploads_dir,
                    dry_run,
                },
                &pg_pool,
                blob_store.as_ref(),
            )
            .await
            .map_err(|e| RunError::Runtime(anyhow::Error::from(e)))?;
            println!(
                "{}",
                serde_json::to_string_pretty(&summary).map_err(anyhow::Error::from)?
            );
        }
        Some(Command::Audit {
            source:
                AuditCommand::Discourse {
                    source_pg_url,
                    output_md,
                    output_json,
                },
        }) => {
            let report = audit_discourse(&AuditDiscourseConfig { source_pg_url })
                .await
                .map_err(|e| RunError::Runtime(anyhow::Error::from(e)))?;
            let md = report.to_markdown();
            if let Some(ref p) = output_md {
                if p.as_os_str() == "-" {
                    println!("{md}");
                } else {
                    std::fs::write(p, &md).map_err(anyhow::Error::from)?;
                }
            } else if output_json.is_none() {
                println!("{md}");
            }
            if let Some(ref p) = output_json {
                let s = serde_json::to_string_pretty(&report).map_err(anyhow::Error::from)?;
                if p.as_os_str() == "-" {
                    println!("{s}");
                } else {
                    std::fs::write(p, s).map_err(anyhow::Error::from)?;
                }
            }
        }
        Some(Command::Import {
            target:
                ImportCommand::Discourse {
                    source_pg_url,
                    database_url,
                    config,
                    data_dir,
                    dry_run,
                },
        }) => {
            let pg_pool = connect_pool(&database_url, 12).await?;
            if !dry_run {
                run_migrations(&pg_pool).await?;
                let plugin_reg = bw_plugins::build_first_party_registry(pg_pool.clone());
                run_plugin_migrations(&pg_pool, &plugin_reg).await?;
            }
            let (blob_store, _) = storage_ops::build_blob_store(config.as_deref(), &data_dir)
                .map_err(|e| RunError::Config(e.to_string()))?;
            let summary = import_discourse(
                &ImportDiscourseConfig {
                    source_pg_url,
                    dry_run,
                },
                &pg_pool,
                blob_store.as_ref(),
            )
            .await
            .map_err(|e| RunError::Runtime(anyhow::Error::from(e)))?;
            println!(
                "{}",
                serde_json::to_string_pretty(&summary).map_err(anyhow::Error::from)?
            );
        }
        Some(Command::Audit {
            source:
                AuditCommand::Xenforo {
                    mysql_url,
                    prefix,
                    output_md,
                    output_json,
                },
        }) => {
            let report = audit_xenforo(&AuditXenforoConfig { mysql_url, prefix })
                .await
                .map_err(|e| RunError::Runtime(anyhow::Error::from(e)))?;
            let md = report.to_markdown();
            if let Some(ref p) = output_md {
                if p.as_os_str() == "-" {
                    println!("{md}");
                } else {
                    std::fs::write(p, &md).map_err(anyhow::Error::from)?;
                }
            } else if output_json.is_none() {
                println!("{md}");
            }
            if let Some(ref p) = output_json {
                let s = serde_json::to_string_pretty(&report).map_err(anyhow::Error::from)?;
                if p.as_os_str() == "-" {
                    println!("{s}");
                } else {
                    std::fs::write(p, s).map_err(anyhow::Error::from)?;
                }
            }
        }
        Some(Command::Import {
            target:
                ImportCommand::Xenforo {
                    mysql_url,
                    database_url,
                    prefix,
                    config,
                    data_dir,
                    dry_run,
                },
        }) => {
            let pg_pool = connect_pool(&database_url, 12).await?;
            if !dry_run {
                run_migrations(&pg_pool).await?;
                let plugin_reg = bw_plugins::build_first_party_registry(pg_pool.clone());
                run_plugin_migrations(&pg_pool, &plugin_reg).await?;
            }
            let (blob_store, _) = storage_ops::build_blob_store(config.as_deref(), &data_dir)
                .map_err(|e| RunError::Config(e.to_string()))?;
            let summary = import_xenforo(
                &ImportXenforoConfig {
                    mysql_url,
                    prefix,
                    dry_run,
                },
                &pg_pool,
                blob_store.as_ref(),
            )
            .await
            .map_err(|e| RunError::Runtime(anyhow::Error::from(e)))?;
            println!(
                "{}",
                serde_json::to_string_pretty(&summary).map_err(anyhow::Error::from)?
            );
        }
        Some(Command::Import {
            target:
                ImportCommand::Smf {
                    mysql_url,
                    database_url,
                    prefix,
                    attachments_dir,
                    custom_avatar_dir,
                    config,
                    data_dir,
                    dry_run,
                    delta,
                    users_only,
                    import_activity_peaks_table,
                    totp_encryption_key,
                    output_json,
                },
        }) => {
            validate_prefix(&prefix).map_err(|e| RunError::Config(e.to_string()))?;
            let mut overrides = Vec::with_capacity(attachments_dir.len());
            for spec in &attachments_dir {
                let parsed =
                    parse_attachment_dir_arg(spec).map_err(|e| RunError::Config(e.to_string()))?;
                overrides.push(parsed);
            }
            if let Some(ref dir) = custom_avatar_dir
                && !dir.is_dir()
            {
                return Err(RunError::Config(format!(
                    "unreadable --custom-avatar-dir path: {}",
                    dir.display()
                )));
            }
            let totp_key = match totp_encryption_key {
                Some(ref raw) if !raw.trim().is_empty() => Some(
                    validate_32byte_key("totp_encryption_key", raw)
                        .map_err(|e| RunError::Config(e.to_string()))?,
                ),
                _ => None,
            };

            let pg_pool = connect_pool(&database_url, 12).await?;
            if !dry_run {
                run_migrations(&pg_pool).await?;
                let plugin_reg = bw_plugins::build_first_party_registry(pg_pool.clone());
                run_plugin_migrations(&pg_pool, &plugin_reg).await?;
            }
            let (blob_store, _) = storage_ops::build_blob_store(config.as_deref(), &data_dir)
                .map_err(|e| RunError::Config(e.to_string()))?;
            eprintln!(
                "Importing SMF database at {} (dry_run={dry_run}, delta={delta})...",
                mask_dsn_password(&mysql_url)
            );
            let result = Box::pin(import_smf(
                &ImportSmfConfig {
                    mysql_url,
                    prefix,
                    attachments_dir_overrides: overrides,
                    custom_avatar_dir_override: custom_avatar_dir,
                    dry_run,
                    delta,
                    users_only,
                    activity_peaks_table: import_activity_peaks_table,
                    totp_key,
                    ts_config: "english".to_string(),
                    base_path: String::new(),
                },
                &pg_pool,
                blob_store.as_ref(),
            ))
            .await
            .map_err(map_smf_err)?;

            let json_str = serde_json::to_string_pretty(&result).map_err(anyhow::Error::from)?;
            if let Some(ref json_path) = output_json {
                std::fs::write(json_path, &json_str).map_err(anyhow::Error::from)?;
            } else {
                println!("{json_str}");
            }
            if let Some(ref parity) = result.parity
                && !parity.passed
            {
                return Err(RunError::Blocked(parity.failures.join("; ")));
            }
        }
        Some(Command::Import {
            target:
                ImportCommand::Verify {
                    database_url,
                    config,
                    data_dir,
                },
        }) => {
            let pg_pool = connect_pool(&database_url, 8).await?;
            let (blob_store, _) = storage_ops::build_blob_store(config.as_deref(), &data_dir)
                .map_err(|e| RunError::Config(e.to_string()))?;
            let report = verify_import(&pg_pool, blob_store.as_ref(), None, 10_000)
                .await
                .map_err(anyhow::Error::from)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&report).map_err(anyhow::Error::from)?
            );
            if !report.passed {
                return Err(RunError::Blocked(report.failures.join("; ")));
            }
        }
        Some(Command::Dev {
            action:
                DevCommand::Seed {
                    database_url,
                    posts,
                    users,
                    seed,
                    preset,
                },
        }) => {
            let started = Instant::now();
            let pool = connect_pool(&database_url, 8).await?;
            run_migrations(&pool).await?;
            let summary = match preset.trim().to_ascii_lowercase().as_str() {
                "cars" => seed_cars_sandbox(&pool).await?,
                "default" => seed_synthetic_forum(&pool, SeedConfig { posts, users, seed }).await?,
                other => {
                    return Err(RunError::Config(format!(
                        "unsupported --preset '{other}' (expected 'default' or 'cars')"
                    )));
                }
            };
            println!(
                "Seeded synthetic forum (preset={preset}) in {:.2}s: categories={}, boards={}, users={}, topics={}, posts={}, staff_board_id={}",
                started.elapsed().as_secs_f64(),
                summary.categories_created,
                summary.boards_created,
                summary.users_created,
                summary.topics_created,
                summary.posts_created,
                summary.staff_board_id.0
            );
        }
        Some(Command::Dev {
            action:
                DevCommand::Bench {
                    database_url,
                    iterations,
                    warmup,
                },
        }) => {
            run_bench(&database_url, iterations.max(1), warmup).await?;
        }
        Some(Command::Theme {
            action:
                ThemeCommand::Init {
                    id,
                    out_dir,
                    extends,
                },
        }) => {
            ext_tools::cmd_theme_init(&id, &out_dir, &extends)?;
        }
        Some(Command::Theme {
            action: ThemeCommand::Validate { dir, themes_dir },
        }) => {
            ext_tools::cmd_theme_validate(&dir, themes_dir.as_deref())?;
        }
        Some(Command::Config {
            action:
                ConfigCommand::Validate {
                    config,
                    require_secrets,
                },
        }) => {
            config_ops::cmd_config_validate(&config, require_secrets)?;
        }
        Some(Command::Config {
            action: ConfigCommand::Export { database_url, out },
        }) => {
            config_ops::cmd_config_export(&database_url, out.as_deref()).await?;
        }
        Some(Command::Config {
            action:
                ConfigCommand::Apply {
                    file,
                    database_url,
                    dry_run,
                },
        }) => {
            config_ops::cmd_config_apply(&file, &database_url, dry_run).await?;
        }
        Some(Command::Schema { target }) => {
            schema_cmd::cmd_schema(&target)?;
        }
    }
    Ok(())
}

fn map_smf_err(err: SmfError) -> RunError {
    match err {
        SmfError::InvalidArgs(m) => RunError::Config(m),
        SmfError::Blocked(m) => RunError::Blocked(m),
        SmfError::Mysql(e) => RunError::Blocked(format!("MySQL error: {e}")),
        other => RunError::Runtime(anyhow::Error::from(other)),
    }
}

fn gen_v1_key() -> String {
    let mut raw = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut raw);
    format!(
        "v1:{}",
        base64::engine::general_purpose::STANDARD.encode(raw)
    )
}

#[allow(clippy::too_many_arguments)]
async fn run_setup(
    config_path: &PathBuf,
    database_url: &str,
    site_name: &str,
    public_url: &str,
    base_path: &str,
    admin_user: &str,
    admin_email: &str,
    admin_password: Option<&str>,
    private_mode: bool,
) -> Result<(), RunError> {
    let mut cfg = AppConfig::default();
    cfg.database.url = database_url.to_string();
    cfg.site.public_url = public_url.to_string();
    cfg.site.base_path = base_path.to_string();
    cfg.security.totp_encryption_key = gen_v1_key();
    cfg.security.webhook_encryption_key = gen_v1_key();
    if let Err(e) = cfg.validate(true) {
        return Err(RunError::Config(e.to_string()));
    }

    let pool = connect_pool(database_url, 5).await?;
    run_migrations(&pool).await?;
    let plugin_reg = bw_plugins::build_first_party_registry(pool.clone());
    run_plugin_migrations(&pool, &plugin_reg).await?;

    SettingsRepo::set_raw(
        &pool,
        "site.name",
        serde_json::Value::String(site_name.to_string()),
        None,
    )
    .await?;
    SettingsRepo::set_raw(
        &pool,
        "site.allow_guest_access",
        serde_json::Value::Bool(!private_mode),
        None,
    )
    .await?;

    if UserRepo::find_by_username_ci(&pool, admin_user)
        .await?
        .is_none()
    {
        let mut pw_buf = [0u8; 18];
        rand::rngs::OsRng.fill_bytes(&mut pw_buf);
        let generated_pw = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(pw_buf);
        let raw_pw = admin_password.unwrap_or(&generated_pw).to_string();
        let hashed = hash_password(&Zeroizing::new(raw_pw.clone()), Argon2Config::default())
            .map_err(|e| anyhow::anyhow!(e))?;
        UserRepo::create_user(
            &pool,
            NewUserInput {
                username: admin_user.to_string(),
                display_name: admin_user.to_string(),
                email: admin_email.to_string(),
                password_hash: hashed,
                password_scheme: PasswordScheme::Argon2id,
                status: AccountStatus::Active,
                primary_group_id: GroupId(1),
                default_post_format: BodyFormat::Markdown,
                unread_lookback_days: 0,
            },
        )
        .await?;
        if admin_password.is_none() {
            println!("Created initial admin '{admin_user}' with generated password: {raw_pw}");
        } else {
            println!("Created initial admin '{admin_user}'.");
        }
    }

    let toml_text = toml::to_string_pretty(&cfg).map_err(anyhow::Error::from)?;
    std::fs::write(config_path, toml_text).map_err(anyhow::Error::from)?;
    println!("Wrote configuration to {}", config_path.display());
    Ok(())
}

async fn rerender_all_posts(pool: &sqlx::PgPool) -> Result<usize, RunError> {
    let rows: Vec<(i64, String, String)> = sqlx::query_as(
        "SELECT id, body_raw, body_format FROM posts WHERE deleted_at IS NULL ORDER BY id ASC",
    )
    .fetch_all(pool)
    .await
    .map_err(anyhow::Error::from)?;

    let mut updated = 0usize;
    for (id, raw, fmt) in rows {
        let html = {
            let ctx = RenderContext::default();
            if fmt == "smf_bbcode" {
                render_bbcode(&raw, &ctx, &[]).html
            } else {
                render_markdown(&raw, &ctx).html
            }
        };
        sqlx::query("UPDATE posts SET body_html_cache = $2, render_version = 1 WHERE id = $1")
            .bind(id)
            .bind(html)
            .execute(pool)
            .await
            .map_err(anyhow::Error::from)?;
        updated += 1;
    }
    Ok(updated)
}

async fn run_plugin_cli(action: PluginCommand) -> Result<(), RunError> {
    match action {
        PluginCommand::List {
            database_url,
            plugins_dir,
        } => {
            let pool = connect_pool(&database_url, 4).await?;
            let found = scan_disk_wasm_plugins(&pool, &plugins_dir, None, &[]).await;
            for p in found {
                let status = p
                    .db_record
                    .as_ref()
                    .map_or("disabled", |r| r.status.as_str());
                println!(
                    "{} v{} [{}] status={} caps={}",
                    p.manifest.id,
                    p.manifest.version,
                    p.trust_tier.label(),
                    status,
                    p.manifest.capabilities.join(",")
                );
            }
        }
        PluginCommand::Keygen { out_dir, algo } => {
            std::fs::create_dir_all(&out_dir).map_err(anyhow::Error::from)?;
            let want_mldsa = matches!(algo.to_ascii_lowercase().as_str(), "dual" | "mldsa87");
            let want_slhdsa = matches!(algo.to_ascii_lowercase().as_str(), "dual" | "slhdsa256f");
            if !want_mldsa && !want_slhdsa {
                return Err(RunError::Config(format!(
                    "unsupported --algo '{algo}' (expected 'dual', 'mldsa87', or 'slhdsa256f')"
                )));
            }
            if want_mldsa {
                let (pk, sk) = bw_plugins::wasm::generate_mldsa87_keypair()
                    .map_err(|e| RunError::Blocked(e.to_string()))?;
                let pub_path = out_dir.join("mldsa87.pub");
                let sec_path = out_dir.join("mldsa87.key");
                std::fs::write(
                    &pub_path,
                    format!("{}\n", bw_plugins::wasm::mldsa87_public_key_hex(&pk)),
                )
                .map_err(anyhow::Error::from)?;
                std::fs::write(
                    &sec_path,
                    format!("{}\n", bw_plugins::wasm::mldsa87_private_key_hex(&sk)),
                )
                .map_err(anyhow::Error::from)?;
                println!(
                    "Generated FIPS 204 ML-DSA-87 (lattice Level 5) keypair:\n  Public:  {}\n  Private: {}",
                    pub_path.display(),
                    sec_path.display()
                );
            }
            if want_slhdsa {
                let (pk, sk) = bw_plugins::wasm::generate_slhdsa256f_keypair()
                    .map_err(|e| RunError::Blocked(e.to_string()))?;
                let pub_path = out_dir.join("slhdsa256f.pub");
                let sec_path = out_dir.join("slhdsa256f.key");
                std::fs::write(
                    &pub_path,
                    format!("{}\n", bw_plugins::wasm::slhdsa256f_public_key_hex(&pk)),
                )
                .map_err(anyhow::Error::from)?;
                std::fs::write(
                    &sec_path,
                    format!("{}\n", bw_plugins::wasm::slhdsa256f_private_key_hex(&sk)),
                )
                .map_err(anyhow::Error::from)?;
                println!(
                    "Generated FIPS 205 SLH-DSA-SHAKE-256f (hash-based Level 5) keypair:\n  Public:  {}\n  Private: {}",
                    pub_path.display(),
                    sec_path.display()
                );
            }
        }
        PluginCommand::Verify {
            bwp_path,
            trusted_keys,
            policy,
        } => {
            let sig_policy = bw_plugins::wasm::SignaturePolicy::from_config_str(&policy)
                .map_err(|e| RunError::Config(e.to_string()))?;
            let v = bw_plugins::wasm::verify_bwp_bundle_with_policy(
                &bwp_path,
                None,
                &trusted_keys,
                sig_policy,
            )
            .map_err(|e| RunError::Blocked(e.to_string()))?;
            println!(
                "Verified bundle '{}' v{} ({}) algos=[{}] sha256={}",
                v.manifest.id,
                v.manifest.version,
                v.trust_tier.label(),
                v.verified_algorithms.join(","),
                bw_import_smf_hex(&v.bundle_sha256)
            );
        }
        PluginCommand::Install {
            bwp_path,
            plugins_dir,
            trusted_keys,
            allow_unsigned,
            policy,
        } => {
            let sig_policy = bw_plugins::wasm::SignaturePolicy::from_config_str(&policy)
                .map_err(|e| RunError::Config(e.to_string()))?;
            let v = bw_plugins::wasm::install_bwp_bundle_with_policy(
                &bwp_path,
                &plugins_dir,
                None,
                &trusted_keys,
                allow_unsigned,
                sig_policy,
            )
            .map_err(|e| RunError::Blocked(e.to_string()))?;
            println!(
                "Installed WASM plugin '{}' v{} into {} ({}, algos=[{}]). Enable in /admin/plugins.",
                v.manifest.id,
                v.manifest.version,
                plugins_dir.display(),
                v.trust_tier.label(),
                v.verified_algorithms.join(",")
            );
        }
        PluginCommand::Disable {
            plugin_id,
            database_url,
        } => {
            let pool = connect_pool(&database_url, 4).await?;
            InstalledPluginRepo::disable(&pool, &plugin_id).await?;
            println!("Disabled plugin '{plugin_id}'.");
        }
        PluginCommand::RegistryBuild {
            bwp_dir,
            base_url,
            name,
            out,
            mldsa87_key,
            slhdsa256f_key,
        } => {
            let ml_sk = mldsa87_key
                .as_deref()
                .map(std::fs::read_to_string)
                .transpose()
                .map_err(anyhow::Error::from)?;
            let slh_sk = slhdsa256f_key
                .as_deref()
                .map(std::fs::read_to_string)
                .transpose()
                .map_err(anyhow::Error::from)?;
            let env = bw_plugins::registry::build_signed_registry_index(
                &bwp_dir,
                &base_url,
                &name,
                ml_sk.as_deref(),
                slh_sk.as_deref(),
            )
            .map_err(|e| RunError::Blocked(e.to_string()))?;
            let json = serde_json::to_string_pretty(&env).map_err(anyhow::Error::from)?;
            std::fs::write(&out, json).map_err(anyhow::Error::from)?;
            println!(
                "Built PQ-signed plugin registry '{}' -> {} (signatures={})",
                name,
                out.display(),
                env.signatures.len()
            );
        }
        PluginCommand::RegistryVerify {
            index,
            trusted_keys,
            policy,
        } => {
            let sig_policy = bw_plugins::wasm::SignaturePolicy::from_config_str(&policy)
                .map_err(|e| RunError::Config(e.to_string()))?;
            let raw = std::fs::read_to_string(&index).map_err(anyhow::Error::from)?;
            let verified =
                bw_plugins::registry::verify_registry_envelope(&raw, &trusted_keys, sig_policy)
                    .map_err(|e| RunError::Blocked(e.to_string()))?;
            println!(
                "Verified registry '{}' ({} plugins, algos=[{}])",
                verified.index.registry_name,
                verified.index.plugins.len(),
                verified.verified_algorithms.join(",")
            );
        }
        PluginCommand::Init { id, out_dir, lang } => {
            ext_tools::cmd_plugin_init(&id, &out_dir, &lang)?;
        }
        PluginCommand::Pack {
            dir,
            out,
            mldsa87_key,
            slhdsa256f_key,
        } => {
            ext_tools::cmd_plugin_pack(
                &dir,
                out.as_deref(),
                mldsa87_key.as_deref(),
                slhdsa256f_key.as_deref(),
            )?;
        }
        PluginCommand::Test { target, hook } => {
            ext_tools::cmd_plugin_test(&target, &hook).await?;
        }
    }
    Ok(())
}

fn bw_import_smf_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

async fn run_bench(database_url: &str, iterations: usize, warmup: usize) -> Result<(), RunError> {
    let pool = connect_pool(database_url, 20).await?;
    let settings = SettingsRepo::load_all(&pool).await?;
    let mut cfg = AppConfig::default();
    cfg.theme.themes_dir = PathBuf::from("./themes");

    let state = AppState::build(cfg, pool.clone(), None, settings.allow_guest_access)?
        .with_metadata_cache_ttl(std::time::Duration::from_secs(5));
    let app = build_router(state);

    let (_cats, boards) = ForumRepo::list_categories_and_boards(&pool).await?;
    let public_board = boards
        .into_iter()
        .find(|b| b.permission_profile_id == 1 && b.topic_count > 0)
        .ok_or_else(|| {
            anyhow::anyhow!("no public populated board found; run `boardwright dev seed` first")
        })?;
    let board_topics = ForumRepo::list_board_topics(&pool, BoardId(public_board.id), 1, 0).await?;
    let sample_topic = board_topics
        .first()
        .ok_or_else(|| anyhow::anyhow!("populated board has no topics"))?;

    let board_path = resource_path("boards", public_board.id, &public_board.slug);
    let topic_path = resource_path("topics", sample_topic.id, &sample_topic.slug);

    let targets: [(&str, &str, f64); 5] = [
        ("Board Index SSR (/)", "/", 20.0),
        ("Board View SSR", &board_path, 20.0),
        ("Topic View SSR", &topic_path, 20.0),
        ("Recent Posts SSR", "/recent", 20.0),
        ("FTS Search SSR", "/search?q=postgresql+tuning", 80.0),
    ];

    println!(
        "{:<24} {:>10} {:>10} {:>10} {:>10} {:>10}",
        "Endpoint", "p50 (ms)", "p95 (ms)", "p99 (ms)", "max (ms)", "Budget"
    );
    println!("{}", "-".repeat(78));

    let mut all_passed = true;
    for (label, uri, budget_ms) in targets {
        for _ in 0..warmup {
            let req = Request::builder()
                .uri(uri)
                .body(Body::empty())
                .map_err(|e| anyhow::anyhow!(e))?;
            let Ok(res) = app.clone().oneshot(req).await;
            if res.status() != StatusCode::OK {
                return Err(anyhow::anyhow!(
                    "warmup request {uri} returned unexpected status {}",
                    res.status()
                )
                .into());
            }
        }

        let mut samples = Vec::with_capacity(iterations);
        for _ in 0..iterations {
            let req = Request::builder()
                .uri(uri)
                .body(Body::empty())
                .map_err(|e| anyhow::anyhow!(e))?;
            let start = Instant::now();
            let Ok(res) = app.clone().oneshot(req).await;
            let elapsed = start.elapsed();
            if res.status() != StatusCode::OK {
                return Err(anyhow::anyhow!(
                    "benchmark request {uri} returned unexpected status {}",
                    res.status()
                )
                .into());
            }
            samples.push(elapsed);
        }

        samples.sort_unstable();
        let p50 = percentile_ms(&samples, 50);
        let p95 = percentile_ms(&samples, 95);
        let p99 = percentile_ms(&samples, 99);
        let max = samples.last().map_or(0.0, Duration::as_secs_f64) * 1000.0;
        let ok = p95 < budget_ms;
        all_passed &= ok;

        println!(
            "{:<24} {:>10.2} {:>10.2} {:>10.2} {:>10.2} {:>4} (<{:.0}ms)",
            label,
            p50,
            p95,
            p99,
            max,
            if ok { "PASS" } else { "FAIL" },
            budget_ms
        );
    }

    if !all_passed {
        return Err(anyhow::anyhow!("one or more latency budgets exceeded").into());
    }
    Ok(())
}

fn percentile_ms(sorted: &[Duration], pct: usize) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) * pct) / 100;
    sorted[idx].as_secs_f64() * 1000.0
}

fn html_esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

async fn export_static_archive(
    database_url: &str,
    out_dir: &std::path::Path,
    blob_store: Option<&dyn bw_core::blob::BlobStore>,
) -> Result<(), RunError> {
    let pool = connect_pool(database_url, 4).await?;
    let settings = SettingsRepo::load_all(&pool).await?;
    let snap = bw_db::rbac::RbacRepo::load_permission_snapshot(&pool).await?;
    let eval = bw_core::rbac::PermissionEvaluator::new(&snap);

    let (cats, all_boards) = ForumRepo::list_categories_and_boards(&pool).await?;
    let public_boards: Vec<_> = all_boards
        .into_iter()
        .filter(|b| eval.can_board(None, "board.view", bw_core::types::BoardId(b.id)))
        .collect();

    std::fs::create_dir_all(out_dir.join("assets")).map_err(anyhow::Error::from)?;
    std::fs::create_dir_all(out_dir.join("boards")).map_err(anyhow::Error::from)?;
    std::fs::create_dir_all(out_dir.join("topics")).map_err(anyhow::Error::from)?;
    std::fs::create_dir_all(out_dir.join("media")).map_err(anyhow::Error::from)?;

    let css = r#"body{font-family:system-ui,-apple-system,sans-serif;max-width:960px;margin:24px auto;padding:0 16px;line-height:1.55;color:#1f2937;background:#f9fafb}
a{color:#1d4ed8;text-decoration:none}a:hover{text-decoration:underline}
.card{background:#fff;border:1px solid #e5e7eb;border-radius:6px;padding:14px 16px;margin-bottom:14px}
.post{border-top:1px solid #e5e7eb;padding:12px 0}.post:first-child{border-top:none}
.meta{font-size:.85rem;color:#6b7280;margin-bottom:6px}.badge{display:inline-block;padding:2px 6px;border-radius:4px;background:#e0f2fe;color:#0369a1;font-size:.75rem;font-weight:600}"#;
    std::fs::write(out_dir.join("assets/style.css"), css).map_err(anyhow::Error::from)?;

    let mut index_html = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>{}</title><link rel=\"stylesheet\" href=\"assets/style.css\"></head><body><h1>{} — Static Archive</h1>",
        html_esc(&settings.site_name),
        html_esc(&settings.site_name)
    );

    let mut exported_topics = 0usize;
    let mut exported_posts = 0usize;
    let mut exported_files = 0usize;

    for cat in &cats {
        let cat_boards: Vec<_> = public_boards
            .iter()
            .filter(|b| b.category_id == cat.id)
            .collect();
        if cat_boards.is_empty() {
            continue;
        }
        index_html.push_str(&format!(
            "<section class=\"card\"><h2>{}</h2><ul>",
            html_esc(&cat.name)
        ));
        for b in cat_boards {
            index_html.push_str(&format!(
                "<li><a href=\"boards/board-{}.html\"><strong>{}</strong></a> — {} ({} topics, {} posts)</li>",
                b.id,
                html_esc(&b.name),
                html_esc(&b.description),
                b.topic_count,
                b.post_count
            ));

            let topics =
                ForumRepo::list_board_topics(&pool, bw_core::types::BoardId(b.id), 10_000, 0)
                    .await?;
            let mut board_html = format!(
                "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>{} — {}</title><link rel=\"stylesheet\" href=\"../assets/style.css\"></head><body><p><a href=\"../index.html\">&larr; Index</a></p><h1>{}</h1><section class=\"card\"><ul>",
                html_esc(&b.name),
                html_esc(&settings.site_name),
                html_esc(&b.name)
            );
            for t in &topics {
                exported_topics += 1;
                board_html.push_str(&format!(
                    "<li><a href=\"../topics/topic-{}.html\">{}</a> <span class=\"meta\">by {} &middot; {} replies</span></li>",
                    t.id,
                    html_esc(&t.title),
                    html_esc(&t.author_name_snapshot),
                    t.reply_count
                ));

                let posts = ForumRepo::list_topic_posts_with_authors(
                    &pool,
                    bw_core::types::TopicId(t.id),
                    50_000,
                    0,
                )
                .await?;
                let threadmarks = bw_db::beyond::ThreadmarkRepo::list_for_topic(
                    &pool,
                    bw_core::types::TopicId(t.id),
                )
                .await?;
                let solution_pid = bw_db::beyond::SolutionRepo::get_topic_solution_post_id(
                    &pool,
                    bw_core::types::TopicId(t.id),
                )
                .await?;

                let post_ids: Vec<bw_core::types::PostId> =
                    posts.iter().map(|p| bw_core::types::PostId(p.id)).collect();
                let att_map =
                    bw_db::media::MediaRepo::list_attachments_for_posts(&pool, &post_ids).await?;

                let mut topic_html = format!(
                    "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>{} — {}</title><link rel=\"stylesheet\" href=\"../assets/style.css\"></head><body><p><a href=\"../index.html\">Index</a> &rsaquo; <a href=\"../boards/board-{}.html\">{}</a></p><h1>{}</h1>",
                    html_esc(&t.title),
                    html_esc(&settings.site_name),
                    b.id,
                    html_esc(&b.name),
                    html_esc(&t.title)
                );
                if !threadmarks.is_empty() {
                    topic_html.push_str("<div class=\"card\"><strong>Threadmarks:</strong><ul>");
                    for tm in &threadmarks {
                        topic_html.push_str(&format!(
                            "<li><a href=\"#post-{}\">[{}] {}</a></li>",
                            tm.post_id,
                            html_esc(&tm.category),
                            html_esc(&tm.label)
                        ));
                    }
                    topic_html.push_str("</ul></div>");
                }
                topic_html.push_str("<section class=\"card\">");
                for p in &posts {
                    exported_posts += 1;
                    let sol_badge = if solution_pid == Some(p.id) {
                        " <span class=\"badge\">Accepted Solution</span>"
                    } else {
                        ""
                    };
                    topic_html.push_str(&format!(
                        "<article id=\"post-{}\" class=\"post\"><div class=\"meta\"><strong>{}</strong> &middot; {}{}</div><div class=\"body\">{}</div>",
                        p.id,
                        html_esc(&p.author_name_snapshot),
                        p.created_at.format("%Y-%m-%d %H:%M UTC"),
                        sol_badge,
                        p.body_html_cache
                    ));
                    if let Some(atts) = att_map.get(&bw_core::types::PostId(p.id))
                        && !atts.is_empty()
                    {
                        topic_html.push_str("<div class=\"meta\">Attachments: ");
                        for a in atts {
                            let safe_name: String = a
                                .filename
                                .chars()
                                .map(|c| {
                                    if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                                        c
                                    } else {
                                        '_'
                                    }
                                })
                                .collect();
                            let rel_media = format!("media/{}_{}", a.id, safe_name);
                            if let Some(store) = blob_store
                                && let Ok(Some(bytes)) = store.get(&a.storage_key).await
                                && std::fs::write(out_dir.join(&rel_media), &bytes).is_ok()
                            {
                                exported_files += 1;
                            }
                            topic_html.push_str(&format!(
                                "<a href=\"../{rel_media}\">{}</a> ",
                                html_esc(&a.filename)
                            ));
                        }
                        topic_html.push_str("</div>");
                    }
                    topic_html.push_str("</article>");
                }
                topic_html.push_str("</section></body></html>");
                std::fs::write(
                    out_dir.join(format!("topics/topic-{}.html", t.id)),
                    topic_html,
                )
                .map_err(anyhow::Error::from)?;
            }
            board_html.push_str("</ul></section></body></html>");
            std::fs::write(
                out_dir.join(format!("boards/board-{}.html", b.id)),
                board_html,
            )
            .map_err(anyhow::Error::from)?;
        }
        index_html.push_str("</ul></section>");
    }

    index_html.push_str("</body></html>");
    std::fs::write(out_dir.join("index.html"), index_html).map_err(anyhow::Error::from)?;
    println!(
        "Exported static Time Capsule archive to {}: {} public boards, {} topics, {} posts, {} media files.",
        out_dir.display(),
        public_boards.len(),
        exported_topics,
        exported_posts,
        exported_files
    );
    Ok(())
}
