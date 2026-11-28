-- ID-01: shared idempotent creation-operation ledger and database generation.
--
-- One row per server-issued creation operation. A row is a compact receipt:
-- it never stores a request payload, Markdown draft or uploaded file, only a
-- keyed payload fingerprint and bounded, versioned result references.
--
-- There are deliberately no foreign keys to domain records. A receipt must
-- outlive the entity it created (deleting that entity can never cascade into,
-- or make executable again, the operation that created it).
--
-- Timestamps are UTC epoch milliseconds from the application clock.
-- operation_id and generation are lowercase hex 128-bit random values;
-- owner_key and payload_fingerprint are lowercase hex 256-bit keyed digests.
--
-- States (see ARCHITECTURE.md, "Idempotent creation foundation (ID-01)"):
--   issued    ticket handed out, no payload admitted, nothing created
--   accepted  payload identity bound, no committed result confirmed
--   committed creation succeeded, durable result references recorded
--   rejected  authoritative terminal refusal, creation did not commit
--   closed    durably fenced; a later delivery can never start creation
-- An unused ticket past admission_deadline stays 'issued' (it is expired by
-- time, not by state) until bounded cleanup removes it.
CREATE TABLE creation_operations (
    -- NOT NULL is explicit: in an ordinary rowid table SQLite accepts NULL in
    -- a TEXT PRIMARY KEY, and the CHECK alone would pass NULL (ID-F1).
    operation_id TEXT NOT NULL PRIMARY KEY
        CHECK (typeof(operation_id) = 'text'
            AND length(operation_id) = 32 AND operation_id NOT GLOB '*[^0-9a-f]*'),
    generation TEXT NOT NULL
        CHECK (length(generation) = 32 AND generation NOT GLOB '*[^0-9a-f]*'),
    owner_key TEXT NOT NULL
        CHECK (length(owner_key) = 64 AND owner_key NOT GLOB '*[^0-9a-f]*'),
    operation_type TEXT NOT NULL
        CHECK (length(operation_type) BETWEEN 1 AND 64
            AND operation_type GLOB '[a-z]*'
            AND operation_type NOT GLOB '*[^a-z0-9._-]*'),
    target_scope TEXT NOT NULL
        CHECK (length(target_scope) BETWEEN 1 AND 200
            AND target_scope GLOB '[a-z0-9]*'
            AND target_scope NOT GLOB '*[^a-z0-9:._/-]*'),
    state TEXT NOT NULL
        CHECK (state IN ('issued', 'accepted', 'committed', 'rejected', 'closed')),
    fingerprint_version INTEGER
        CHECK (fingerprint_version IS NULL
            OR (typeof(fingerprint_version) = 'integer' AND fingerprint_version BETWEEN 1 AND 255)),
    payload_fingerprint TEXT
        CHECK (payload_fingerprint IS NULL
            OR (length(payload_fingerprint) = 64 AND payload_fingerprint NOT GLOB '*[^0-9a-f]*')),
    issued_at INTEGER NOT NULL CHECK (typeof(issued_at) = 'integer' AND issued_at >= 0),
    admission_deadline INTEGER NOT NULL CHECK (typeof(admission_deadline) = 'integer'),
    accepted_at INTEGER
        CHECK (accepted_at IS NULL OR (typeof(accepted_at) = 'integer' AND accepted_at >= issued_at)),
    resolved_at INTEGER
        CHECK (resolved_at IS NULL OR (typeof(resolved_at) = 'integer' AND resolved_at >= issued_at)),
    updated_at INTEGER NOT NULL CHECK (typeof(updated_at) = 'integer' AND updated_at >= issued_at),
    result_version INTEGER
        CHECK (result_version IS NULL
            OR (typeof(result_version) = 'integer' AND result_version BETWEEN 1 AND 255)),
    result_refs TEXT
        CHECK (result_refs IS NULL
            OR (length(CAST(result_refs AS BLOB)) <= 1024
                AND json_valid(result_refs)
                AND json_type(result_refs) = 'array')),
    outcome_code TEXT
        CHECK (outcome_code IS NULL
            OR (length(outcome_code) BETWEEN 1 AND 64
                AND outcome_code GLOB '[A-Z]*'
                AND outcome_code NOT GLOB '*[^A-Z0-9_]*')),
    CHECK (admission_deadline > issued_at),
    CHECK ((fingerprint_version IS NULL) = (payload_fingerprint IS NULL)),
    CHECK ((result_version IS NULL) = (result_refs IS NULL)),
    CHECK (resolved_at IS NULL OR accepted_at IS NULL OR resolved_at >= accepted_at),
    -- State-dependent shape. Payload identity is bound exactly when the
    -- operation was admitted; result references exist only on commit.
    CHECK (
        (state = 'issued'
            AND payload_fingerprint IS NULL AND accepted_at IS NULL
            AND resolved_at IS NULL AND result_refs IS NULL AND outcome_code IS NULL)
        OR (state = 'accepted'
            AND payload_fingerprint IS NOT NULL AND accepted_at IS NOT NULL
            AND resolved_at IS NULL AND result_refs IS NULL AND outcome_code IS NULL)
        OR (state = 'committed'
            AND payload_fingerprint IS NOT NULL AND accepted_at IS NOT NULL
            AND resolved_at IS NOT NULL AND result_refs IS NOT NULL AND outcome_code IS NULL)
        OR (state = 'rejected'
            AND payload_fingerprint IS NOT NULL AND accepted_at IS NOT NULL
            AND resolved_at IS NOT NULL AND result_refs IS NULL AND outcome_code IS NOT NULL)
        OR (state = 'closed'
            AND (payload_fingerprint IS NULL) = (accepted_at IS NULL)
            AND resolved_at IS NOT NULL AND result_refs IS NULL AND outcome_code IS NOT NULL)
    )
);

