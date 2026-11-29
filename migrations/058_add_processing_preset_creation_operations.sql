-- ID-07.2e — stable result identity of processing presets (Convert,
-- Workflow Prompt, Watermark) saved through a keyed creation operation
-- (creation_operations, migration 049) from Save as preset in the
-- processing dialogs.
--
-- A committed receipt references its preset as { kind: 'processing_preset',
-- id: processing_presets.id, key: operation_id }. The numeric id alone is not
-- a permanent identity: processing_presets.id is a plain INTEGER PRIMARY KEY
-- (no AUTOINCREMENT), so deleting the newest preset lets the next one reuse
-- its id, and a restored database timeline can hold a different preset under
-- the same id. A receipt therefore resolves to a preset only when its row
-- here pairs that id with the receipt's own operation id; any other preset
-- under a reused id (including a new one that reuses the original's name
-- after it was deleted) is reported as the original result being deleted,
-- never returned in its place.
--
-- One row per keyed Save as preset, written in the same transaction as the
-- preset row and the committed receipt. Presets created without a key (every
-- unkeyed caller, bundle imports, seeding) have no row and need none. Names
-- and configurations are editable and deliberately not part of the identity.
--
-- Each row follows its preset: deleting the preset cascades it away. Rows are
-- immutable while they exist. Additive only: no existing table or row is
-- changed.
CREATE TABLE processing_preset_creation_operations (
    preset_id INTEGER PRIMARY KEY
        CHECK (typeof(preset_id) = 'integer' AND preset_id > 0),
    operation_id TEXT NOT NULL UNIQUE
        CHECK (length(operation_id) = 32 AND operation_id NOT GLOB '*[^0-9a-f]*'),
    FOREIGN KEY (preset_id) REFERENCES processing_presets(id) ON DELETE CASCADE
);

CREATE TRIGGER processing_preset_creation_operations_immutable
BEFORE UPDATE ON processing_preset_creation_operations
BEGIN
    SELECT RAISE(ABORT, 'processing_preset_creation_operations rows are immutable');
END;
