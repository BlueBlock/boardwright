//! Shared application state (`AppState`) passed to Axum handlers and middleware.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use bw_core::blob::BlobStore;
use bw_core::crypto::{SecretCipherSuite, SecretKeyring};
use bw_core::password::{Argon2Config, hash_password};
use bw_core::plugin::PluginRegistry;
use bw_core::rbac::PermissionSnapshot;
use bw_core::types::TopicId;
use bw_db::blob::LocalBlobStore;
use bw_db::forum::ForumRepo;
use bw_db::rbac::RbacRepo;
use bw_db::s3_blob::{S3BlobStore, S3Config};
use bw_db::settings::{SettingsRepo, SiteSettings};
use rand::RngCore;
use rand::rngs::OsRng;
use sqlx::PgPool;
use tokio::sync::{Semaphore, broadcast};
use zeroize::Zeroizing;

use crate::auth_middleware::AuthContext;
use crate::client_ip::ClientIpResolver;
use crate::config::{AppConfig, validate_keyring};
use crate::error::{ConfigError, ThemeError};
use crate::metrics::RuntimeMetrics;
use crate::rate_limit::AuthRateLimiter;
use crate::themes::{DevSwitcherMeta, DevSwitcherUser, ThemeRegistry, ThemeViewMeta};
use crate::url::AppUrl;

#[derive(Clone)]
pub struct SiteMetadataSnapshot {
    pub settings: SiteSettings,
    pub snapshot: PermissionSnapshot,
    pub loaded_at: Instant,
}

/// Lightweight in-process real-time events streamed via optional SSE (`/events/stream`).
#[derive(Debug, Clone)]
pub enum LiveEvent {
    TopicReply {
        topic_id: i64,
        board_id: i64,
        post_id: i64,
        author_id: Option<i64>,
        author_name: String,
    },
    UserAlert {
        user_id: i64,
        kind: String,
        title: String,
        url: String,
    },
    BoardActivity {
        board_id: i64,
        topic_id: i64,
        post_id: i64,
        author_id: Option<i64>,
    },
    TopicLockChanged {
        topic_id: i64,
        board_id: i64,
        is_locked: bool,
        actor_id: Option<i64>,
    },
    PostEdited {
        topic_id: i64,
        board_id: i64,
        post_id: i64,
        editor_id: Option<i64>,
        editor_name: String,
    },
    PostDeleted {
        topic_id: i64,
        board_id: i64,
        post_id: i64,
        actor_id: Option<i64>,
        is_deleted: bool,
    },
    PmMessage {
        conversation_id: i64,
        message_id: i64,
        sender_id: i64,
        sender_name: String,
        recipient_ids: Vec<i64>,
    },
    ReactionUpdate {
        topic_id: i64,
        board_id: i64,
        post_id: i64,
        reaction_key: String,
        count: i64,
        actor_id: Option<i64>,
    },
    PollUpdate {
        topic_id: i64,
        board_id: i64,
        poll_id: i64,
        total_voters: i64,
        choices: Option<Vec<(i64, i32, i64)>>,
        actor_id: Option<i64>,
    },
    ModQueueUpdate {
        delta: i64,
        kind: String,
    },
}

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<AppConfig>,
    pub urls: Arc<AppUrl>,
    pub pool: PgPool,
    pub blob_store: Arc<dyn BlobStore>,
    pub themes: Arc<ArcSwap<ThemeRegistry>>,
    pub ip_resolver: Arc<ClientIpResolver>,
    pub totp_key: [u8; 32],
    pub totp_keyring: SecretKeyring,
    pub webhook_keyring: SecretKeyring,
    pub form_hmac_key: [u8; 32],
    pub hash_semaphore: Arc<Semaphore>,
    pub argon2_config: Argon2Config,
    pub dummy_argon2_hash: Arc<String>,
    pub rate_limiter: Arc<AuthRateLimiter>,
    pub view_deltas: Arc<Mutex<HashMap<TopicId, i64>>>,
    pub presence_throttle: Arc<Mutex<HashMap<String, (Instant, String)>>>,
    pub allow_guest_access: Arc<AtomicBool>,
    pub shutting_down: Arc<AtomicBool>,
    pub metadata_cache: Arc<ArcSwap<Option<SiteMetadataSnapshot>>>,
    pub metadata_cache_ttl: Duration,
    pub plugins: Arc<PluginRegistry>,
    pub dev_switcher_enabled: bool,
    pub dev_switcher_users: Arc<ArcSwap<Vec<DevSwitcherUser>>>,
    pub metrics: Arc<RuntimeMetrics>,
    pub live_tx: broadcast::Sender<LiveEvent>,
    pub sse_active_subscribers: Arc<std::sync::atomic::AtomicUsize>,
    pub sse_lagged_events: Arc<std::sync::atomic::AtomicU64>,
    pub allow_loopback_oidc_for_tests: Arc<AtomicBool>,
    pub allow_loopback_outbound_for_tests: Arc<AtomicBool>,
}

