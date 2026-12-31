/**
 * The legacy `project.json` as earlier versions of the application wrote it,
 * for tests with an installation that still has one. Nothing writes it any more,
 * and only CreatorCrate Core reads it
 * (native/creatorcrate-native/src/ownership/manifest.rs).
 */
export const MANIFEST_FILENAME = 'project.json';

const written = (value) => {
  if (value == null) return null;
  return value.length === 10 ? `${value}T00:00:00.000Z` : `${value.replace(' ', 'T')}.000Z`;
};

/** The manifest of a `projects` row and its `project_asset_categories` rows, in their order. */
export function serializeManifest(project, categories = []) {
  return {
    schemaVersion: 3,
    id: project.id,
    title: project.title,
    slug: project.slug,
    description: project.description ?? '',
    notes: project.notes ?? '',
    tags: [],
    createdAt: written(project.created_at),
    updatedAt: written(project.updated_at),
    patreonUrl: project.patreon_url ?? null,
    thumbnail: null,
    assetCategories: categories.map((category) => ({
      displayName: category.display_name,
      directorySlug: category.directory_slug,
      displayOrder: category.display_order,
      enabled: category.enabled === true || category.enabled === 1,
    })),
  };
}

export const formatManifestJson = (manifest) => `${JSON.stringify(manifest, null, 2)}\n`;
