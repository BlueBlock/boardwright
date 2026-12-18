//! Bootstrap configuration loader (`boardwright.toml` + `BW__*` env vars) and fail-fast validator.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as B64_STD, URL_SAFE_NO_PAD as B64_URL};
use bw_core::crypto::{SecretCipherSuite, SecretKeyring};
use ipnet::IpNet;
use serde::{Deserialize, Serialize};

use crate::error::ConfigError;
use crate::url::AppUrl;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub server: ServerConfig,
    pub site: SiteConfig,
    pub database: DatabaseConfig,
    pub storage: StorageConfig,
    pub network: NetworkConfig,
    pub security: SecurityConfig,
    pub theme: ThemeConfig,
    pub plugins: PluginsConfig,
    pub webhooks: WebhooksConfig,
    pub smtp: SmtpConfig,
    pub metrics: MetricsConfig,
    pub logging: LoggingConfig,
    pub search: SearchConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchConfig {
    /// `"postgres"` (default, zero external daemons) or `"meilisearch"` (opt-in external scale engine).
    pub backend: String,
    pub meilisearch_url: String,
    pub meilisearch_api_key: String,
    pub meilisearch_index: String,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            backend: "postgres".to_string(),
            meilisearch_url: String::new(),
            meilisearch_api_key: String::new(),
            meilisearch_index: "boardwright_posts".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    pub bind: String,
    pub shutdown_grace_seconds: u64,
    pub max_request_body_bytes: usize,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind: "127.0.0.1:8080".to_string(),
            shutdown_grace_seconds: 30,
            max_request_body_bytes: 16 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SiteConfig {
    pub public_url: String,
    pub base_path: String,
    pub legacy_base_paths: Vec<String>,
}

impl Default for SiteConfig {
    fn default() -> Self {
        Self {
            public_url: "http://127.0.0.1:8080".to_string(),
            base_path: "/".to_string(),
            legacy_base_paths: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DatabaseConfig {
    pub url: String,
    pub max_connections: u32,
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        Self {
            url: String::new(),
            max_connections: 20,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageConfig {
    pub data_dir: PathBuf,
    pub static_cdn_url: String,
    pub media_cdn_url: String,
    pub x_accel_prefix: String,
    pub s3: Option<S3StorageConfig>,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            data_dir: PathBuf::from("./data"),
            static_cdn_url: String::new(),
            media_cdn_url: String::new(),
            x_accel_prefix: String::new(),
            s3: None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct S3StorageConfig {
    pub bucket: String,
    pub region: String,
    pub endpoint: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub presign_ttl_seconds: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkConfig {
    pub trusted_proxies: Vec<String>,
    pub client_ip_header: String,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            trusted_proxies: vec!["127.0.0.1/32".to_string(), "::1/128".to_string()],
            client_ip_header: "peer".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SecurityConfig {
    pub totp_encryption_key: String,
    pub totp_previous_keys: Vec<String>,
    pub webhook_encryption_key: String,
    pub webhook_previous_keys: Vec<String>,
    /// Active secret-at-rest cipher suite: `"cascade_v2"` (default Dual-AEAD AES-256-GCM + XChaCha20-Poly1305) or `"xchacha20_v1"`.
    pub secret_cipher: String,
    pub max_concurrent_hashes: usize,
    pub argon2_memory_kib: u32,
    pub argon2_iterations: u32,
    pub argon2_parallelism: u32,
    pub register_min_submit_seconds: i64,
}

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            totp_encryption_key: String::new(),
            totp_previous_keys: Vec::new(),
            webhook_encryption_key: String::new(),
            webhook_previous_keys: Vec::new(),
            secret_cipher: "cascade_v2".to_string(),
            max_concurrent_hashes: 4,
            argon2_memory_kib: 19_456,
            argon2_iterations: 2,
            argon2_parallelism: 1,
            register_min_submit_seconds: 3,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeConfig {
    pub themes_dir: PathBuf,
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self {
            themes_dir: PathBuf::from("./themes"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginsConfig {
    pub plugins_dir: PathBuf,
    pub wasm_enabled: bool,
    pub wasm_max_memory_mib: u32,
    pub wasm_render_timeout_ms: u64,
    pub wasm_event_timeout_ms: u64,
    pub allow_unsigned: bool,
    /// Post-quantum `.bwp` signature verification policy: `"any_pqc"` (default) or `"require_dual_pqc"` (both ML-DSA-87 + SLH-DSA-SHAKE-256f).
    pub signature_policy: String,
    pub registry_url: String,
    pub trusted_signing_keys: Vec<String>,
    pub auto_disable_revoked: bool,
    pub circuit_breaker_failures: u32,
    pub circuit_breaker_window_seconds: u64,
}

impl Default for PluginsConfig {
    fn default() -> Self {
        Self {
            plugins_dir: PathBuf::from("./plugins"),
            wasm_enabled: true,
            wasm_max_memory_mib: 16,
            wasm_render_timeout_ms: 50,
            wasm_event_timeout_ms: 2000,
            allow_unsigned: false,
            signature_policy: "any_pqc".to_string(),
            registry_url: String::new(),
            trusted_signing_keys: Vec::new(),
            auto_disable_revoked: false,
            circuit_breaker_failures: 10,
            circuit_breaker_window_seconds: 60,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WebhooksConfig {
    pub allow_private_targets: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SmtpConfig {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub from_address: String,
    pub from_name: String,
    /// Opt-in plaintext SMTP for local test relays (e.g. Mailpit). Always keep `false` in production.
    pub allow_insecure_plaintext: bool,
}

impl Default for SmtpConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            host: String::new(),
            port: 587,
            username: String::new(),
            password: String::new(),
            from_address: "noreply@example.invalid".to_string(),
            from_name: "Boardwright Forum".to_string(),
            allow_insecure_plaintext: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MetricsConfig {
    pub enabled: bool,
    pub bind: String,
}

impl Default for MetricsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: "127.0.0.1:9090".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LoggingConfig {
    pub level: String,
    pub format: String,
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            level: "info".to_string(),
            format: "pretty".to_string(),
        }
    }
}

impl AppConfig {
    /// Loads TOML config (if present) and applies `BW__*` environment variable overrides.
    pub fn load(config_path: Option<&Path>) -> Result<Self, ConfigError> {
        let mut cfg = if let Some(path) = config_path {
            let text = std::fs::read_to_string(path)?;
            toml::from_str::<AppConfig>(&text)?
        } else if Path::new("boardwright.toml").exists() {
            let text = std::fs::read_to_string("boardwright.toml")?;
            toml::from_str::<AppConfig>(&text)?
        } else {
            AppConfig::default()
        };

        cfg.apply_env_overrides()?;
        Ok(cfg)
    }

    pub fn apply_env_overrides(&mut self) -> Result<(), ConfigError> {
        if let Ok(v) = std::env::var("BW__SERVER__BIND") {
            self.server.bind = v;
        }
        if let Ok(v) = std::env::var("BW__SITE__PUBLIC_URL") {
            self.site.public_url = v;
        }
        if let Ok(v) = std::env::var("BW__SITE__BASE_PATH") {
            self.site.base_path = v;
        }
        if let Ok(v) = std::env::var("BW__DATABASE__URL").or_else(|_| std::env::var("DATABASE_URL"))
        {
            self.database.url = v;
        }
        if let Ok(v) = std::env::var("BW__DATABASE__MAX_CONNECTIONS")
            && let Ok(parsed) = v.parse::<u32>()
        {
            self.database.max_connections = parsed;
        }
        if let Ok(v) = std::env::var("BW__STORAGE__DATA_DIR") {
            self.storage.data_dir = PathBuf::from(v);
        }
        if let Ok(v) = std::env::var("BW__STORAGE__STATIC_CDN_URL") {
            self.storage.static_cdn_url = v;
        }
        if let Ok(v) = std::env::var("BW__STORAGE__MEDIA_CDN_URL") {
            self.storage.media_cdn_url = v;
        }
        if let Ok(v) = std::env::var("BW__NETWORK__CLIENT_IP_HEADER") {
            self.network.client_ip_header = v;
        }
        if let Ok(v) = std::env::var("BW__NETWORK__TRUSTED_PROXIES") {
            self.network.trusted_proxies = v
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
        }
        if let Ok(v) = std::env::var("BW__SECURITY__TOTP_ENCRYPTION_KEY") {
            self.security.totp_encryption_key = v;
        }
        if let Ok(v) = std::env::var("BW__SECURITY__TOTP_PREVIOUS_KEYS") {
            self.security.totp_previous_keys = v
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
        }
        if let Ok(v) = std::env::var("BW__SECURITY__WEBHOOK_ENCRYPTION_KEY") {
            self.security.webhook_encryption_key = v;
        }
        if let Ok(v) = std::env::var("BW__SECURITY__WEBHOOK_PREVIOUS_KEYS") {
            self.security.webhook_previous_keys = v
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
        }
        if let Ok(v) = std::env::var("BW__SECURITY__SECRET_CIPHER") {
            self.security.secret_cipher = v;
        }
        if let Ok(v) = std::env::var("BW__THEME__THEMES_DIR") {
            self.theme.themes_dir = PathBuf::from(v);
        }
        if let Ok(v) = std::env::var("BW__PLUGINS__PLUGINS_DIR") {
            self.plugins.plugins_dir = PathBuf::from(v);
        }
        if let Ok(v) = std::env::var("BW__PLUGINS__ALLOW_UNSIGNED") {
            self.plugins.allow_unsigned = v.eq_ignore_ascii_case("true") || v == "1";
        }
        if let Ok(v) = std::env::var("BW__PLUGINS__SIGNATURE_POLICY") {
            self.plugins.signature_policy = v;
        }
        if let Ok(v) = std::env::var("BW__WEBHOOKS__ALLOW_PRIVATE_TARGETS") {
            self.webhooks.allow_private_targets = v.eq_ignore_ascii_case("true") || v == "1";
        }
        if let Ok(v) = std::env::var("BW__SMTP__ENABLED") {
            self.smtp.enabled = v.eq_ignore_ascii_case("true") || v == "1";
        }
        if let Ok(v) = std::env::var("BW__SMTP__HOST") {
            self.smtp.host = v;
        }
        if let Ok(v) = std::env::var("BW__SMTP__PORT")
            && let Ok(p) = v.parse::<u16>()
        {
            self.smtp.port = p;
        }
        if let Ok(v) = std::env::var("BW__SMTP__USERNAME") {
            self.smtp.username = v;
        }
        if let Ok(v) = std::env::var("BW__SMTP__PASSWORD") {
            self.smtp.password = v;
        }
        if let Ok(v) = std::env::var("BW__SMTP__ALLOW_INSECURE_PLAINTEXT") {
            self.smtp.allow_insecure_plaintext = v.eq_ignore_ascii_case("true") || v == "1";
        }
        if let Ok(v) = std::env::var("BW__METRICS__ENABLED") {
            self.metrics.enabled = v.eq_ignore_ascii_case("true") || v == "1";
        }
        if let Ok(v) = std::env::var("BW__METRICS__BIND") {
            self.metrics.bind = v;
        }
        Ok(())
    }

    /// Validates configuration fail-fast according to Spec #8 Section 1.3.
    pub fn validate(&self, require_secrets: bool) -> Result<AppUrl, ConfigError> {
        self.server.bind.parse::<SocketAddr>().map_err(|e| {
            ConfigError::Validation(format!("invalid server.bind '{}': {e}", self.server.bind))
        })?;

        let app_url = AppUrl::from_config(
            &self.site.public_url,
            &self.site.base_path,
            &self.storage.static_cdn_url,
            &self.storage.media_cdn_url,
        )?;

        for legacy in &self.site.legacy_base_paths {
            let _ = crate::url::normalize_base_path(legacy)?;
        }

        for cidr in &self.network.trusted_proxies {
            cidr.parse::<IpNet>().map_err(|e| {
                ConfigError::Validation(format!("invalid network.trusted_proxies '{cidr}': {e}"))
            })?;
        }

        let ip_hdr = self.network.client_ip_header.trim().to_ascii_lowercase();
        if ip_hdr != "peer" && self.network.trusted_proxies.is_empty() {
            return Err(ConfigError::Validation(
                "network.client_ip_header != 'peer' requires non-empty network.trusted_proxies"
                    .to_string(),
            ));
        }

        let suite = SecretCipherSuite::from_config_str(&self.security.secret_cipher)
            .map_err(|e| ConfigError::Validation(e.to_string()))?;

        if require_secrets {
            if self.database.url.trim().is_empty() {
                return Err(ConfigError::Validation(
                    "database.url (or DATABASE_URL / BW__DATABASE__URL) must be set".to_string(),
                ));
            }
            validate_keyring(
                "security.totp_encryption_key",
                &self.security.totp_encryption_key,
                &self.security.totp_previous_keys,
                suite,
            )?;
            validate_keyring(
                "security.webhook_encryption_key",
                &self.security.webhook_encryption_key,
                &self.security.webhook_previous_keys,
                suite,
            )?;
        }

        Ok(app_url)
    }

    /// Rejects enabling the dev user switcher on any non-loopback bind or public URL.
    pub fn validate_dev_switcher_loopback(&self) -> Result<(), ConfigError> {
        let addr: SocketAddr = self.server.bind.parse().map_err(|e| {
            ConfigError::Validation(format!("invalid server.bind '{}': {e}", self.server.bind))
        })?;
        if !addr.ip().is_loopback() {
            return Err(ConfigError::Validation(format!(
                "--dev-switcher requires a loopback server.bind (e.g. 127.0.0.1:8080); got '{}'",
                self.server.bind
            )));
        }

        let public = url::Url::parse(&self.site.public_url).map_err(|e| {
            ConfigError::Validation(format!(
                "invalid site.public_url '{}': {e}",
                self.site.public_url
            ))
        })?;
        let host = public.host_str().unwrap_or("");
        if !matches!(
            host.to_ascii_lowercase().as_str(),
            "localhost" | "127.0.0.1" | "::1" | "[::1]"
        ) {
            return Err(ConfigError::Validation(format!(
                "--dev-switcher requires a localhost/loopback site.public_url; got '{}'",
                self.site.public_url
            )));
        }
        Ok(())
    }
}

pub fn validate_32byte_key(field: &str, raw: &str) -> Result<[u8; 32], ConfigError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains("REPLACE_WITH") {
        return Err(ConfigError::Validation(format!(
            "{field} is missing or still set to a placeholder"
        )));
    }
    let material = trimmed
        .split_once(':')
        .map_or(trimmed, |(_ver, payload)| payload);

    let decoded = if material.len() == 64 && material.bytes().all(|b| b.is_ascii_hexdigit()) {
        hex::decode(material).map_err(|e| ConfigError::Validation(format!("{field}: {e}")))?
    } else {
        B64_STD
            .decode(material)
            .or_else(|_| B64_URL.decode(material))
            .map_err(|e| {
                ConfigError::Validation(format!("{field} must be 32-byte base64/hex: {e}"))
            })?
    };

    if decoded.len() != 32 {
        return Err(ConfigError::Validation(format!(
            "{field} must decode to exactly 32 bytes (got {})",
            decoded.len()
        )));
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&decoded);
    Ok(out)
}

/// Validates and builds a crypto-agile `SecretKeyring` from a primary key (which may be
/// comma-separated for env-var rotation, e.g. `"v2:<new>,v1:<old>"`) plus optional `previous_keys`.
pub fn validate_keyring(
    field: &str,
    primary: &str,
    previous: &[String],
    suite: SecretCipherSuite,
) -> Result<SecretKeyring, ConfigError> {
    let mut keys = Vec::new();
    for part in primary.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        keys.push(validate_32byte_key(field, part)?);
    }
    for prev in previous {
        for part in prev.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            keys.push(validate_32byte_key(field, part)?);
        }
    }
    let mut iter = keys.into_iter();
    let active = iter.next().ok_or_else(|| {
        ConfigError::Validation(format!("{field} is missing or still set to a placeholder"))
    })?;
    Ok(SecretKeyring::with_fallbacks(active, iter.collect(), suite))
}