impl AppState {
    pub fn build(
        config: AppConfig,
        pool: PgPool,
        blob_store: Option<Arc<dyn BlobStore>>,
        allow_guest_access: bool,
    ) -> Result<Self, anyhow::Error> {
        let urls = Arc::new(config.validate(false)?);
        let ip_resolver = Arc::new(ClientIpResolver::new(
            &config.network.trusted_proxies,
            &config.network.client_ip_header,
        )?);

        let cipher_suite = SecretCipherSuite::from_config_str(&config.security.secret_cipher)
            .unwrap_or(SecretCipherSuite::CascadeAes256GcmXChaCha20V2);
        let totp_keyring = validate_keyring(
            "security.totp_encryption_key",
            &config.security.totp_encryption_key,
            &config.security.totp_previous_keys,
            cipher_suite,
        )
        .unwrap_or_else(|_| {
            // Ephemeral process key only when running unvalidated tests/dev without TOML secrets
            let mut k = [0u8; 32];
            OsRng.fill_bytes(&mut k);
            SecretKeyring::single(k, cipher_suite)
        });
        let totp_key = totp_keyring.active_key_bytes();
        let webhook_keyring = validate_keyring(
            "security.webhook_encryption_key",
            &config.security.webhook_encryption_key,
            &config.security.webhook_previous_keys,
            cipher_suite,
        )
        .unwrap_or_else(|_| totp_keyring.clone());

        let mut form_hmac_key = [0u8; 32];
        OsRng.fill_bytes(&mut form_hmac_key);

        let argon2_config = Argon2Config {
            memory_kib: config.security.argon2_memory_kib,
            iterations: config.security.argon2_iterations,
            parallelism: config.security.argon2_parallelism,
        };
        let dummy_pw = Zeroizing::new("boardwright-dummy-timing-parity".to_string());
        let dummy_argon2_hash = Arc::new(hash_password(&dummy_pw, argon2_config)?);

        let plugins = Arc::new(bw_plugins::build_first_party_registry(pool.clone()));
        let themes_dir = if config.theme.themes_dir.exists() {
            Some(config.theme.themes_dir.as_path())
        } else {
            None
        };
        let registry = ThemeRegistry::load(themes_dir, Arc::clone(&urls), plugins.all_templates())?;
        let blobs: Arc<dyn BlobStore> = match blob_store {
            Some(b) => b,
            None => match &config.storage.s3 {
                Some(s3) if !s3.bucket.trim().is_empty() => Arc::new(
                    S3BlobStore::new(S3Config {
                        bucket: s3.bucket.clone(),
                        region: s3.region.clone(),
                        endpoint: s3.endpoint.clone(),
                        access_key_id: s3.access_key_id.clone(),
                        secret_access_key: s3.secret_access_key.clone(),
                        presign_ttl_seconds: s3.presign_ttl_seconds,
                    })
                    .map_err(|e| anyhow::anyhow!("invalid S3 storage config: {e}"))?,
                ),
                _ => Arc::new(LocalBlobStore::new(config.storage.data_dir.clone())),
            },
        };

        let max_hashes = config.security.max_concurrent_hashes.max(2);

        let (live_tx, _) = broadcast::channel(256);

        Ok(Self {
            config: Arc::new(config),
            urls,
            pool,
            blob_store: blobs,
            themes: Arc::new(ArcSwap::from_pointee(registry)),
            ip_resolver,
            totp_key,
            totp_keyring,
            webhook_keyring,
            form_hmac_key,
            hash_semaphore: Arc::new(Semaphore::new(max_hashes)),
            argon2_config,
            dummy_argon2_hash,
            rate_limiter: Arc::new(AuthRateLimiter::default()),
            view_deltas: Arc::new(Mutex::new(HashMap::new())),
            presence_throttle: Arc::new(Mutex::new(HashMap::new())),
            allow_guest_access: Arc::new(AtomicBool::new(allow_guest_access)),
            shutting_down: Arc::new(AtomicBool::new(false)),
            metadata_cache: Arc::new(ArcSwap::from_pointee(None)),
            metadata_cache_ttl: Duration::ZERO,
            plugins,
            dev_switcher_enabled: false,
            dev_switcher_users: Arc::new(ArcSwap::from_pointee(Vec::new())),
            metrics: Arc::new(RuntimeMetrics::default()),
            live_tx,
            sse_active_subscribers: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            sse_lagged_events: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            allow_loopback_oidc_for_tests: Arc::new(AtomicBool::new(false)),
            allow_loopback_outbound_for_tests: Arc::new(AtomicBool::new(false)),
        })
    }