-- Owner-scoped recovery: an owner's operations for one type and target.
CREATE INDEX creation_operations_owner_scope_idx
    ON creation_operations (owner_key, operation_type, target_scope, issued_at);

-- Bounded cleanup of unused tickets only.
CREATE INDEX creation_operations_unadmitted_deadline_idx
    ON creation_operations (admission_deadline)
    WHERE state = 'issued';

-- Persistent invariants enforced below the repository, so no arbitrary
-- UPDATE or DELETE can reopen a terminal receipt or forge an admission.
CREATE TRIGGER creation_operations_insert_issued_only
BEFORE INSERT ON creation_operations
WHEN NEW.state <> 'issued'
BEGIN
    SELECT RAISE(ABORT, 'creation_operations: new operations start issued');
END;

-- An operation identity is minted exactly once. SQLite's REPLACE conflict
-- resolution (INSERT OR REPLACE, REPLACE INTO) deletes the conflicting row
-- without firing DELETE triggers unless recursive_triggers is on, so the
-- delete guard below cannot protect a receipt from replacement. This BEFORE
-- INSERT guard runs before any conflict resolution, under every conflict
-- clause (including UPSERT) and either recursive_triggers setting, and
-- refuses to recreate an identity that already exists (ID-F1).
CREATE TRIGGER creation_operations_identity_minted_once
BEFORE INSERT ON creation_operations
WHEN EXISTS (SELECT 1 FROM creation_operations WHERE operation_id = NEW.operation_id)
BEGIN
    SELECT RAISE(ABORT, 'creation_operations: an operation identity is never reissued or replaced');
END;

CREATE TRIGGER creation_operations_identity_immutable
BEFORE UPDATE ON creation_operations
WHEN NEW.operation_id IS NOT OLD.operation_id
    OR NEW.generation IS NOT OLD.generation
    OR NEW.owner_key IS NOT OLD.owner_key
    OR NEW.operation_type IS NOT OLD.operation_type
    OR NEW.target_scope IS NOT OLD.target_scope
    OR NEW.issued_at IS NOT OLD.issued_at
    OR NEW.admission_deadline IS NOT OLD.admission_deadline
BEGIN
    SELECT RAISE(ABORT, 'creation_operations: identity is immutable');
END;

CREATE TRIGGER creation_operations_terminal_immutable
BEFORE UPDATE ON creation_operations
WHEN OLD.state IN ('committed', 'rejected', 'closed')
BEGIN
    SELECT RAISE(ABORT, 'creation_operations: terminal receipts are immutable');
END;

CREATE TRIGGER creation_operations_legal_transition
BEFORE UPDATE ON creation_operations
WHEN NOT (
    (OLD.state = 'issued' AND NEW.state IN ('accepted', 'closed'))
    OR (OLD.state = 'accepted' AND NEW.state IN ('committed', 'rejected', 'closed'))
)
BEGIN
    SELECT RAISE(ABORT, 'creation_operations: illegal state transition');
END;

CREATE TRIGGER creation_operations_payload_bound_once
BEFORE UPDATE ON creation_operations
WHEN OLD.payload_fingerprint IS NOT NULL
    AND (NEW.payload_fingerprint IS NOT OLD.payload_fingerprint
        OR NEW.fingerprint_version IS NOT OLD.fingerprint_version
        OR NEW.accepted_at IS NOT OLD.accepted_at)
BEGIN
    SELECT RAISE(ABORT, 'creation_operations: payload identity is bound once');
END;

CREATE TRIGGER creation_operations_delete_unadmitted_only
BEFORE DELETE ON creation_operations
WHEN OLD.state <> 'issued'
BEGIN
    SELECT RAISE(ABORT, 'creation_operations: admitted and terminal receipts are retained');
END;

-- Database generation: identifies this database timeline. It is stable across
-- process restarts and rotated only when a managed restore adopts a snapshot.
-- randomblob() supplies uniqueness here (the value is not secret); rotation
-- uses the application's cryptographic RNG.
INSERT INTO app_meta (key, value)
VALUES ('creation_operation_generation', lower(hex(randomblob(16))));

CREATE TRIGGER app_meta_creation_generation_insert
BEFORE INSERT ON app_meta
WHEN NEW.key = 'creation_operation_generation'
    AND NOT (length(NEW.value) = 32 AND NEW.value NOT GLOB '*[^0-9a-f]*')
BEGIN
    SELECT RAISE(ABORT, 'app_meta: creation generation must be 128-bit lowercase hex');
END;

CREATE TRIGGER app_meta_creation_generation_update
BEFORE UPDATE ON app_meta
WHEN OLD.key = 'creation_operation_generation'
    AND (NEW.key IS NOT OLD.key
        OR NOT (length(NEW.value) = 32 AND NEW.value NOT GLOB '*[^0-9a-f]*')
        OR NEW.value = OLD.value)
BEGIN
    SELECT RAISE(ABORT, 'app_meta: creation generation only rotates to a new 128-bit value');
END;

CREATE TRIGGER app_meta_creation_generation_delete
BEFORE DELETE ON app_meta
WHEN OLD.key = 'creation_operation_generation'
BEGIN
    SELECT RAISE(ABORT, 'app_meta: creation generation cannot be removed');
END;
