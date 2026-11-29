-- ID-07.2a — stable result identity of Release signatures added through a
-- keyed creation operation (creation_operations, migration 049).
--
-- Release signatures are entries of one JSON document in app_meta
-- ('releases.description_signatures'), identified by a random UUID. A
-- committed receipt's result reference needs a positive integer id, so this
-- table gives each keyed addition one: a receipt references it as
-- { kind: 'release_signature', id: release_signature_creation_operations.id,
-- key: operation_id }, and resolves to a signature only while that row pairs
-- the id with the receipt's own operation id AND the catalogue still holds
-- the row's signature UUID. A signature removed from the catalogue (Delete,
-- or a restored database timeline) is reported as the original result being
-- deleted, never recreated or replaced.
--
-- One row per keyed addition, written in the same transaction as the
-- catalogue document and the committed receipt. Signatures added without a
-- key have no row and need none. The name and body are editable and are
-- deliberately not part of the identity. No foreign key is possible (the
-- catalogue is a JSON document); a row whose signature was deleted is kept,
-- since signature UUIDs are never reused. Rows are immutable. Additive only:
-- no existing table or row is changed.
CREATE TABLE release_signature_creation_operations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    signature_id TEXT NOT NULL UNIQUE
        CHECK (length(signature_id) = 36
            AND signature_id GLOB '[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]'),
    operation_id TEXT NOT NULL UNIQUE
        CHECK (length(operation_id) = 32 AND operation_id NOT GLOB '*[^0-9a-f]*')
);

CREATE TRIGGER release_signature_creation_operations_immutable
BEFORE UPDATE ON release_signature_creation_operations
BEGIN
    SELECT RAISE(ABORT, 'release_signature_creation_operations rows are immutable');
END;
