-- v1.5.8: Per-user live updates mode and opt-in browser desktop notifications preference.
ALTER TABLE users
    ADD COLUMN IF NOT EXISTS live_updates_mode TEXT NOT NULL DEFAULT 'banner'
        CHECK (live_updates_mode IN ('off', 'banner', 'auto')),
    ADD COLUMN IF NOT EXISTS desktop_notifications BOOLEAN NOT NULL DEFAULT FALSE;