    #[must_use]
    pub fn with_dev_switcher(mut self, enabled: bool) -> Self {
        self.dev_switcher_enabled = enabled;
        self
    }

    pub async fn refresh_dev_switcher_users(&self) {
        if !self.dev_switcher_enabled {
            return;
        }
        #[derive(sqlx::FromRow)]
        struct DevUserRow {
            username: String,
            group_name: Option<String>,
            primary_group_id: i64,
        }

        let rows: Result<Vec<DevUserRow>, sqlx::Error> = sqlx::query_as(
            "SELECT u.username, g.name AS group_name, u.primary_group_id
             FROM users u
             LEFT JOIN groups g ON g.id = u.primary_group_id
             WHERE u.status = 'active'
             ORDER BY (u.primary_group_id = 1) DESC, (u.primary_group_id = 2) DESC, u.id ASC
             LIMIT 10",
        )
        .fetch_all(&self.pool)
        .await;

        if let Ok(rows) = rows {
            let users = rows
                .into_iter()
                .map(|row| {
                    let role_short = match row.primary_group_id {
                        1 => "Admin".to_string(),
                        2 => "Mod".to_string(),
                        0 => "Member".to_string(),
                        _ => row.group_name.unwrap_or_else(|| "Member".to_string()),
                    };
                    let label = format!("{} ({})", row.username, role_short);
                    DevSwitcherUser {
                        username: row.username,
                        label,
                    }
                })
                .collect();
            self.dev_switcher_users.store(Arc::new(users));
        }
    }

    pub fn attach_dev_switcher(&self, theme: &mut ThemeViewMeta, auth: Option<&AuthContext>) {
        if !self.dev_switcher_enabled {
            return;
        }
        let current_username = auth
            .and_then(|a| a.session.as_ref())
            .map(|s| s.user.username.clone())
            .unwrap_or_default();
        let users = (**self.dev_switcher_users.load()).clone();
        theme.dev_switcher = Some(DevSwitcherMeta {
            current_username,
            users,
        });
    }

    pub async fn is_plugin_enabled(&self, plugin_id: &str) -> bool {
        let Some(plugin) = self.plugins.get(plugin_id) else {
            return false;
        };
        let default = plugin.metadata().default_enabled;
        match SettingsRepo::get_raw(&self.pool, &format!("plugin.{plugin_id}.enabled")).await {
            Ok(Some(v)) => v.as_bool().unwrap_or(default),
            _ => default,
        }
    }

