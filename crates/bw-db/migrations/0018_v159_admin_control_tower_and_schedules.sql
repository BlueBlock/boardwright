-- BP-047 & BP-050: Registration Anti-Spam Q&A challenges and PostgreSQL-backed
-- configurable scheduled maintenance tasks registry (FOR UPDATE SKIP LOCKED).

CREATE TABLE IF NOT EXISTS registration_qa_challenges (
    id               BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    question         TEXT NOT NULL,
    accepted_answers TEXT NOT NULL, -- newline or comma separated case-insensitive answers
    is_active        BOOLEAN NOT NULL DEFAULT TRUE,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS scheduled_tasks (
    task_key         TEXT PRIMARY KEY,
    display_name     TEXT NOT NULL,
    description      TEXT NOT NULL DEFAULT '',
    enabled          BOOLEAN NOT NULL DEFAULT TRUE,
    interval_seconds INTEGER NOT NULL DEFAULT 3600 CHECK (interval_seconds >= 30),
    last_run_at      TIMESTAMPTZ,
    last_duration_ms BIGINT,
    last_status      TEXT NOT NULL DEFAULT 'never' CHECK (last_status IN ('never', 'ok', 'error')),
    last_error       TEXT NOT NULL DEFAULT '',
    next_run_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    locked_at        TIMESTAMPTZ,
    locked_by        TEXT,
    updated_at       TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_scheduled_tasks_due
    ON scheduled_tasks (enabled, next_run_at)
    WHERE enabled = TRUE;

INSERT INTO scheduled_tasks (task_key, display_name, description, enabled, interval_seconds, next_run_at)
VALUES
    ('reap_stale_locks_and_autolock', 'Reap Stale Job Locks & Auto-Lock Topics', 'Releases crashed worker job locks and applies scheduled topic auto-locks.', TRUE, 60, NOW()),
    ('presence_sample', 'Online Presence Sampler', 'Records 5-minute online presence samples and prunes expired presence rows.', TRUE, 300, NOW()),
    ('activity_rollups', 'Activity Rollups & Heatmap', 'Refreshes daily activity stats, current monthly totals, and 7x24 posting heatmap.', TRUE, 3600, NOW()),
    ('prune_auth_and_drafts', 'Prune Expired Auth, Drafts & Orphan Uploads', 'Cleans expired sessions, tokens, 2FA/WebAuthn challenges, lockouts, and abandoned draft attachments.', TRUE, 3600, NOW()),
    ('prune_jobs_history', 'Prune Completed & Dead Background Jobs', 'Removes aged completed and dead jobs according to configured retention days.', TRUE, 21600, NOW() + INTERVAL '10 minutes'),
    ('prune_expired_exports', 'Prune Expired User Data Export ZIPs', 'Deletes expired self-serve ZIP exports from the database and BlobStore.', TRUE, 21600, NOW() + INTERVAL '15 minutes'),
    ('enforce_cache_budgets', 'Enforce Media & Embed Thumbnail Cache Budgets', 'Applies LRU eviction to external image mirror and embed thumbnail caches when over budget.', TRUE, 3600, NOW() + INTERVAL '20 minutes'),
    ('prune_subscribed_federated', 'Prune Subscribed Federated Board Retention', 'Enforces per-board topic retention caps on subscribed remote ActivityPub boards.', TRUE, 21600, NOW() + INTERVAL '25 minutes'),
    ('db_analyze_tables', 'PostgreSQL Non-Blocking ANALYZE', 'Runs non-blocking ANALYZE on high-churn tables to keep query planner statistics fresh (never VACUUM FULL).', TRUE, 86400, NOW() + INTERVAL '1 hour'),
    ('prune_old_read_notifications', 'Prune Aged Read Notifications (Opt-In)', 'Optionally deletes read notifications older than configured retention days.', FALSE, 86400, NOW() + INTERVAL '1 day'),
    ('purge_old_recycle_bin', 'Purge Aged Recycle Bin Topics (Opt-In)', 'Optionally hard-purges soft-deleted topics older than configured retention days.', FALSE, 86400, NOW() + INTERVAL '1 day')
ON CONFLICT (task_key) DO NOTHING;
