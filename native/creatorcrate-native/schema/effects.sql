-- Native effect and recovery state: candidate schema.
--
-- This file is deliberately outside migrations/, so the application never
-- applies it automatically. The native worker embeds it and refuses to write
-- unless the database holds exactly these objects; the production migration
-- that adopts it must therefore contain these statements unchanged.
--
-- Ownership: Rust writes native_operations, native_operation_items,
-- native_registration_refusals and native_registration_identities. A
-- round's registration transaction writes
-- native_registration_receipts: the native one for a generated operation,
-- the Node.js one for a category deletion.
-- Whether an item belongs to a legacy operation spans two tables, so the
-- Rust persistence methods enforce it: a native insertion refuses a legacy
-- operation, and the adoption of legacy items refuses a native one.
--
-- There is deliberately no foreign key to projects or any other domain table:
-- deleting a project must never cascade into, or orphan the meaning of, an
-- unresolved native record. Records also outlive the database generation they
-- were created in; a record from another generation never authorizes replay
-- by itself.
--
-- Timestamps are UTC epoch milliseconds. operation_id, generation and
-- permit_token are lowercase hex 128-bit values. Paths are relative to the
-- operation's root.
--
-- The 'create_directory' effect (L3-D1) is the only value its item CHECK
-- admits beyond the earlier schema's. A database holding that earlier list,
-- with or without the registration identities below, is upgraded by the
-- native writer, in the same immediate transaction as any REG-05 upgrade, by
-- widening that one CHECK in place (persistence::schema): the stored rows,
-- indexes and foreign keys are kept, and every value the earlier list admits
-- keeps its meaning.

CREATE TABLE native_operations (
    operation_id TEXT NOT NULL PRIMARY KEY
        CHECK (typeof(operation_id) = 'text'
            AND length(operation_id) = 32 AND operation_id NOT GLOB '*[^0-9a-f]*'),
    -- The database generation the record was created in.
    generation TEXT NOT NULL
        CHECK (length(generation) = 32 AND generation NOT GLOB '*[^0-9a-f]*'),
    label TEXT NOT NULL CHECK (typeof(label) = 'text' AND length(label) BETWEEN 1 AND 200),
    project_id INTEGER CHECK (project_id IS NULL OR (typeof(project_id) = 'integer' AND project_id > 0)),
    root_label TEXT NOT NULL
        CHECK (length(root_label) BETWEEN 1 AND 64
            AND root_label GLOB '[a-z]*'
            AND root_label NOT GLOB '*[^a-z0-9._-]*'),
    -- Recorded before the directory is created, so an interrupted preparation
    -- still names the only location it could have created.
    private_dir TEXT NOT NULL
        CHECK (typeof(private_dir) = 'text' AND length(private_dir) BETWEEN 1 AND 4096),
    phase TEXT NOT NULL
        CHECK (phase IN ('preparing', 'executing', 'registering', 'cleanup', 'attention', 'settled')),
    -- Round 0 means no registration permit has been issued.
    registration_round INTEGER NOT NULL DEFAULT 0
        CHECK (typeof(registration_round) = 'integer' AND registration_round >= 0),
    permit_token TEXT
        CHECK (permit_token IS NULL
            OR (length(permit_token) = 32 AND permit_token NOT GLOB '*[^0-9a-f]*')),
    registration_context TEXT
        CHECK (registration_context IS NULL
            OR (typeof(registration_context) = 'text' AND octet_length(registration_context) <= 65536)),
    outcome TEXT
        CHECK (outcome IS NULL
            OR (length(outcome) BETWEEN 1 AND 64
                AND outcome GLOB '[a-z]*'
                AND outcome NOT GLOB '*[^a-z0-9_]*')),
    acknowledged_at INTEGER
        CHECK (acknowledged_at IS NULL OR (typeof(acknowledged_at) = 'integer' AND acknowledged_at >= created_at)),
    created_at INTEGER NOT NULL CHECK (typeof(created_at) = 'integer' AND created_at >= 0),
    updated_at INTEGER NOT NULL CHECK (typeof(updated_at) = 'integer' AND updated_at >= created_at),
    -- Who created the record: a native operation, or the adoption of a legacy
    -- processing recovery record. Never inferred from the label.
    origin TEXT NOT NULL DEFAULT 'native' CHECK (origin IN ('native', 'legacy')),
    -- Immutable historical metadata of an adopted legacy record, kept after
    -- its source rows are retired. Evidence only: it is validated before it is
    -- interpreted, and never grants registration or retention authority.
    legacy TEXT
        CHECK (legacy IS NULL OR (typeof(legacy) = 'text' AND octet_length(legacy) <= 2048)),
    CHECK ((registration_round = 0) = (permit_token IS NULL)),
    CHECK (phase <> 'registering' OR permit_token IS NOT NULL),
    CHECK ((phase = 'settled') = (outcome IS NOT NULL)),
    CHECK (acknowledged_at IS NULL OR phase = 'settled'),
    CHECK ((origin = 'legacy') = (legacy IS NOT NULL)),
    -- An adopted legacy record is never registered.
    CHECK (origin = 'native' OR (registration_round = 0 AND registration_context IS NULL))
);

