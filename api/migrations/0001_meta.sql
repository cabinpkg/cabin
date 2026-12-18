-- Canonical registry state. D1 is the source of truth; R2 holds each
-- admitted upload's archive under its own key, uploads/<upload_id>.zip.
--
-- The files in this directory apply in filename order and are the one
-- schema definition; each table's final definition lives in exactly one
-- file. Once applied to a deployed database a file's name and content
-- are fixed and changes arrive as new numbered files (README.md,
-- "Data policy").

-- Registry-wide state that every new database needs. It comes first:
-- destructive maintenance reads meta.launched before it touches
-- anything, so a wipe that stops partway through these files can run
-- again.

CREATE TABLE meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

-- service_mode is the budget-breaker state ('normal' | 'warn' |
-- 'writes_blocked' | 'reads_blocked'; see src/breaker.rs) with its
-- human-readable reason. launched is the data-policy flag
-- (README.md, "Data policy"): 'false' while the registry's data
-- is disposable (pre-launch), flipped to 'true' exactly once, by hand,
-- as a launch-checklist item; every destructive maintenance path
-- (cargo registry-launch-guard) reads it first and refuses while 'true'.
-- catalog_generation counts the changes to what the package documents
-- and the catalog say (publication_jobs); it only grows.
INSERT INTO meta (key, value) VALUES
    ('catalog_generation', '0'),
    ('service_mode', 'normal'),
    ('service_mode_reason', ''),
    ('launched', 'false');

-- When this database's download statistics start: the download-log
-- pass counts no request that started earlier. It is written with the
-- schema, so a database that a wipe makes anew starts at its own
-- making, and a file read against another start than the database's
-- adds nothing (REGISTER_LOG_FILE).
INSERT INTO meta (key, value)
VALUES ('downloads_cutoff', strftime('%Y-%m-%dT%H:%M:%fZ', 'now'));
