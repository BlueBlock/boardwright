-- Boardwright Migration 0005: v1.1 "Beyond Classic Forum" (Wave 1)
-- Threadmarks, cross-device drafts, wiki-grade internal backlinks,
-- per-board accepted solutions, per-topic slow mode, and self-hosted WebAuthn passkeys.

ALTER TABLE boards
    ADD COLUMN IF NOT EXISTS enable_solutions BOOLEAN NOT NULL DEFAULT FALSE;

ALTER TABLE topics
    ADD COLUMN IF NOT EXISTS solution_post_id BIGINT REFERENCES posts(id) ON DELETE SET NULL,
    ADD COLUMN IF NOT EXISTS slow_mode_seconds INTEGER NOT NULL DEFAULT 0 CHECK (slow_mode_seconds >= 0);

CREATE INDEX IF NOT EXISTS idx_topics_board_solution
    ON topics (board_id, solution_post_id)
    WHERE deleted_at IS NULL;

-- 1. Threadmarks (milestone posts inside long threads + Reader Mode)
CREATE TABLE IF NOT EXISTS topic_threadmarks (
    id          BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    topic_id    BIGINT NOT NULL REFERENCES topics(id) ON DELETE CASCADE,
    post_id     BIGINT NOT NULL UNIQUE REFERENCES posts(id) ON DELETE CASCADE,
    label       TEXT NOT NULL,
    category    TEXT NOT NULL DEFAULT 'Milestone',
    created_by  BIGINT REFERENCES users(id) ON DELETE SET NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_topic_threadmarks_topic
    ON topic_threadmarks (topic_id, post_id ASC);

-- 2. Cross-device auto-saved composer drafts
CREATE TABLE IF NOT EXISTS post_drafts (
    user_id     BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    scope_kind  TEXT NOT NULL CHECK (scope_kind IN ('new_topic', 'reply', 'pm')),
    target_id   BIGINT NOT NULL,
    title       TEXT NOT NULL DEFAULT '',
    body_raw    TEXT NOT NULL DEFAULT '',
    body_format TEXT NOT NULL DEFAULT 'markdown',
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (user_id, scope_kind, target_id)
);

CREATE INDEX IF NOT EXISTS idx_post_drafts_updated
    ON post_drafts (updated_at ASC);

-- 3. Wiki-grade internal backlinks ("Mentioned in N other topics")
CREATE TABLE IF NOT EXISTS topic_backlinks (
    source_post_id  BIGINT NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
    source_topic_id BIGINT NOT NULL REFERENCES topics(id) ON DELETE CASCADE,
    target_topic_id BIGINT NOT NULL REFERENCES topics(id) ON DELETE CASCADE,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (source_post_id, target_topic_id)
);

CREATE INDEX IF NOT EXISTS idx_topic_backlinks_target
    ON topic_backlinks (target_topic_id, source_topic_id);

-- 4. Self-hosted Passkeys / WebAuthn Level 2/3 credentials & single-use challenges
CREATE TABLE IF NOT EXISTS user_passkeys (
    id              BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    user_id         BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    credential_id   BYTEA NOT NULL UNIQUE,
    public_key_cose BYTEA NOT NULL,
    algorithm       INTEGER NOT NULL,
    sign_count      BIGINT NOT NULL DEFAULT 0 CHECK (sign_count >= 0),
    label           TEXT NOT NULL DEFAULT 'Passkey',
    last_used_at    TIMESTAMPTZ,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_user_passkeys_user
    ON user_passkeys (user_id, created_at DESC);

CREATE TABLE IF NOT EXISTS webauthn_challenges (
    challenge_hash  BYTEA PRIMARY KEY,
    purpose         TEXT NOT NULL CHECK (purpose IN ('register', 'login')),
    user_id         BIGINT REFERENCES users(id) ON DELETE CASCADE,
    expires_at      TIMESTAMPTZ NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_webauthn_challenges_exp
    ON webauthn_challenges (expires_at);
