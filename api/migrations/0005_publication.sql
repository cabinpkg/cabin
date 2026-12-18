-- The publication pipeline's work list.

-- One row per change to what a package's document and the catalog
-- say: a revision becoming served, a yank, an un-yank. `generation` is
-- the registry's generation the change produced. The row is open until
-- a publish pass that started 15 minutes or more after `created_at`
-- has seen the INDEX bucket hold the package's document and the
-- catalog, rendered at that generation or a later one.
CREATE TABLE publication_jobs (
    generation INTEGER PRIMARY KEY,
    scope TEXT NOT NULL,
    name TEXT NOT NULL,
    created_at TEXT NOT NULL,
    completed_at TEXT,
    FOREIGN KEY (scope, name) REFERENCES packages (scope, name)
);
-- The publish pass's work list and its completing write.
CREATE INDEX publication_jobs_open ON publication_jobs (scope, name, generation)
    WHERE completed_at IS NULL;
-- The cron deletes a publication job thirty days after it completes
-- and reads the newest completion (src/sql/publication.rs,
-- PRUNE_COMPLETED_PUBLICATION_JOBS and PIPELINE_HEALTH): a range scan
-- and a seek of this index, never a read of the whole table.
CREATE INDEX publication_jobs_completed ON publication_jobs (completed_at)
    WHERE completed_at IS NOT NULL;
