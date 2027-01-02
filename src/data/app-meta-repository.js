/**
 * Single values of `app_meta` for this process's own background work. What the
 * Settings pages read, and every change, is CreatorCrate Core's.
 */
export function createAppMetaRepository(db) {
  const getValueStmt = db.prepare(
    'SELECT value FROM app_meta WHERE key = ?'
  );
  return {
    getValue(key) {
      const row = getValueStmt.get(key);
      return row ? row.value : undefined;
    },
  };
}
