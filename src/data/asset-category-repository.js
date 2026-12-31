/**
 * The asset categories of projects (project_asset_categories). A new project
 * gets its own from the default categories (asset_category_defaults), which
 * CreatorCrate Core copies as it creates the project (persistence/projects.rs)
 * and changes (persistence/default_categories.rs); no later change of a default
 * affects a project's category. Core makes every later change of them as well;
 * what is left here is what this process's own processing reads.
 */

const PROJECT_COLUMNS = ['id', 'project_id', 'display_name', 'directory_slug', 'display_order', 'enabled', 'created_at', 'updated_at'];

export function createAssetCategoryRepository(db) {
  const listProjectCategoriesStmt = db.prepare(
    `SELECT ${PROJECT_COLUMNS.join(', ')} FROM project_asset_categories WHERE project_id = ? ORDER BY display_order ASC, id ASC`
  );

  return {
    listProjectCategories(projectId) {
      return listProjectCategoriesStmt.all(projectId);
    },
  };
}
