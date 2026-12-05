-- Phase 6 (v1.2 — Ecosystem, Federation & Importers):
-- 1. Opt-in ActivityPub actor keypairs (encrypted with v2 Dual-AEAD Cascade) & followers
-- 2. Signed Community Center plugin registry default settings

CREATE TABLE IF NOT EXISTS ap_actor_keys (
    actor_key TEXT PRIMARY KEY,
    spki_pem TEXT NOT NULL,
    pkcs8_encrypted TEXT NOT NULL,
    mldsa87_public_key_hex TEXT NOT NULL DEFAULT '',
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS ap_followers (
    id BIGSERIAL PRIMARY KEY,
    board_id BIGINT REFERENCES boards(id) ON DELETE CASCADE,
    follower_actor_uri TEXT NOT NULL,
    follower_inbox_uri TEXT NOT NULL,
    follow_activity_id TEXT NOT NULL DEFAULT '',
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_ap_followers_board_actor
    ON ap_followers (board_id, follower_actor_uri)
    WHERE board_id IS NOT NULL;

CREATE UNIQUE INDEX IF NOT EXISTS idx_ap_followers_site_actor
    ON ap_followers (follower_actor_uri)
    WHERE board_id IS NULL;

CREATE INDEX IF NOT EXISTS idx_ap_followers_board_lookup
    ON ap_followers (board_id, created_at DESC);

INSERT INTO settings (key, value)
VALUES
    ('federation.enabled', 'false'::jsonb),
    ('plugins.registry_url', '""'::jsonb),
    ('plugins.registry_trusted_keys', '[]'::jsonb)
ON CONFLICT (key) DO NOTHING;
