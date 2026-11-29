-- ID-07.3 — stable result identity of processing preset bundle imports
-- (Convert, Workflow Prompt, Watermark) run through a keyed creation
-- operation (creation_operations, migration 049) from Import presets in the
-- processing dialogs.
--
-- A bundle may hold any number of presets (including none), while a committed
-- receipt holds at most eight result references. A keyed import therefore
-- commits exactly one reference, to its batch:
-- { kind: 'processing_preset_import', id: processing_preset_import_batches.id,
--   key: operation_id }. The batch records the import summary the first
-- answer reported (how many presets were imported and how many were renamed
-- to avoid a name conflict) and, per imported preset, its position in the
-- bundle.
--
-- processing_presets.id is a plain INTEGER PRIMARY KEY (no AUTOINCREMENT): a
-- deleted preset's id can be reused by an unrelated preset. Each batch member
-- row follows its preset (deleting the preset cascades the member away), so
-- a replay lists only presets the batch itself created and still exist, never
-- a preset that merely reuses a deleted member's id or name. Batch ids are
-- AUTOINCREMENT and a batch resolves only while its row pairs that id with
-- the receipt's own operation id.
--
-- Written in the same transaction as the imported presets and the committed
-- receipt. Unkeyed imports, Save as preset and seeding write no batch. Rows
-- are immutable while they exist. Additive only: no existing table or row is
-- changed.
CREATE TABLE processing_preset_import_batches (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    operation_id TEXT NOT NULL UNIQUE
        CHECK (length(operation_id) = 32 AND operation_id NOT GLOB '*[^0-9a-f]*'),
    operation_type TEXT NOT NULL
        CHECK (operation_type IN ('convert', 'workflow-prompt', 'watermark')),
    imported_count INTEGER NOT NULL
        CHECK (typeof(imported_count) = 'integer' AND imported_count >= 0),
    renamed_count INTEGER NOT NULL
        CHECK (typeof(renamed_count) = 'integer' AND renamed_count >= 0 AND renamed_count <= imported_count),
    created_at TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE processing_preset_import_batch_presets (
    batch_id INTEGER NOT NULL
        REFERENCES processing_preset_import_batches(id) ON DELETE CASCADE,
    position INTEGER NOT NULL
        CHECK (typeof(position) = 'integer' AND position >= 0),
    preset_id INTEGER NOT NULL UNIQUE
        CHECK (typeof(preset_id) = 'integer' AND preset_id > 0)
        REFERENCES processing_presets(id) ON DELETE CASCADE,
    PRIMARY KEY (batch_id, position)
);

CREATE TRIGGER processing_preset_import_batches_immutable
BEFORE UPDATE ON processing_preset_import_batches
BEGIN
    SELECT RAISE(ABORT, 'processing_preset_import_batches rows are immutable');
END;

CREATE TRIGGER processing_preset_import_batch_presets_immutable
BEFORE UPDATE ON processing_preset_import_batch_presets
BEGIN
    SELECT RAISE(ABORT, 'processing_preset_import_batch_presets rows are immutable');
END;
