/**
 * Single values of `app_meta` for this process's own background work and for
 * writes that need one inside a transaction of theirs. What the Settings pages
 * read and change is CreatorCrate Core's.
 */
export function createAppMetaRepository(db) {
  const getValueStmt = db.prepare(
    'SELECT value FROM app_meta WHERE key = ?'
  );
  const setValueStmt = db.prepare(`
    INSERT INTO app_meta (key, value)
    VALUES (?, ?)
    ON CONFLICT(key) DO UPDATE SET value = excluded.value
    RETURNING value
  `);
  return {
    getValue(key) {
      const row = getValueStmt.get(key);
      return row ? row.value : undefined;
    },

    setValue(key, value) {
      return setValueStmt.get(key, value).value;
    },
  };
}
