-- What the outgoing service deleted two Pages of, for the snapshots in tests.rs.
INSERT INTO projects (id, title, slug, status, project_type) VALUES (5, 'Five', 'five', 'idea', 'images'), (6, 'Six', 'six', 'idea', 'images');
INSERT INTO books (id, title, sort_order, created_at) VALUES (7, 'Atlas', 0, '2026-01-01 00:00:01');
INSERT INTO chapters (id, book_id, title, sort_order, created_at) VALUES (8, 7, 'Coast', 0, '2026-01-01 00:00:02');
INSERT INTO notes (id, book_id, chapter_id, title, content, sort_order, created_at, updated_at) VALUES
  (20, 7, NULL, 'First', 'one', 0, '2026-01-02 00:00:00', '2026-01-02 00:00:00'),
  (21, 7, NULL, 'A "quoted" \ title', '# é 漢 🦄' || char(10) || char(13) || char(9) || char(8) || char(12) || char(1) || char(31) || char(127) || char(8232) || '/', 1, '2026-01-02 00:00:01', '2026-01-03 00:00:00'),
  (22, 7, NULL, 'Third', '', 2, '2026-01-02 00:00:02', '2026-01-02 00:00:02'),
  (23, 7, 8, 'Inner', 'x', 0, '2026-01-02 00:00:03', '2026-01-02 00:00:03'),
  (24, 7, 8, 'Last', 'y', 1, '2026-01-02 00:00:04', '2026-01-02 00:00:04');
INSERT INTO book_contents (book_id, item_type, item_id, sort_order) VALUES (7, 'page', 20, 0), (7, 'chapter', 8, 1), (7, 'page', 21, 2), (7, 'page', 22, 3);
INSERT INTO note_projects (note_id, project_id) VALUES (21, 6), (21, 5);
INSERT INTO note_revisions (id, note_id, title, content, project_ids_json, asset_ids_json, source_updated_at, created_at) VALUES
  (31, 21, 'Old', 'was', '[5]', '[]', '2026-01-02 00:00:01', '2026-01-02 12:00:00'),
  (33, 21, 'Older', 'broken', 'not json', '[]', '2026-01-02 00:00:01', '2026-01-02 13:00:00');
INSERT INTO note_creation_operations (note_id, operation_id) VALUES (21, '00000000000000000000000000000abc');
INSERT INTO book_page_preview_settings (book_id, mode, random_count) VALUES (7, 'selected', 3);
INSERT INTO book_page_preview_pages (book_id, page_id) VALUES (7, 21), (7, 24);
