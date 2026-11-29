-- ID-06.1 — stable result identity of Releases created through a keyed
-- creation operation (creation_operations, migration 049).
--
-- A committed receipt references its Release as { kind, id: releases.id,
-- key: operation_id }. The numeric id alone is not a permanent identity: a
-- future table-rebuild migration can reset sqlite_sequence, and a restored
-- database timeline can hold a different Release under the same id. A receipt
-- therefore resolves to a Release only when this row pairs that Release id
-- with the receipt's own operation id; any other Release under a reused id is
-- reported as the original result being deleted, never returned in its place.
--
-- One row per keyed creation, written in the same transaction as the Release
-- graph and the committed receipt. Releases created without a key (every
-- caller not yet integrated) have no row and need none. Title, schedule and
-- every other Release field are mutable and are deliberately not part of the
-- identity.
--
-- The row follows its Release: deleting the Release cascades it away (Release
-- deletion has no Undo). Rows are immutable while they exist. Additive only:
-- no existing table or row is changed.
CREATE TABLE release_creation_operations (
    release_id INTEGER PRIMARY KEY
        CHECK (typeof(release_id) = 'integer' AND release_id > 0),
    operation_id TEXT NOT NULL UNIQUE
        CHECK (length(operation_id) = 32 AND operation_id NOT GLOB '*[^0-9a-f]*'),
    FOREIGN KEY (release_id) REFERENCES releases(id) ON DELETE CASCADE
);

CREATE TRIGGER release_creation_operations_immutable
BEFORE UPDATE ON release_creation_operations
BEGIN
    SELECT RAISE(ABORT, 'release_creation_operations rows are immutable');
END;
