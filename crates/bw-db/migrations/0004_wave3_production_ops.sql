-- Boardwright Wave 3 / Phase 4 Production Operations, Background Jobs, Webhooks,
-- Sandboxed WASM Plugin State, and bw-activity Daily Rollups.

CREATE TABLE IF NOT EXISTS jobs (
    id           BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    kind         TEXT NOT NULL,
    payload      JSONB NOT NULL DEFAULT '{}'::jsonb,
    status       TEXT NOT NULL DEFAULT 'pending'
                 CHECK (status IN ('pending', 'running', 'completed', 'failed', 'dead')),
    priority     SMALLINT NOT NULL DEFAULT 0,
    run_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    attempts     INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    max_attempts INTEGER NOT NULL DEFAULT 5 CHECK (max_attempts > 0),
    last_error   TEXT,
    locked_by    TEXT,
    locked_at    TIMESTAMPTZ,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at   TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_jobs_claimable
    ON jobs (priority DESC, run_at ASC, id ASC)
    WHERE status = 'pending';

CREATE INDEX IF NOT EXISTS idx_jobs_stale_running
    ON jobs (locked_at ASC)
    WHERE status = 'running';

CREATE TABLE IF NOT EXISTS webhooks (
    id               BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    name             TEXT NOT NULL,
    target_url       TEXT NOT NULL,
    secret_encrypted BYTEA NOT NULL,
    events           TEXT[] NOT NULL,
    is_active        BOOLEAN NOT NULL DEFAULT TRUE,
    created_by       BIGINT REFERENCES users(id) ON DELETE SET NULL,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS webhook_deliveries (
    id              BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    webhook_id      BIGINT NOT NULL REFERENCES webhooks(id) ON DELETE CASCADE,
    event_kind      TEXT NOT NULL,
    payload         JSONB NOT NULL,
    response_status SMALLINT,
    attempts        INTEGER NOT NULL DEFAULT 0,
    status          TEXT NOT NULL CHECK (status IN ('pending', 'delivered', 'failed')),
    next_retry_at   TIMESTAMPTZ,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_webhook_deliveries_webhook
    ON webhook_deliveries (webhook_id, created_at DESC);

CREATE TABLE IF NOT EXISTS plg_kv_store (
    plugin_id  TEXT NOT NULL,
    namespace  TEXT NOT NULL DEFAULT '',
    key        TEXT NOT NULL,
    value      JSONB NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (plugin_id, namespace, key)
);

CREATE INDEX IF NOT EXISTS idx_plg_kv_store_value ON plg_kv_store USING GIN (value);

CREATE TABLE IF NOT EXISTS installed_plugins (
    plugin_id               TEXT PRIMARY KEY,
    version                 TEXT NOT NULL,
    source_kind             TEXT NOT NULL
                            CHECK (source_kind IN ('builtin', 'wasm_verified', 'wasm_author_signed', 'wasm_unsigned')),
    bundle_sha256           BYTEA,
    approved_capabilities   TEXT[] NOT NULL DEFAULT '{}',
    approved_http_allowlist TEXT[] NOT NULL DEFAULT '{}',
    status                  TEXT NOT NULL DEFAULT 'disabled'
                            CHECK (status IN ('disabled', 'enabled', 'pending_reapproval', 'quarantined')),
    quarantine_reason       TEXT NOT NULL DEFAULT '',
    installed_at            TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at              TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS plg_activity_daily (
    day                DATE NOT NULL,
    board_id           BIGINT NOT NULL DEFAULT 0,
    posts_count        INTEGER NOT NULL DEFAULT 0,
    topics_count       INTEGER NOT NULL DEFAULT 0,
    active_users_count INTEGER NOT NULL DEFAULT 0,
    new_users_count    INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (day, board_id)
);