    #[must_use]
    pub fn with_metadata_cache_ttl(mut self, ttl: Duration) -> Self {
        self.metadata_cache_ttl = ttl;
        self
    }

    pub fn invalidate_metadata_cache(&self) {
        self.metadata_cache.store(Arc::new(None));
    }

    pub async fn load_site_metadata(
        &self,
    ) -> Result<(SiteSettings, PermissionSnapshot), bw_db::error::DbError> {
        if !self.metadata_cache_ttl.is_zero()
            && let Some(cached) = self.metadata_cache.load().as_ref()
            && cached.loaded_at.elapsed() < self.metadata_cache_ttl
        {
            return Ok((cached.settings.clone(), cached.snapshot.clone()));
        }

        let (settings, snapshot) = tokio::try_join!(
            SettingsRepo::load_all(&self.pool),
            RbacRepo::load_permission_snapshot(&self.pool),
        )?;

        if !self.metadata_cache_ttl.is_zero() {
            self.metadata_cache
                .store(Arc::new(Some(SiteMetadataSnapshot {
                    settings: settings.clone(),
                    snapshot: snapshot.clone(),
                    loaded_at: Instant::now(),
                })));
        }

        Ok((settings, snapshot))
    }

    pub fn record_topic_view(&self, topic_id: TopicId) {
        let mut map = self.view_deltas.lock().unwrap_or_else(|p| p.into_inner());
        *map.entry(topic_id).or_insert(0) += 1;
    }

    /// Returns true if a presence write should be emitted to PostgreSQL for `visitor_key`,
    /// throttling identical-location writes to at most once every 60 seconds per visitor.
    pub fn should_record_presence(&self, visitor_key: &str, location_sig: &str) -> bool {
        let now = Instant::now();
        let mut map = self
            .presence_throttle
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if map.len() > 2000 {
            map.retain(|_, (ts, _)| now.duration_since(*ts) < Duration::from_secs(300));
        }
        if let Some((last_ts, last_sig)) = map.get(visitor_key)
            && last_sig == location_sig
            && now.duration_since(*last_ts) < Duration::from_secs(60)
        {
            return false;
        }
        map.insert(visitor_key.to_string(), (now, location_sig.to_string()));
        true
    }

    /// Clears the presence throttle cache for a specific visitor key (e.g., when toggling `hide_online`).
    pub fn clear_presence_throttle(&self, visitor_key: &str) {
        let mut map = self
            .presence_throttle
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        map.remove(visitor_key);
    }

    pub async fn flush_view_counts(&self) -> Result<u64, bw_db::error::DbError> {
        let batch: Vec<(TopicId, i64)> = {
            let mut map = self.view_deltas.lock().unwrap_or_else(|p| p.into_inner());
            if map.is_empty() {
                return Ok(0);
            }
            map.drain().collect()
        };
        ForumRepo::flush_view_counts(&self.pool, &batch).await
    }

    /// Hot-reloads all themes from `config.theme.themes_dir` into the lock-free `ArcSwap`.
    pub fn reload_themes(&self) -> Result<usize, ThemeError> {
        let themes_dir = if self.config.theme.themes_dir.exists() {
            Some(self.config.theme.themes_dir.as_path())
        } else {
            None
        };
        let registry = ThemeRegistry::load(
            themes_dir,
            Arc::clone(&self.urls),
            self.plugins.all_templates(),
        )?;
        let count = registry.list_themes().len();
        self.themes.store(Arc::new(registry));
        Ok(count)
    }

    pub fn set_shutting_down(&self, draining: bool) {
        self.shutting_down.store(draining, Ordering::Relaxed);
    }

    pub fn from_config_error(err: ConfigError) -> anyhow::Error {
        anyhow::anyhow!(err)
    }
}
