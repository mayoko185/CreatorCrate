-- ID-07.2b — stable result identity of Tags and Default Asset categories
-- created through a keyed creation operation (creation_operations,
-- migration 049) from Settings → Tags and Settings → Asset Categories.
--
-- A committed receipt references its entity as { kind, id: <table>.id,
-- key: operation_id }. The numeric id alone is not a permanent identity: a
-- future table-rebuild migration can reset sqlite_sequence, and a restored
-- database timeline can hold a different Tag or category under the same id.
-- A receipt therefore resolves to an entity only when its row here pairs that
-- id with the receipt's own operation id; any other entity under a reused id
-- (including a new one that reuses the original's name after it was deleted)
-- is reported as the original result being deleted, never returned in its
-- place.
--
-- One row per keyed creation, written in the same transaction as the entity
-- row and the committed receipt. Entities created without a key (every
-- unkeyed caller, Project-specific categories, migrations) have no row and
-- need none. Names, slugs, order and enabled state are mutable and are
-- deliberately not part of the identity.
--
-- Each row follows its entity: deleting the Tag or category cascades it away.
-- Rows are immutable while they exist. Additive only: no existing table or
-- row is changed.
CREATE TABLE tag_creation_operations (
    tag_id INTEGER PRIMARY KEY
        CHECK (typeof(tag_id) = 'integer' AND tag_id > 0),
    operation_id TEXT NOT NULL UNIQUE
        CHECK (length(operation_id) = 32 AND operation_id NOT GLOB '*[^0-9a-f]*'),
    FOREIGN KEY (tag_id) REFERENCES tags(id) ON DELETE CASCADE
);

CREATE TRIGGER tag_creation_operations_immutable
BEFORE UPDATE ON tag_creation_operations
BEGIN
    SELECT RAISE(ABORT, 'tag_creation_operations rows are immutable');
END;

CREATE TABLE asset_category_default_creation_operations (
    category_id INTEGER PRIMARY KEY
        CHECK (typeof(category_id) = 'integer' AND category_id > 0),
    operation_id TEXT NOT NULL UNIQUE
        CHECK (length(operation_id) = 32 AND operation_id NOT GLOB '*[^0-9a-f]*'),
    FOREIGN KEY (category_id) REFERENCES asset_category_defaults(id) ON DELETE CASCADE
);

CREATE TRIGGER asset_category_default_creation_operations_immutable
BEFORE UPDATE ON asset_category_default_creation_operations
BEGIN
    SELECT RAISE(ABORT, 'asset_category_default_creation_operations rows are immutable');
END;
