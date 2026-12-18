-- Batch B (v1.5.3): Per-board 1-5 star Topic Ratings (BP-009),
-- Per-user Login IP Allowlist (BP-010), and Self-Hosted Local GIF/Sticker Library (BP-011).

ALTER TABLE boards
    ADD COLUMN IF NOT EXISTS enable_topic_ratings BOOLEAN NOT NULL DEFAULT FALSE;

ALTER TABLE topics
    ADD COLUMN IF NOT EXISTS rating_avg REAL NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS rating_count INTEGER NOT NULL DEFAULT 0;

CREATE TABLE IF NOT EXISTS topic_ratings (
    topic_id   BIGINT NOT NULL REFERENCES topics(id) ON DELETE CASCADE,
    user_id    BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    rating     SMALLINT NOT NULL CHECK (rating BETWEEN 1 AND 5),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (topic_id, user_id)
);

CREATE INDEX IF NOT EXISTS idx_topic_ratings_topic ON topic_ratings (topic_id);

ALTER TABLE users
    ADD COLUMN IF NOT EXISTS allowed_login_cidrs TEXT[] NOT NULL DEFAULT '{}';

CREATE TABLE IF NOT EXISTS local_gifs (
    id          BIGSERIAL PRIMARY KEY,
    slug        TEXT NOT NULL UNIQUE,
    title       TEXT NOT NULL,
    tags        TEXT NOT NULL DEFAULT '',
    mime_type   TEXT NOT NULL,
    storage_key TEXT NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_local_gifs_created ON local_gifs (created_at DESC);
