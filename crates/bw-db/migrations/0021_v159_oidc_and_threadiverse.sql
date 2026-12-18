-- v1.5.9 Phase 4: Strictly Opt-In Generic OIDC/OAuth2 Login (BP-059)
-- & Threadiverse FEP-1b12 / FEP-7888 Subscribed Federated Boards (BP-060, BP-061)

CREATE TABLE IF NOT EXISTS oidc_providers (
    id                      BIGSERIAL PRIMARY KEY,
    slug                    TEXT NOT NULL UNIQUE,
    display_name            TEXT NOT NULL,
    issuer_url              TEXT NOT NULL,
    authorization_endpoint  TEXT NOT NULL,
    token_endpoint          TEXT NOT NULL,
    userinfo_endpoint       TEXT NOT NULL,
    client_id               TEXT NOT NULL,
    client_secret_encrypted TEXT NOT NULL,
    scopes                  TEXT NOT NULL DEFAULT 'openid profile email',
    enabled                 BOOLEAN NOT NULL DEFAULT TRUE,
    allow_registration      BOOLEAN NOT NULL DEFAULT TRUE,
    created_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at              TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS user_oidc_identities (
    id          BIGSERIAL PRIMARY KEY,
    user_id     BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    provider_id BIGINT NOT NULL REFERENCES oidc_providers(id) ON DELETE CASCADE,
    subject     TEXT NOT NULL,
    email       TEXT NOT NULL DEFAULT '',
    created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (provider_id, subject)
);

CREATE INDEX IF NOT EXISTS idx_user_oidc_identities_user
    ON user_oidc_identities (user_id);

-- Subscribed Federated Boards (BP-061): allowlist-only inbound Group ingestion
CREATE TABLE IF NOT EXISTS ap_board_subscriptions (
    id                   BIGSERIAL PRIMARY KEY,
    board_id             BIGINT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    remote_actor_uri     TEXT NOT NULL,
    remote_inbox_uri     TEXT NOT NULL,
    remote_domain        TEXT NOT NULL,
    mode                 TEXT NOT NULL DEFAULT 'read_only'
                             CHECK (mode IN ('read_only', 'local_discussion', 'two_way')),
    max_retained_topics  INT NOT NULL DEFAULT 200,
    hourly_rate_limit    INT NOT NULL DEFAULT 30,
    status               TEXT NOT NULL DEFAULT 'active'
                             CHECK (status IN ('active', 'paused', 'error')),
    last_synced_at       TIMESTAMPTZ,
    last_error           TEXT,
    created_at           TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (board_id, remote_actor_uri)
);

CREATE INDEX IF NOT EXISTS idx_ap_board_subscriptions_actor
    ON ap_board_subscriptions (remote_actor_uri);

ALTER TABLE topics
    ADD COLUMN IF NOT EXISTS is_federated BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS remote_origin_url TEXT NOT NULL DEFAULT '';
