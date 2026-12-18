-- Operator alerts and the mail the registry owes accounts.

-- One row per alert kind the cron has seen firing (src/alerts.rs;
-- README.md, "Alerts"). level is 0 once the kind is healthy
-- again. notified_level is the level the next mail is decided against:
-- the level the operator's last mail named, lowered without a mail
-- when the level falls below it, and 0 again when the kind fires from
-- level 0. src/sql/alerts.rs decides from the two what is owed a mail.
-- since is when the kind left level 0, or returned to it. attempts
-- counts the passes in a row whose mail for this row failed.
CREATE TABLE alerts (
    kind TEXT PRIMARY KEY,
    level INTEGER NOT NULL,
    since TEXT NOT NULL,
    summary TEXT NOT NULL,
    notified_level INTEGER NOT NULL DEFAULT 0,
    notified_at TEXT,
    attempts INTEGER NOT NULL DEFAULT 0,
    attempted_at TEXT
);

-- One row per mail the registry owes an account for something that
-- happened to it (src/notifications.rs; README.md,
-- "Notifications"), written by the batch that makes the event true.
-- kind names what happened, and event tells one occurrence of the kind
-- from another for the same recipient; the three are unique together,
-- so an event recorded twice owes one mail. detail is the JSON the mail
-- is written from. The row holds no address: the cron reads the
-- recipient's notification address when it sends.
-- attempts counts the cron passes that claimed the row and attempted_at
-- is the latest one's time; failure is the error code of that pass's
-- send, NULL when it recorded none. sent_at and message_id record the
-- send the mail service accepted; failed_at closes a row the cron has
-- given up: a permanent failure sets it, and so does the claim of the
-- row's last attempt, until that attempt's send is recorded.
CREATE TABLE notifications (
    id INTEGER PRIMARY KEY,
    kind TEXT NOT NULL,
    event TEXT NOT NULL,
    recipient INTEGER NOT NULL REFERENCES users,
    detail TEXT NOT NULL,
    created_at TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    attempted_at TEXT,
    failure TEXT,
    failed_at TEXT,
    sent_at TEXT,
    message_id TEXT,
    UNIQUE (kind, event, recipient)
);
-- The cron's claim of the next mail to send reads the rows that are
-- neither sent nor given up, oldest first (src/sql/notifications.rs,
-- CLAIM_NOTIFICATION): a scan of this index, never of the settled rows,
-- which stay in the table.
CREATE INDEX notifications_unsettled ON notifications (id)
    WHERE sent_at IS NULL AND failed_at IS NULL;
