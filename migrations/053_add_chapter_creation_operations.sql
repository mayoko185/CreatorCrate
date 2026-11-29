-- ID-07.1b — stable result identity of Chapters created through a keyed
-- creation operation (creation_operations, migration 049).
--
-- A committed receipt references its Chapter as { kind, id: chapters.id,
-- key: operation_id }. The numeric id alone is not a permanent identity: a
-- future table-rebuild migration can reset sqlite_sequence, and a restored
-- database timeline can hold a different Chapter under the same id. A receipt
-- therefore resolves to a Chapter only when this row pairs that Chapter id
-- with the receipt's own operation id; any other Chapter under a reused id is
-- reported as the original result being deleted, never returned in its place.
--
-- One row per keyed creation, written in the same transaction as the Chapter
-- row, its Book contents entry and the committed receipt. Chapters created
-- without a key (the native form without script, Book import, and every
-- unkeyed caller) have no row and need none. The title, the parent Book and
-- every other Chapter field are mutable and are deliberately not part of the
-- identity.
--
-- The row follows its Chapter: deleting the Chapter cascades it away (Chapter
-- deletion has no Undo). Rows are immutable while they exist. Additive only:
-- no existing table or row is changed.
CREATE TABLE chapter_creation_operations (
    chapter_id INTEGER PRIMARY KEY
        CHECK (typeof(chapter_id) = 'integer' AND chapter_id > 0),
    operation_id TEXT NOT NULL UNIQUE
        CHECK (length(operation_id) = 32 AND operation_id NOT GLOB '*[^0-9a-f]*'),
    FOREIGN KEY (chapter_id) REFERENCES chapters(id) ON DELETE CASCADE
);

CREATE TRIGGER chapter_creation_operations_immutable
BEFORE UPDATE ON chapter_creation_operations
BEGIN
    SELECT RAISE(ABORT, 'chapter_creation_operations rows are immutable');
END;
