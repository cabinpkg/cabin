-- Daily upload allowances.

-- The daily upload allowances (../docs/remote-registry.md, "Publish"):
-- bytes and upload count admitted per user and per quota class on one
-- UTC day ('YYYY-MM-DD'). A new day is a new row, so nothing resets
-- them; the cron only deletes rows older than yesterday. Charges are
-- never refunded, whatever becomes of the upload.
CREATE TABLE user_daily_upload_usage (
    usage_date TEXT NOT NULL,
    user_id INTEGER NOT NULL REFERENCES users,
    bytes INTEGER NOT NULL,
    uploads INTEGER NOT NULL,
    PRIMARY KEY (usage_date, user_id)
);
CREATE TABLE shared_daily_upload_usage (
    usage_date TEXT NOT NULL,
    quota_class TEXT NOT NULL,
    bytes INTEGER NOT NULL,
    uploads INTEGER NOT NULL,
    PRIMARY KEY (usage_date, quota_class)
);
