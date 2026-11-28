-- ID-04 — stable result identity of Notes Pages created through a keyed
-- creation operation (creation_operations, migration 049).
--
-- A committed receipt references its Page as { kind, id: notes.id, key:
-- operation_id }. The numeric id alone is not a permanent identity: a
-- table-rebuild migration resets sqlite_sequence, and a restored database
-- timeline can hold a different Page under the same id. A receipt therefore
-- resolves to a Page only when this row pairs that Page id with the receipt's
-- own operation id; any other Page under a reused id is reported as the
-- original result being deleted, never returned in its place.
--
-- One row per keyed creation, written in the same transaction as the Page and
-- the committed receipt. Pages created without a key (every existing caller,
-- Book import, Undo-free paths) have no row and need none. Title and Markdown
-- are mutable and are deliberately not part of the identity.
--
-- The row follows its Page: deleting the Page (or its Book/Chapter) cascades
-- it away, and Page deletion Undo captures it in the deletion graph and
-- re-inserts it with the Page's original id, so a legitimately restored Page
-- keeps its result identity. Rows are immutable while they exist.
CREATE TABLE note_creation_operations (
    note_id INTEGER PRIMARY KEY
        CHECK (typeof(note_id) = 'integer' AND note_id > 0),
    operation_id TEXT NOT NULL UNIQUE
        CHECK (length(operation_id) = 32 AND operation_id NOT GLOB '*[^0-9a-f]*'),
    FOREIGN KEY (note_id) REFERENCES notes(id) ON DELETE CASCADE
);

CREATE TRIGGER note_creation_operations_immutable
BEFORE UPDATE ON note_creation_operations
BEGIN
    SELECT RAISE(ABORT, 'note_creation_operations rows are immutable');
END;
