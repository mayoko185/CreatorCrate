-- ID-07.2d — stable result identity of Project Status and Project Type
-- options added through a keyed creation operation (creation_operations,
-- migration 049) from Settings → Defaults.
--
-- Both catalogues are entries of one JSON document each in app_meta
-- ('project_options.status_catalogue', 'project_options.project_type_catalogue'),
-- identified only by their slug `value`, which is reusable: an option can be
-- deleted (with or without Project reassignment) and a new one with the same
-- name, and therefore the same value, added later. A committed receipt
-- therefore references this table, not the value: { kind: 'project_option',
-- id: project_option_creation_operations.id, key: operation_id }, and
-- resolves to an option only while that row pairs the id with the receipt's
-- own operation id AND the catalogue still holds the row's value.
--
-- A row follows its option. The catalogue documents are not changed; instead
-- the triggers below retire a row in the same statement that removes its
-- value from its catalogue (option deletion, any other rewrite of the
-- document that no longer lists it, or removal of the document). A later
-- option under the same value — added with or without a key — is never the
-- original result: the original receipt reports its result as deleted.
-- AUTOINCREMENT keeps retired ids from ever being reused. Color and order
-- changes keep the value and so keep the row.
--
-- One row per keyed addition, written in the same transaction as the
-- catalogue document and the committed receipt. Options added without a key
-- (every unkeyed caller, migrations) have no row and need none. Labels,
-- colors and order are mutable and deliberately not part of the identity.
-- Rows are immutable while they exist. Additive only: no existing table or
-- row is changed.
CREATE TABLE project_option_creation_operations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    catalogue TEXT NOT NULL
        CHECK (catalogue IN ('status', 'projectType')),
    -- The value is the catalogue's own slug of a name of at most 100
    -- characters. Transliteration can expand one character into several
    -- (100 x 'Щ' gives 399), and the catalogue sets no length of its own, so
    -- no upper bound here: any value the catalogue accepts is storable.
    option_value TEXT NOT NULL
        CHECK (length(option_value) >= 1
            AND option_value NOT GLOB '*[^a-z0-9-]*'),
    operation_id TEXT NOT NULL UNIQUE
        CHECK (length(operation_id) = 32 AND operation_id NOT GLOB '*[^0-9a-f]*'),
    UNIQUE (catalogue, option_value)
);

CREATE TRIGGER project_option_creation_operations_immutable
BEFORE UPDATE ON project_option_creation_operations
BEGIN
    SELECT RAISE(ABORT, 'project_option_creation_operations rows are immutable');
END;

-- Any rewrite of a catalogue document retires the rows whose value it no
-- longer lists. A document that is not a JSON object with an `entries` array
-- lists nothing (its options are unavailable), and a renamed key leaves the
-- catalogue it named.
CREATE TRIGGER project_option_creation_operations_retire_on_catalogue_update
AFTER UPDATE ON app_meta
WHEN OLD.key IN ('project_options.status_catalogue', 'project_options.project_type_catalogue')
BEGIN
    DELETE FROM project_option_creation_operations
    WHERE catalogue = CASE OLD.key
            WHEN 'project_options.status_catalogue' THEN 'status'
            ELSE 'projectType'
        END
        AND NOT EXISTS (
            SELECT 1
            FROM json_each(
                CASE
                    WHEN NEW.key = OLD.key
                        AND json_valid(NEW.value)
                        AND json_type(NEW.value, '$.entries') = 'array'
                    THEN NEW.value
                    ELSE '{"entries":[]}'
                END,
                '$.entries'
            ) AS entry
            WHERE CASE
                    WHEN entry.type = 'object' THEN json_extract(entry.value, '$.value')
                END = project_option_creation_operations.option_value
        );
END;

CREATE TRIGGER project_option_creation_operations_retire_on_catalogue_delete
AFTER DELETE ON app_meta
WHEN OLD.key IN ('project_options.status_catalogue', 'project_options.project_type_catalogue')
BEGIN
    DELETE FROM project_option_creation_operations
    WHERE catalogue = CASE OLD.key
            WHEN 'project_options.status_catalogue' THEN 'status'
            ELSE 'projectType'
        END;
END;
