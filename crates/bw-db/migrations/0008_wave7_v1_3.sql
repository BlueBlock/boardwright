-- Phase 7 (v1.3):
-- 1. ActivityPub defederation domain blocklists & remote reply tracking
-- 2. Optional freeform topic tags (max 5 tags per topic, RBAC-filtered /tags/{slug})

CREATE TABLE IF NOT EXISTS ap_domain_blocks (
    domain TEXT PRIMARY KEY,
    policy TEXT NOT NULL DEFAULT 'suspend' CHECK (policy IN ('suspend', 'silence')),
    reason TEXT NOT NULL DEFAULT '',
    created_by BIGINT REFERENCES users(id) ON DELETE SET NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS ap_remote_posts (
    activity_id TEXT PRIMARY KEY,
    remote_actor_uri TEXT NOT NULL,
    remote_domain TEXT NOT NULL,
    post_id BIGINT NOT NULL REFERENCES posts(id) ON DELETE CASCADE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_ap_remote_posts_domain
    ON ap_remote_posts (remote_domain, created_at DESC);

CREATE TABLE IF NOT EXISTS topic_tags (
    id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    slug TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS topic_tag_links (
    topic_id BIGINT NOT NULL REFERENCES topics(id) ON DELETE CASCADE,
    tag_id BIGINT NOT NULL REFERENCES topic_tags(id) ON DELETE CASCADE,
    PRIMARY KEY (topic_id, tag_id)
);

CREATE INDEX IF NOT EXISTS idx_topic_tag_links_tag
    ON topic_tag_links (tag_id, topic_id DESC);

INSERT INTO settings (key, value)
VALUES
    ('federation.allow_remote_replies', 'false'::jsonb),
    ('federation.moderate_remote_replies', 'true'::jsonb)
ON CONFLICT (key) DO NOTHING;
