//! First-party Boardwright plugins and plugin runtime adapters.

pub mod activity;
pub mod bookmarks;
pub mod embeds;
pub mod reactions;
pub mod registry;
pub mod wasm;

use std::sync::Arc;

use bw_core::plugin::PluginRegistry;
use sqlx::PgPool;

pub const CRATE_NAME: &str = "bw-plugins";

/// Builds the registry of built-in first-party Boardwright plugins
/// (`bw-embeds`, `bw-bookmarks`, `bw-activity`, `bw-reactions`).
#[must_use]
pub fn build_first_party_registry(pool: PgPool) -> PluginRegistry {
    let mut reg = PluginRegistry::new();
    reg.register(Arc::new(embeds::EmbedsPlugin::new(pool.clone())));
    reg.register(Arc::new(bookmarks::BookmarksPlugin::new(pool.clone())));
    reg.register(Arc::new(activity::ActivityPlugin::new(pool.clone())));
    reg.register(Arc::new(reactions::ReactionsPlugin::new(pool)));
    reg
}