-- Startup and project-scoped lookups only ever need unresolved records.
CREATE INDEX native_operations_unsettled
    ON native_operations (project_id)
    WHERE phase <> 'settled';

CREATE TABLE native_operation_items (
    operation_id TEXT NOT NULL REFERENCES native_operations (operation_id),
    ordinal INTEGER NOT NULL CHECK (typeof(ordinal) = 'integer' AND ordinal >= 0),
    effect TEXT NOT NULL
        CHECK (effect IN ('publish', 'copy', 'move', 'replace', 'capture', 'remove', 'create_directory')),
    path TEXT NOT NULL CHECK (typeof(path) = 'text' AND length(path) BETWEEN 1 AND 4096),
    source_path TEXT
        CHECK (source_path IS NULL OR (typeof(source_path) = 'text' AND length(source_path) BETWEEN 1 AND 4096)),
    -- The actual physical outcome, never a success flag: a definite refusal is
    -- not_applied, and a failure after the mutation was issued is uncertain.
    state TEXT NOT NULL CHECK (state IN ('planned', 'applied', 'not_applied', 'uncertain')),
    stage_name TEXT
        CHECK (stage_name IS NULL OR (typeof(stage_name) = 'text' AND length(stage_name) BETWEEN 1 AND 255)),
    stage_length INTEGER
        CHECK (stage_length IS NULL
            OR (typeof(stage_length) = 'integer' AND stage_length >= 0 AND stage_name IS NOT NULL)),
    retained_slot TEXT
        CHECK (retained_slot IS NULL OR (typeof(retained_slot) = 'text' AND length(retained_slot) BETWEEN 1 AND 255)),
    retained_kind TEXT
        CHECK (retained_kind IS NULL OR (retained_kind IN ('file', 'directory') AND retained_slot IS NOT NULL)),
    -- 1 while the item's paths must stay protected from other writers.
    pending INTEGER NOT NULL CHECK (pending IN (0, 1)),
    registered_round INTEGER
        CHECK (registered_round IS NULL OR (typeof(registered_round) = 'integer' AND registered_round >= 1)),
    detail TEXT
        CHECK (detail IS NULL OR (typeof(detail) = 'text' AND octet_length(detail) <= 1024)),
    registration_context TEXT
        CHECK (registration_context IS NULL
            OR (typeof(registration_context) = 'text' AND octet_length(registration_context) <= 16384)),
    -- Immutable historical metadata of an adopted legacy item, as for the
    -- operation. Physical recovery state stays in the columns above.
    legacy TEXT
        CHECK (legacy IS NULL OR (typeof(legacy) = 'text' AND octet_length(legacy) <= 2048)),
    -- A legacy item never holds a native retention slot or registration.
    CHECK (legacy IS NULL
        OR (retained_slot IS NULL AND registered_round IS NULL AND registration_context IS NULL)),
    PRIMARY KEY (operation_id, ordinal)
);

