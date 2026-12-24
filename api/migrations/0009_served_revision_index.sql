-- The served revisions of each version, newest last: what
-- current_revisions seeks to find a version's current one.
CREATE INDEX revisions_served ON revisions (scope, name, version, published_at, revision)
    WHERE verification = 'verified' AND archived_at IS NOT NULL;

-- The same rows as before (per version, the verified revision in
-- ARCHIVES with the newest published_at, revision id breaking a tie).
-- The index serves the row-value comparison, so each revision costs one
-- seek. Without the `+`, SQLite seeks on published_at alone.
DROP VIEW current_revisions;
CREATE VIEW current_revisions AS
SELECT r.* FROM revisions r
WHERE r.verification = 'verified' AND r.archived_at IS NOT NULL
AND NOT EXISTS (
    SELECT 1 FROM revisions s
    WHERE s.scope = r.scope AND s.name = r.name AND s.version = r.version
    AND s.verification = 'verified' AND s.archived_at IS NOT NULL
    AND (s.published_at, s.revision) > (r.published_at, +r.revision)
);
