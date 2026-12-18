//! First-party Boardwright plugins and plugin runtime adapters.

pub mod activity;
pub mod bluesky;
pub mod bookmarks;
pub mod classifieds;
pub mod downloads;
pub mod embeds;
pub mod gallery;
pub mod reactions;
pub mod registry;
pub mod rss_importer;
pub mod sponsors;
pub mod wasm;

use std::sync::Arc;

use bw_core::plugin::PluginRegistry;
use sqlx::PgPool;

pub const CRATE_NAME: &str = "bw-plugins";

/// Builds the registry of built-in first-party Boardwright plugins.
#[must_use]
pub fn build_first_party_registry(pool: PgPool) -> PluginRegistry {
    let mut reg = PluginRegistry::new();
    reg.register(Arc::new(embeds::EmbedsPlugin::new(pool.clone())));
    reg.register(Arc::new(bookmarks::BookmarksPlugin::new(pool.clone())));
    reg.register(Arc::new(activity::ActivityPlugin::new(pool.clone())));
    reg.register(Arc::new(reactions::ReactionsPlugin::new(pool.clone())));
    reg.register(Arc::new(rss_importer::RssImporterPlugin::new(pool.clone())));
    reg.register(Arc::new(bluesky::BlueskyCrosspostPlugin::new(pool.clone())));
    reg.register(Arc::new(sponsors::SponsorsPlugin::new(pool.clone())));
    reg.register(Arc::new(classifieds::ClassifiedsPlugin::new(pool.clone())));
    reg.register(Arc::new(downloads::DownloadsPlugin::new(pool.clone())));
    reg.register(Arc::new(gallery::GalleryPlugin::new(pool)));
    reg
}
