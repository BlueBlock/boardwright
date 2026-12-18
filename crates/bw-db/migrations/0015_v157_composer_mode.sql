-- v1.5.7: Per-user preferred composer editing mode ('visual' default vs 'source').
ALTER TABLE users
    ADD COLUMN IF NOT EXISTS composer_mode TEXT NOT NULL DEFAULT 'visual'
        CHECK (composer_mode IN ('visual', 'source'));
