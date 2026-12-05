-- Boardwright Migration 0006: v1.1 "Beyond Classic Forum" (Wave 2)
-- First-party bw-reactions plugin tables, private staff notes, new-member probation defaults,
-- and self-serve "Download My Data" async ZIP export tracking.

CREATE TABLE IF NOT EXISTS plg_reactions_types (
    reaction_key TEXT PRIMARY KEY,
    emoji        TEXT NOT NULL,
    label        TEXT NOT NULL,
    sort_order   INTEGER NOT NULL DEFAULT 0,
    is_enabled   BOOLEAN NOT NULL DEFAULT TRUE
);

INSERT INTO plg_reactions_types (reaction_key, emoji, label, sort_order, is_enabled) VALUES
    ('like',      '👍', 'Like',      1, TRUE),
    ('helpful',   '💡', 'Helpful',   2, TRUE),
    ('thanks',    '🙏', 'Thanks',    3, TRUE),
    ('celebrate', '🎉', 'Celebrate', 4, TRUE)
ON CONFLICT (reaction_key) DO NOTHING;

CREATE TABLE IF NOT EXISTS plg_reactions_posts (
    post_id      BIGINT NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
    user_id      BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    reaction_key TEXT NOT NULL REFERENCES plg_reactions_types(reaction_key) ON DELETE CASCADE,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (post_id, user_id, reaction_key)
);

CREATE INDEX IF NOT EXISTS idx_plg_reactions_post
    ON plg_reactions_posts (post_id, reaction_key);

-- Private staff-only notes attached to user profiles or topics (never visible to members/guests)
CREATE TABLE IF NOT EXISTS staff_notes (
    id                   BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    target_type          TEXT NOT NULL CHECK (target_type IN ('user', 'topic')),
    target_id            BIGINT NOT NULL,
    author_id            BIGINT REFERENCES users(id) ON DELETE SET NULL,
    author_name_snapshot TEXT NOT NULL,
    body                 TEXT NOT NULL,
    created_at           TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_staff_notes_target
    ON staff_notes (target_type, target_id, created_at DESC);

-- Self-serve GDPR / "Download My Data" ZIP export records
CREATE TABLE IF NOT EXISTS user_data_exports (
    id            BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    user_id       BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    status        TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'ready', 'failed')),
    storage_key   TEXT,
    byte_size     BIGINT NOT NULL DEFAULT 0,
    error_message TEXT NOT NULL DEFAULT '',
    expires_at    TIMESTAMPTZ NOT NULL DEFAULT (NOW() + INTERVAL '7 days'),
    created_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    completed_at  TIMESTAMPTZ
);

CREATE INDEX IF NOT EXISTS idx_user_data_exports_user
    ON user_data_exports (user_id, created_at DESC);

-- Default probation settings (0 = disabled by default so existing communities opt in cleanly)
INSERT INTO settings (key, value) VALUES
    ('security.probation_post_threshold', '0'::jsonb),
    ('security.probation_block_links',    'true'::jsonb)
ON CONFLICT (key) DO NOTHING;
