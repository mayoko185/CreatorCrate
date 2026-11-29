-- ID-07.2c — stable result identity of disabled Project asset categories
-- created through a keyed creation operation (creation_operations,
-- migration 049) from a Project's Manage Categories dialog.
--
-- A committed receipt references its category as { kind, id:
-- project_asset_categories.id, key: operation_id }. The numeric id alone is
-- not a permanent identity: a future table-rebuild migration can reset the
-- rowid sequence, and a restored database timeline can hold a different
-- category under the same id. A receipt therefore resolves to a category only
-- when its row here pairs that id with the receipt's own operation id; any
-- other category under a reused id (including a new one that reuses the
-- original's directory slug after it was deleted) is reported as the original
-- result being deleted, never returned in its place.
--
-- One row per keyed creation, written in the same transaction as the
-- category row and the committed receipt. Categories created without a key
-- (every enabled category, every unkeyed caller, Project creation defaults,
-- migrations) have no row and need none. Names, order and enabled state are
-- mutable and are deliberately not part of the identity.
--
-- Each row follows its category: deleting the category (directly or with its
-- Project) cascades it away. Rows are immutable while they exist. Additive
-- only: no existing table or row is changed.
CREATE TABLE project_asset_category_creation_operations (
    category_id INTEGER PRIMARY KEY
        CHECK (typeof(category_id) = 'integer' AND category_id > 0),
    operation_id TEXT NOT NULL UNIQUE
        CHECK (length(operation_id) = 32 AND operation_id NOT GLOB '*[^0-9a-f]*'),
    FOREIGN KEY (category_id) REFERENCES project_asset_categories(id) ON DELETE CASCADE
);

CREATE TRIGGER project_asset_category_creation_operations_immutable
BEFORE UPDATE ON project_asset_category_creation_operations
BEGIN
    SELECT RAISE(ABORT, 'project_asset_category_creation_operations rows are immutable');
END;
