//! Server startup, DB migration check, signal handling, and graceful shutdown.

use std::net::SocketAddr;
use std::time::Duration;

use bw_db::moderation::AuditRepo;
use bw_db::pool::{connect_pool, run_migrations, run_plugin_migrations};
use bw_db::settings::SettingsRepo;
use bw_plugins::wasm::verify_pinned_disk_plugins;
use tokio::net::TcpListener;

use crate::config::AppConfig;
use crate::metrics::serve_metrics_listener;
use crate::router::build_router;
use crate::state::AppState;
use crate::webhooks::enqueue_domain_event;
use crate::worker::run_job_worker_loop;

pub async fn serve(config: AppConfig) -> anyhow::Result<()> {
    serve_with_options(config, false).await
}

pub async fn serve_with_options(config: AppConfig, dev_switcher: bool) -> anyhow::Result<()> {
    let _urls = config.validate(true)?;
    if dev_switcher {
        config.validate_dev_switcher_loopback()?;
    }
    let pool = connect_pool(&config.database.url, config.database.max_connections).await?;
    run_migrations(&pool).await?;
    let plugin_reg = bw_plugins::build_first_party_registry(pool.clone());
    run_plugin_migrations(&pool, &plugin_reg).await?;

    let settings = SettingsRepo::load_all(&pool).await?;
    std::fs::create_dir_all(&config.storage.data_dir)?;

    let state = AppState::build(
        config.clone(),
        pool.clone(),
        None,
        settings.allow_guest_access,
    )?
    .with_metadata_cache_ttl(Duration::from_secs(5))
    .with_dev_switcher(dev_switcher);
    if dev_switcher {
        state.refresh_dev_switcher_users().await;
        tracing::warn!("DEV SWITCHER ENABLED (loopback only): /__dev/switch-user is active");
    }

    // Verify tamper hashes of enabled disk WASM plugins before serving traffic.
    let tampered = verify_pinned_disk_plugins(&pool, &config.plugins.plugins_dir).await;
    for (plugin_id, expected_sha, observed_sha) in tampered {
        tracing::error!(
            plugin_id = %plugin_id,
            expected_sha256 = %expected_sha,
            observed_sha256 = %observed_sha,
            "disk WASM plugin hash mismatch; plugin quarantined"
        );
        let _ = AuditRepo::record(
            &pool,
            None,
            "system",
            "security.plugin_tampered",
            "plugin",
            None,
            None,
            serde_json::json!({
                "plugin_id": plugin_id,
                "expected_sha256": expected_sha,
                "observed_sha256": observed_sha,
                "quarantined": true,
            }),
        )
        .await;
        enqueue_domain_event(
            &state,
            "security.plugin_tampered",
            serde_json::json!({
                "plugin_id": plugin_id,
                "expected_sha256": expected_sha,
                "observed_sha256": observed_sha,
                "quarantined": true,
            }),
        )
        .await;
    }

    let router = build_router(state.clone());

    let bind_addr: SocketAddr = config.server.bind.parse()?;
    let listener = TcpListener::bind(bind_addr).await?;
    tracing::info!(
        bind = %bind_addr,
        base_path = %state.urls.base_path,
        themes = state.themes.load().list_themes().len(),
        "Boardwright HTTP server listening"
    );

    let flusher_state = state.clone();
    let flusher_handle = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        loop {
            interval.tick().await;
            if flusher_state
                .shutting_down
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                break;
            }
            if let Err(err) = flusher_state.flush_view_counts().await {
                tracing::warn!(error = %err, "failed to flush buffered topic view counts");
            }
        }
    });

    let worker_handle = tokio::spawn(run_job_worker_loop(state.clone()));

    let metrics_handle = if config.metrics.enabled {
        let m_state = state.clone();
        let m_bind = config.metrics.bind.clone();
        Some(tokio::spawn(async move {
            if let Err(err) = serve_metrics_listener(m_state, &m_bind).await {
                tracing::warn!(error = %err, "Prometheus /metrics listener stopped");
            }
        }))
    } else {
        None
    };

    let shutdown_state = state.clone();
    let grace_secs = config.server.shutdown_grace_seconds;
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        wait_for_shutdown_signal().await;
        tracing::info!("shutdown signal received; marking /readyz unavailable");
        shutdown_state.set_shutting_down(true);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let _ = grace_secs;
    })
    .await?;

    flusher_handle.abort();
    worker_handle.abort();
    if let Some(mh) = metrics_handle {
        mh.abort();
    }
    if let Err(err) = state.flush_view_counts().await {
        tracing::warn!(error = %err, "failed final view count flush on shutdown");
    }
    pool.close().await;
    tracing::info!("Boardwright server stopped cleanly");
    Ok(())
}

async fn wait_for_shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}
