//! Axum HTTP router, MiniJinja multi-theme renderer, and HTMX handlers for Boardwright.
#![recursion_limit = "256"]

pub mod admin_handlers;
pub mod auth_handlers;
pub mod auth_middleware;
pub mod beyond_handlers;
pub mod client_ip;
pub mod composer_handlers;
pub mod config;
pub mod ecosystem_handlers;
pub mod error;
pub mod feature_handlers;
pub mod feed_handlers;
pub mod forum_handlers;
pub mod legacy_redirect;
pub mod live_handlers;
pub mod mailer;
pub mod metrics;
pub mod mod_handlers;
pub mod plugin_ecosystem_handlers;
pub mod plugin_handlers;
pub mod plugin_verticals_handlers;
pub mod pm_handlers;
pub mod poll_handlers;
pub mod rate_limit;
pub mod router;
pub mod search_backend;
pub mod security_headers;
pub mod serde_form;
pub mod server;
pub mod settings_handlers;
pub mod social_handlers;
pub mod state;
pub mod themes;
pub mod unread_handlers;
pub mod url;
pub mod v14_handlers;
pub mod v156_handlers;
pub mod v159_admin_handlers;
pub mod v159_oidc_handlers;
pub mod v159_pages_seo_handlers;
pub mod v15_handlers;
pub mod wave2_handlers;
pub mod webhooks;
pub mod worker;

pub const CRATE_NAME: &str = "bw-web";
