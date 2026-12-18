-- Wave 9: Bot / system account flag so non-human accounts can be excluded
-- from "Newest Member" and human member totals on the board index.

ALTER TABLE users
    ADD COLUMN IF NOT EXISTS is_bot BOOLEAN NOT NULL DEFAULT FALSE;
