import fs from 'node:fs';
import path from 'node:path';
import { createAssetCategoryService } from '../../src/services/asset-category-service.js';

/**
 * A test's own way to look at and prepare the categories of a project, without
 * any decision of the application's: a category that is disabled, has another
 * name or place, or was created without a directory. In the application these
 * are changes of CreatorCrate Core
 * (native/creatorcrate-native/src/persistence/category/management.rs).
 */
export function categoryRecords(db) {
  const columns = 'id, project_id, display_name, directory_slug, display_order, enabled, created_at, updated_at';
  const records = {
    list: (projectId) => db.prepare(`SELECT ${columns} FROM project_asset_categories WHERE project_id = ? ORDER BY display_order, id`).all(projectId),
    find: (categoryId) => db.prepare(`SELECT ${columns} FROM project_asset_categories WHERE id = ?`).get(categoryId),
    /** Appends a disabled category, for which there is no directory. */
    addDisabled(projectId, { displayName, directorySlug }) {
      const { lastInsertRowid } = db.prepare(`INSERT INTO project_asset_categories (project_id, display_name, directory_slug, display_order, enabled)
        SELECT @projectId, @displayName, @directorySlug, COALESCE(MAX(display_order) + 1, 0), 0 FROM project_asset_categories WHERE project_id = @projectId`)
        .run({ projectId, displayName, directorySlug });
      return records.find(lastInsertRowid);
    },
    /** Appends an enabled category, with its directory in that of the project beneath `projectsRoot`. */
    add(projectId, { displayName, directorySlug }, projectsRoot) {
      const { id } = records.addDisabled(projectId, { displayName, directorySlug });
      db.prepare('UPDATE project_asset_categories SET enabled = 1 WHERE id = ?').run(id);
      const directory = db.prepare('SELECT project_dir FROM projects WHERE id = ?').pluck().get(projectId);
      fs.mkdirSync(path.join(projectsRoot, directory, directorySlug));
      return records.find(id);
    },
    rename: (categoryId, displayName) => db.prepare('UPDATE project_asset_categories SET display_name = ? WHERE id = ?').run(displayName, categoryId),
    disable: (categoryId) => db.prepare('UPDATE project_asset_categories SET enabled = 0 WHERE id = ?').run(categoryId),
    reorder(projectId, orderedIds) {
      const place = db.prepare('UPDATE project_asset_categories SET display_order = ? WHERE project_id = ? AND id = ?');
      db.transaction(() => orderedIds.forEach((id, index) => place.run(index, projectId, id)))();
    },
  };
  return records;
}

/** The application's service of what its processing reads of categories, over a test's own records instead of a worker. */
export const assetCategoriesOf = (db) => createAssetCategoryService({
  categories: async (projectId) => ({ categories: categoryRecords(db).list(projectId) }),
});

/** A project's categories under the names tests prepare and look at them with. */
export function createAssetCategoryRepository(db) {
  const find = (projectId, categoryId) => {
    const found = categoryRecords(db).find(categoryId);
    return found?.project_id === projectId ? found : undefined;
  };
  return {
    listProjectCategories: (projectId) => categoryRecords(db).list(projectId),
    findProjectCategoryById: find,
    addProjectCategory({ projectId, displayName, directorySlug, displayOrder, enabled }) {
      const { lastInsertRowid } = db.prepare(`INSERT INTO project_asset_categories (project_id, display_name, directory_slug, display_order, enabled)
        VALUES (?, ?, ?, ?, ?)`).run(projectId, displayName, directorySlug, displayOrder, enabled ? 1 : 0);
      return categoryRecords(db).find(lastInsertRowid);
    },
    setProjectCategoryEnabled(projectId, categoryId, enabled) {
      db.prepare('UPDATE project_asset_categories SET enabled = ? WHERE project_id = ? AND id = ?').run(enabled ? 1 : 0, projectId, categoryId);
      return find(projectId, categoryId);
    },
  };
}
