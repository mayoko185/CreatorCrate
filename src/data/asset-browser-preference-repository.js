/**
 * The asset browser preference of a project as the project's own lifecycle
 * writes it: its row when the project is created, and its reset when the
 * category it names is deleted. Both are part of a larger transaction of
 * their caller. CreatorCrate Core reads and changes preferences otherwise
 * (persistence/settings.rs, persistence/category/management.rs).
 */
export function createAssetBrowserPreferenceRepository(db) {
  const ensureProjectPreferenceStmt = db.prepare(`
    INSERT INTO project_asset_browser_preferences (project_id, default_category_mode, default_category_id)
    VALUES (?, 'inherit', NULL)
    ON CONFLICT(project_id) DO NOTHING
  `);
  const resetProjectPreferenceStmt = db.prepare(`
    UPDATE project_asset_browser_preferences
    SET default_category_mode = 'inherit',
        default_category_id = NULL,
        updated_at = datetime('now')
    WHERE project_id = ?
      AND default_category_mode = 'category'
      AND default_category_id = ?
  `);

  return {
    /** Create the explicit inherit row when absent, without changing an existing preference. */
    ensureProjectPreference(projectId) {
      ensureProjectPreferenceStmt.run(projectId);
    },

    /** Reset only a category preference that points at the deleted category. */
    resetProjectPreferenceIfCategory(projectId, categoryId) {
      return resetProjectPreferenceStmt.run(projectId, categoryId).changes > 0;
    },
  };
}
