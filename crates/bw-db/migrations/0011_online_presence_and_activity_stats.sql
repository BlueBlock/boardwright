-- Wave 10: Live Online Presence, Simultaneous Peaks, 5-Minute Presence Sampling,
-- All-Time Monthly Activity History, and 7x24 Posting Rhythm Heatmap.

CREATE TABLE IF NOT EXISTS online_presence (
    visitor_key      TEXT PRIMARY KEY,
    user_id          BIGINT REFERENCES users(id) ON DELETE CASCADE,
    is_hidden        BOOLEAN NOT NULL DEFAULT FALSE,
    spider_name      TEXT,
    current_action   TEXT NOT NULL DEFAULT 'index',
    current_board_id BIGINT REFERENCES boards(id) ON DELETE SET NULL,
    current_topic_id BIGINT REFERENCES topics(id) ON DELETE SET NULL,
    last_seen_at     TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_online_presence_last_seen
    ON online_presence (last_seen_at DESC);

CREATE INDEX IF NOT EXISTS idx_online_presence_user_id
    ON online_presence (user_id)
    WHERE user_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS plg_activity_samples (
    sampled_at     TIMESTAMPTZ PRIMARY KEY,
    members_online INTEGER NOT NULL DEFAULT 0 CHECK (members_online >= 0),
    hidden_online  INTEGER NOT NULL DEFAULT 0 CHECK (hidden_online >= 0),
    guests_online  INTEGER NOT NULL DEFAULT 0 CHECK (guests_online >= 0),
    spiders_online INTEGER NOT NULL DEFAULT 0 CHECK (spiders_online >= 0)
);

CREATE INDEX IF NOT EXISTS idx_plg_activity_samples_desc
    ON plg_activity_samples (sampled_at DESC);

CREATE TABLE IF NOT EXISTS plg_activity_peaks (
    scope           TEXT PRIMARY KEY,
    members_peak    INTEGER NOT NULL DEFAULT 0 CHECK (members_peak >= 0),
    members_peak_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    guests_peak     INTEGER NOT NULL DEFAULT 0 CHECK (guests_peak >= 0),
    guests_peak_at  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    total_peak      INTEGER NOT NULL DEFAULT 0 CHECK (total_peak >= 0),
    total_peak_at   TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS plg_activity_monthly (
    year_month          TEXT NOT NULL,
    board_id            BIGINT NOT NULL DEFAULT 0,
    posts_count         INTEGER NOT NULL DEFAULT 0,
    topics_count        INTEGER NOT NULL DEFAULT 0,
    active_users_count  INTEGER NOT NULL DEFAULT 0,
    new_users_count     INTEGER NOT NULL DEFAULT 0,
    peak_members_online INTEGER NOT NULL DEFAULT 0,
    avg_members_online  REAL NOT NULL DEFAULT 0,
    is_frozen           BOOLEAN NOT NULL DEFAULT FALSE,
    PRIMARY KEY (year_month, board_id)
);

CREATE INDEX IF NOT EXISTS idx_plg_activity_monthly_board
    ON plg_activity_monthly (board_id, year_month DESC);

CREATE TABLE IF NOT EXISTS plg_activity_heatmap (
    board_id    BIGINT NOT NULL DEFAULT 0,
    day_of_week SMALLINT NOT NULL CHECK (day_of_week BETWEEN 0 AND 6),
    hour_utc    SMALLINT NOT NULL CHECK (hour_utc BETWEEN 0 AND 23),
    posts_count INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (board_id, day_of_week, hour_utc)
);
