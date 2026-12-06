-- Phase 8 (v1.4 — Search Power-Tools, Announcements, Board Templates & Auto-Lock):

CREATE TABLE IF NOT EXISTS saved_searches (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    user_id BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    label TEXT NOT NULL,
    query_text TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_saved_searches_user
    ON saved_searches (user_id, created_at DESC);

CREATE TABLE IF NOT EXISTS announcements (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    board_id BIGINT REFERENCES boards(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    body_html TEXT NOT NULL,
    variant TEXT NOT NULL DEFAULT 'info' CHECK (variant IN ('info', 'warning', 'success')),
    is_active BOOLEAN NOT NULL DEFAULT TRUE,
    starts_at TIMESTAMPTZ,
    ends_at TIMESTAMPTZ,
    created_by BIGINT REFERENCES users(id) ON DELETE SET NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_announcements_active_scope
    ON announcements (is_active, board_id, created_at DESC);

ALTER TABLE boards
    ADD COLUMN IF NOT EXISTS topic_template TEXT NOT NULL DEFAULT '';

ALTER TABLE topics
    ADD COLUMN IF NOT EXISTS auto_lock_at TIMESTAMPTZ;

CREATE INDEX IF NOT EXISTS idx_topics_auto_lock_due
    ON topics (auto_lock_at)
    WHERE auto_lock_at IS NOT NULL AND is_locked = FALSE;