CREATE INDEX native_operation_items_pending_path
    ON native_operation_items (path)
    WHERE pending = 1;

CREATE INDEX native_operation_items_pending_source
    ON native_operation_items (source_path)
    WHERE pending = 1 AND source_path IS NOT NULL;

-- Written only inside the round's registration transaction, atomically with
-- the business rows it registers, so its presence proves that round committed.
-- The primary key makes a duplicate or replayed request for the same round
-- fail instead of registering twice. A receipt is never updated, and it stays
-- readable after the operation leaves the registering phase.
CREATE TABLE native_registration_receipts (
    operation_id TEXT NOT NULL REFERENCES native_operations (operation_id),
    registration_round INTEGER NOT NULL
        CHECK (typeof(registration_round) = 'integer' AND registration_round >= 1),
    permit_token TEXT NOT NULL
        CHECK (length(permit_token) = 32 AND permit_token NOT GLOB '*[^0-9a-f]*'),
    -- The registration reply, kept so a lost reply can still settle once.
    reply TEXT NOT NULL CHECK (typeof(reply) = 'text' AND octet_length(reply) <= 65536),
    committed_at INTEGER NOT NULL CHECK (typeof(committed_at) = 'integer' AND committed_at >= 0),
    PRIMARY KEY (operation_id, registration_round)
);

-- The authoritative refusal of a generated operation's round (REG-02):
-- written only inside the native registration transaction that refused the
-- round, atomically with its settlement to attention and with none of the
-- round's business rows, so its presence proves that the business
-- registration positively refused that round under that permit. A round in
-- attention with neither a receipt nor a refusal is unconfirmed, never
-- refused (REG-03): such rounds were left by historical registration that
-- did not tell refusal from failure. A round never has both a receipt and a
-- refusal. A refusal is never updated; only the explicit retry that requests
-- the same round again removes it, in the retry's own transaction.
CREATE TABLE native_registration_refusals (
    operation_id TEXT NOT NULL REFERENCES native_operations (operation_id),
    registration_round INTEGER NOT NULL
        CHECK (typeof(registration_round) = 'integer' AND registration_round >= 1),
    permit_token TEXT NOT NULL
        CHECK (length(permit_token) = 32 AND permit_token NOT GLOB '*[^0-9a-f]*'),
    -- The business reason, cut at a character boundary to fit.
    reason TEXT NOT NULL CHECK (typeof(reason) = 'text' AND octet_length(reason) BETWEEN 1 AND 1024),
    refused_at INTEGER NOT NULL CHECK (typeof(refused_at) = 'integer' AND refused_at >= 0),
    PRIMARY KEY (operation_id, registration_round)
);

-- registration identities (REG-05): everything below this line is the
-- upgrade a database holding only the objects above receives, applied by
-- the native writer in one immediate transaction.
--
-- The full-width ids a generated round's registration returned, one per
-- member and entity role, written only inside that registration's
-- transaction beside the business rows and the receipt, so a committed
-- receipt whose reply carries the identity marker proves its identities
-- complete. They are never derived afterwards from domain tables, and a
-- receipt without the marker predates them: its identities are unknown.
CREATE TABLE native_registration_identities (
    operation_id TEXT NOT NULL,
    registration_round INTEGER NOT NULL
        CHECK (typeof(registration_round) = 'integer' AND registration_round >= 1),
    ordinal INTEGER NOT NULL CHECK (typeof(ordinal) = 'integer' AND ordinal >= 0),
    role TEXT NOT NULL CHECK (role IN ('artifact', 'asset')),
    entity_id INTEGER NOT NULL CHECK (typeof(entity_id) = 'integer' AND entity_id >= 1),
    PRIMARY KEY (operation_id, registration_round, ordinal, role),
    FOREIGN KEY (operation_id, ordinal) REFERENCES native_operation_items (operation_id, ordinal)
) WITHOUT ROWID;
