-- v1.5.6: Per-user posts-per-page preference & opt-in external image mirror cache (BP-020, BP-021).

ALTER TABLE users
    ADD COLUMN IF NOT EXISTS posts_per_page INTEGER
    CHECK (posts_per_page IS NULL OR posts_per_page BETWEEN 5 AND 100);

CREATE TABLE IF NOT EXISTS external_image_cache (
    url_hash         TEXT PRIMARY KEY,
    source_url       TEXT NOT NULL,
    status           TEXT NOT NULL CHECK (status IN ('ok', 'failed', 'purged')),
    blob_key         TEXT,
    content_type     TEXT,
    byte_size        BIGINT NOT NULL DEFAULT 0 CHECK (byte_size >= 0),
    failure_reason   TEXT NOT NULL DEFAULT '',
    retry_count      INTEGER NOT NULL DEFAULT 0 CHECK (retry_count >= 0),
    next_retry_at    TIMESTAMPTZ,
    fetched_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    last_accessed_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_external_image_cache_status_retry
    ON external_image_cache (status, next_retry_at);

CREATE INDEX IF NOT EXISTS idx_external_image_cache_accessed
    ON external_image_cache (last_accessed_at);
