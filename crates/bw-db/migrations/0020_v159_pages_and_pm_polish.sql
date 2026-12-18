-- v1.5.9 Phase 3: Custom Markdown Pages (BP-056) & PM Polish (BP-058)

CREATE TABLE IF NOT EXISTS custom_pages (
    id              BIGSERIAL PRIMARY KEY,
    slug            TEXT NOT NULL UNIQUE,
    title           TEXT NOT NULL,
    body_raw        TEXT NOT NULL DEFAULT '',
    body_html_cache TEXT NOT NULL DEFAULT '',
    visibility      TEXT NOT NULL DEFAULT 'public'
                        CHECK (visibility IN ('public', 'members_only', 'staff_only')),
    pin_header      BOOLEAN NOT NULL DEFAULT FALSE,
    pin_footer      BOOLEAN NOT NULL DEFAULT FALSE,
    sort_order      INT NOT NULL DEFAULT 0,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_custom_pages_nav
    ON custom_pages (sort_order ASC, id ASC)
    WHERE pin_header = TRUE OR pin_footer = TRUE;

-- PM Attachments with strict participant + joined_at_pm_id fence (BP-058)
ALTER TABLE attachments
    ADD COLUMN IF NOT EXISTS pm_message_id BIGINT REFERENCES pm_messages(id) ON DELETE CASCADE;

CREATE INDEX IF NOT EXISTS idx_attachments_pm_message
    ON attachments (pm_message_id)
    WHERE pm_message_id IS NOT NULL;

-- Starred / Pinned PMs & Lock Conversation controls (BP-058)
ALTER TABLE pm_participants
    ADD COLUMN IF NOT EXISTS is_starred BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS is_pinned  BOOLEAN NOT NULL DEFAULT FALSE;

ALTER TABLE pm_conversations
    ADD COLUMN IF NOT EXISTS is_locked BOOLEAN NOT NULL DEFAULT FALSE;
