-- v1.5.9 Phase 2: Privacy-First Rich Embeds v3 thumbnail budget tracking (BP-053)
-- Ensure plg_embeds_cache exists even before plugin migrations run so worker/Control Tower queries always succeed.

CREATE TABLE IF NOT EXISTS plg_embeds_cache (
    url_hash               BYTEA PRIMARY KEY,
    canonical_url          TEXT NOT NULL,
    provider               TEXT NOT NULL,
    title                  TEXT NOT NULL DEFAULT '',
    description            TEXT NOT NULL DEFAULT '',
    author_name            TEXT NOT NULL DEFAULT '',
    thumbnail_key          TEXT,
    card_json              JSONB NOT NULL DEFAULT '{}'::jsonb,
    status                 TEXT NOT NULL CHECK (status IN ('ok', 'failed', 'blocked')),
    fetched_at             TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    expires_at             TIMESTAMPTZ NOT NULL
);

ALTER TABLE plg_embeds_cache
    ADD COLUMN IF NOT EXISTS thumbnail_byte_size BIGINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS thumbnail_content_type TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS last_accessed_at TIMESTAMPTZ NOT NULL DEFAULT NOW();

CREATE INDEX IF NOT EXISTS idx_plg_embeds_cache_thumb_lru
    ON plg_embeds_cache (last_accessed_at ASC)
    WHERE thumbnail_key IS NOT NULL;
