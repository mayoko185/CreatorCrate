-- ID-11b.1 — stable result identity of Social Preparation attempts started
-- through a keyed creation operation (creation_operations, migration 049):
-- activation (releases.social-prep.activate) and explicit reissue
-- (releases.social-prep.reissue).
--
-- Preparation sessions are identified by a random UUID, but a committed
-- receipt's result reference needs a positive integer id, so this table gives
-- each keyed attempt one: a receipt references it as
-- { kind: 'social_prep_attempt', id: social_prep_creation_operations.id,
-- key: operation_id }, and resolves to a session only while that row pairs the
-- id with the receipt's own operation id and the session still exists.
--
-- `platforms` is the canonical comma-separated list of platforms the attempt
-- targeted, as the first response reported it; platform ownership moves to
-- later attempts, so it cannot be recomputed from release_social_platforms.
--
-- Launch secrets are never stored here (or in the receipt): the raw intent
-- token exists only in the first response, the session keeps its digest, and
-- a replay identifies the attempt without minting another capability.
--
-- One row per keyed attempt, written in the same transaction as the session,
-- its asset snapshot, the platform reassignment and the committed receipt.
-- Attempts started without a key have no row and need none. The row follows
-- its session: deleting the Release cascades both away. Rows are immutable.
-- Additive only: no existing table or row is changed.
CREATE TABLE social_prep_creation_operations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL UNIQUE,
    operation_id TEXT NOT NULL UNIQUE
        CHECK (length(operation_id) = 32 AND operation_id NOT GLOB '*[^0-9a-f]*'),
    platforms TEXT NOT NULL
        CHECK (length(platforms) > 0),
    FOREIGN KEY (session_id) REFERENCES social_prep_sessions(id) ON DELETE CASCADE
);

CREATE TRIGGER social_prep_creation_operations_immutable
BEFORE UPDATE ON social_prep_creation_operations
BEGIN
    SELECT RAISE(ABORT, 'social_prep_creation_operations rows are immutable');
END;
