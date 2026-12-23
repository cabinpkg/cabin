-- Packages, versions and revisions, and the view the read plane serves.

-- `created_by` / `published_by` hold the registry-native users.id as
-- real foreign keys - attribution is always written explicitly, and a
-- provider account id (or any other stray number) can never enter
-- these tables.
CREATE TABLE packages (
    scope TEXT NOT NULL REFERENCES scopes,
    name TEXT NOT NULL,
    created_at TEXT NOT NULL,
    created_by INTEGER NOT NULL REFERENCES users,
    -- The registry's generation (meta, 'catalog_generation') as of the
    -- last change to what the package's document says; 0 until one of
    -- its revisions is served.
    generation INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (scope, name)
);
-- created_at serves the created-today quota count as a range scan.
CREATE INDEX packages_created_by ON packages (created_by, created_at);
-- The `-`/`_` twin guards' lookup; the expression must stay identical
-- to theirs (src/sql/quota.rs, src/sql/admission.rs) to be used, and
-- `name` makes it covering, without which the planner prefers scanning
-- the whole scope through the primary key.
CREATE INDEX packages_folded_name ON packages (scope, REPLACE(name, '_', '-'), name);

-- The resolution-level unit: one row per published version string.
-- Yank state and the download counter are version-level concepts
-- (resolution excludes yanked versions; downloads aggregate across
-- revisions); everything byte-addressed lives in `revisions`.
CREATE TABLE versions (
    scope TEXT NOT NULL,
    name TEXT NOT NULL,
    version TEXT NOT NULL,
    yanked INTEGER NOT NULL DEFAULT 0,
    -- Cumulative download counter (README.md, "Download statistics"):
    -- one approximate, monotonically increasing total per version,
    -- added to by the read plane's batched count of the verified
    -- downloads it answers (src/sql/downloads.rs) and by the
    -- download-log pass (src/sql/download_log.rs).
    downloads INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (scope, name, version),
    FOREIGN KEY (scope, name) REFERENCES packages (scope, name)
);

-- The immutable unit: one row per (scope, name, version, revision).
-- `checksum` holds the canonical `sha256:<64 lowercase hex>` value
-- every surface serializes; `revision` is the leading 16 characters
-- of its hex tail, so byte-identical republication maps onto the
-- existing row; bytes for a given key never change once the row is
-- pending or verified.
--
-- The row is also the record of the upload operation that admitted it
-- (../docs/remote-registry.md, "Publish"); no second ledger exists.
CREATE TABLE revisions (
    scope TEXT NOT NULL,
    name TEXT NOT NULL,
    version TEXT NOT NULL,
    revision TEXT NOT NULL,
    checksum TEXT NOT NULL,
    metadata_json TEXT NOT NULL,
    published_at TEXT NOT NULL,
    archive_size INTEGER NOT NULL,
    published_by INTEGER NOT NULL REFERENCES users,
    -- The asynchronous verification lifecycle (../docs/remote-registry.md,
    -- "Verification lifecycle"): 'pending' (published, not yet
    -- resolvable), 'verified' (passed verification; part of the
    -- registry, and immutable, once archived_at is set), or 'rejected'
    -- (never became part of the registry; the revision may be
    -- republished).
    verification TEXT NOT NULL DEFAULT 'pending',
    verification_reason TEXT,
    verified_at TEXT,
    -- When the row turned 'rejected'; NULL otherwise. With verified_at
    -- it dates the terminal state the upload-id prune counts from.
    rejected_at TEXT,
    -- The client's `Cabin-Upload-Id` (32 lowercase hex) of the upload
    -- operation that produced the row's current generation. It names
    -- the stored object, uploads/<upload_id>.zip, and is cleared thirty
    -- days after the row turns terminal.
    upload_id TEXT,
    -- When that operation first charged the daily upload allowances,
    -- and to which quota class. A resumed operation keeps both: it is
    -- never charged twice, and may return to its released reservation
    -- only within fourteen days of charged_at.
    charged_at TEXT,
    charged_class TEXT,
    -- When the archive was confirmed stored in UPLOADS. A 'pending' row
    -- with NULL here is a reservation: admitted and counted, not yet
    -- something the verifier may see.
    stored_at TEXT,
    -- When the archive was confirmed in ARCHIVES under the revision's
    -- own key. A 'verified' row with NULL here passed verification and
    -- is not served yet; the row is part of the registry from the
    -- moment this is set, and it is never cleared.
    archived_at TEXT CHECK (archived_at IS NULL OR verification = 'verified'),
    PRIMARY KEY (scope, name, version, revision),
    FOREIGN KEY (scope, name, version) REFERENCES versions (scope, name, version)
);
CREATE INDEX revisions_published_by ON revisions (published_by);
-- One upload id names one operation.
CREATE UNIQUE INDEX revisions_upload_id ON revisions (upload_id)
    WHERE upload_id IS NOT NULL;
-- The per-user pending limit's count, reservations included.
CREATE INDEX revisions_pending_by_publisher ON revisions (published_by)
    WHERE verification = 'pending';
-- The cron's three sweeps: reservations past their expiry, pending
-- uploads past the verification deadline, and terminal rows whose
-- upload id is due to be cleared.
CREATE INDEX revisions_reservations ON revisions (published_at)
    WHERE verification = 'pending' AND stored_at IS NULL;
CREATE INDEX revisions_pending_stored ON revisions (stored_at)
    WHERE verification = 'pending';
CREATE INDEX revisions_settled_uploads ON revisions (COALESCE(verified_at, rejected_at))
    WHERE upload_id IS NOT NULL;
-- The daily per-package version quota's day count, which the publish
-- preflight (src/sql/quota.rs) and the admission gates
-- (src/sql/admission.rs) run: a range over the package's revisions of
-- one day, not its history.
CREATE INDEX revisions_published_at ON revisions (scope, name, published_at);
CREATE INDEX revisions_verification ON revisions (verification);
-- The archive placement's work list: verified revisions not yet in
-- ARCHIVES, oldest verdict first.
CREATE INDEX revisions_unarchived ON revisions (verified_at)
    WHERE verification = 'verified' AND archived_at IS NULL;

-- The single definition of "the revision the read plane serves": per
-- version, the verified revision in ARCHIVES with the newest
-- published_at (revision id as the deterministic tie-break).  Every
-- read projection - package documents, search, package detail,
-- reverse dependencies, the source viewer, stats - selects through
-- this view, so "current" can never mean different things on
-- different routes.  Pending and rejected rows, and verified ones
-- whose archive is not in ARCHIVES yet, are invisible here by
-- construction.
CREATE VIEW current_revisions AS
SELECT r.* FROM revisions r
WHERE r.verification = 'verified' AND r.archived_at IS NOT NULL
AND NOT EXISTS (
    SELECT 1 FROM revisions s
    WHERE s.scope = r.scope AND s.name = r.name AND s.version = r.version
    AND s.verification = 'verified' AND s.archived_at IS NOT NULL
    AND (s.published_at > r.published_at
         OR (s.published_at = r.published_at AND s.revision > r.revision))
);
