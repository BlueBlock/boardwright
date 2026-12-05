-- Boardwright Wave 2 / Plugin Infrastructure & First-Party Plugin Tables

CREATE TABLE IF NOT EXISTS _plugin_migrations (
    plugin_id  TEXT NOT NULL,
    version    BIGINT NOT NULL,
    applied_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (plugin_id, version)
);

CREATE TABLE IF NOT EXISTS plg_embeds_cache (
    url_hash      BYTEA PRIMARY KEY,
    canonical_url TEXT NOT NULL,
    provider      TEXT NOT NULL,
    title         TEXT NOT NULL DEFAULT '',
    description   TEXT NOT NULL DEFAULT '',
    author_name   TEXT NOT NULL DEFAULT '',
    thumbnail_key TEXT,
    card_json     JSONB NOT NULL DEFAULT '{}'::jsonb,
    status        TEXT NOT NULL CHECK (status IN ('ok', 'failed', 'blocked')),
    fetched_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    expires_at    TIMESTAMPTZ NOT NULL
);

CREATE TABLE IF NOT EXISTS plg_bookmarks_items (
    user_id    BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    post_id    BIGINT NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
    note       TEXT NOT NULL DEFAULT '',
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (user_id, post_id)
);

CREATE INDEX IF NOT EXISTS idx_plg_bookmarks_user
    ON plg_bookmarks_items (user_id, created_at DESC);

INSERT INTO board_permissions (profile_id, group_id, permission_key, effect)
VALUES
    (1, 2, 'mod.approve_posts', 'allow'),
    (1, 2, 'mod.edit_any', 'allow'),
    (1, 2, 'mod.delete_any', 'allow'),
    (1, 2, 'mod.lock_any', 'allow'),
    (1, 2, 'mod.sticky', 'allow'),
    (1, 2, 'mod.move', 'allow'),
    (1, 2, 'mod.split_merge', 'allow'),
    (1, 2, 'mod.reply_ban', 'allow'),
    (1, 2, 'mod.reply_locked', 'allow'),
    (1, 2, 'mod.view_ips', 'allow')
ON CONFLICT DO NOTHING;
