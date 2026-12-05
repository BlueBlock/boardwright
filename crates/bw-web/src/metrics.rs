//! Runtime Prometheus `/metrics` exposition and counters.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderValue, Request, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use bw_db::jobs::JobsRepo;

use crate::state::AppState;

#[derive(Debug, Default)]
pub struct RuntimeMetrics {
    pub http_requests_total: AtomicU64,
    pub http_errors_5xx_total: AtomicU64,
    pub auth_login_failures_total: AtomicU64,
    pub auth_lockouts_total: AtomicU64,
}

impl RuntimeMetrics {
    pub fn inc_request(&self, is_5xx: bool) {
        self.http_requests_total.fetch_add(1, Ordering::Relaxed);
        if is_5xx {
            self.http_errors_5xx_total.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn inc_auth_failure(&self, locked_out: bool) {
        self.auth_login_failures_total
            .fetch_add(1, Ordering::Relaxed);
        if locked_out {
            self.auth_lockouts_total.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub async fn metrics_counting_middleware(
    State(state): State<AppState>,
    req: Request<Body>,
    next: Next,
) -> Response {
    let res = next.run(req).await;
    state.metrics.inc_request(res.status().is_server_error());
    res
}

pub async fn render_prometheus_metrics(state: &AppState) -> String {
    let total_reqs = state.metrics.http_requests_total.load(Ordering::Relaxed);
    let err_5xx = state.metrics.http_errors_5xx_total.load(Ordering::Relaxed);
    let auth_fail = state
        .metrics
        .auth_login_failures_total
        .load(Ordering::Relaxed);
    let auth_lock = state.metrics.auth_lockouts_total.load(Ordering::Relaxed);

    let view_delta_topics = state.view_deltas.lock().map_or(0, |m| m.len());

    let pool_size = state.pool.size();
    let pool_idle = state.pool.num_idle();
    let counts = JobsRepo::queue_counts(&state.pool)
        .await
        .unwrap_or_default();

    format!(
        "# HELP boardwright_http_requests_total Total HTTP requests processed\n\
         # TYPE boardwright_http_requests_total counter\n\
         boardwright_http_requests_total {total_reqs}\n\
         # HELP boardwright_http_errors_5xx_total Total HTTP 5xx responses\n\
         # TYPE boardwright_http_errors_5xx_total counter\n\
         boardwright_http_errors_5xx_total {err_5xx}\n\
         # HELP boardwright_auth_login_failures_total Failed login attempts\n\
         # TYPE boardwright_auth_login_failures_total counter\n\
         boardwright_auth_login_failures_total {auth_fail}\n\
         # HELP boardwright_auth_lockouts_total Account/IP lockouts triggered\n\
         # TYPE boardwright_auth_lockouts_total counter\n\
         boardwright_auth_lockouts_total {auth_lock}\n\
         # HELP boardwright_db_pool_connections Current total DB pool connections\n\
         # TYPE boardwright_db_pool_connections gauge\n\
         boardwright_db_pool_connections {pool_size}\n\
         # HELP boardwright_db_pool_idle Current idle DB pool connections\n\
         # TYPE boardwright_db_pool_idle gauge\n\
         boardwright_db_pool_idle {pool_idle}\n\
         # HELP boardwright_view_deltas_pending Pending topic view deltas in memory\n\
         # TYPE boardwright_view_deltas_pending gauge\n\
         boardwright_view_deltas_pending {view_delta_topics}\n\
         # HELP boardwright_jobs_queue Background jobs count by status\n\
         # TYPE boardwright_jobs_queue gauge\n\
         boardwright_jobs_queue{{status=\"pending\"}} {}\n\
         boardwright_jobs_queue{{status=\"running\"}} {}\n\
         boardwright_jobs_queue{{status=\"completed\"}} {}\n\
         boardwright_jobs_queue{{status=\"dead\"}} {}\n",
        counts.pending, counts.running, counts.completed, counts.dead
    )
}

async fn metrics_handler(State(state): State<AppState>) -> Response {
    let body = render_prometheus_metrics(&state).await;
    let mut res = (StatusCode::OK, body).into_response();
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
    );
    res
}

pub async fn serve_metrics_listener(state: AppState, bind: &str) -> anyhow::Result<()> {
    let addr: SocketAddr = bind.parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(bind = %addr, "Boardwright Prometheus /metrics listener started");
    let app = Router::new()
        .route("/metrics", get(metrics_handler))
        .with_state(state);
    axum::serve(listener, app).await?;
    Ok(())
}
