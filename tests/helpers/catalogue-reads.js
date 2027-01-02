/**
 * The catalogue reads of a test's database under the names and shapes the
 * read contracts were first written against, each answered by CreatorCrate
 * Core through the production client (catalogue-core.js). They let one
 * assertion state a contract (which rows, in which order, how many) whatever
 * page or view asks for it; the application itself uses the client.
 */
import { releaseServiceOf } from './release-core.js';
import { catalogueReadsOf } from './catalogue-core.js';

const ROW_EXTRAS = ['tag_ids', 'tags', 'release_usage', 'releases'];

function rowOf(row) {
  const plain = { ...row, release_usage_count: row.release_usage_count ?? row.releases?.length ?? 0 };
  for (const name of ROW_EXTRAS) delete plain[name];
  return plain;
}

const uniqueSorted = (ids) => [...new Set(ids)].sort((left, right) => left - right);
const slides = (rows) => rows.map((row) => ({
  id: row.id, project_id: row.project_id, relative_path: row.relative_path, filename: row.filename,
  extension: row.extension, mime_type: row.mime_type, is_present: row.is_present, size_bytes: row.size_bytes,
  modified_at: row.modified_at, source_animated: row.source_animated, source_generation: row.source_generation,
}));

/** `repository` with the catalogue reads of `db`, all asynchronous. */
export function withCatalogueReads(repository, db) {
  const reads = catalogueReadsOf(db);
  const projectOf = async (id) => await reads.projects.find(id) ?? { id };
  const paged = async (projectId, filters) => reads.assets.page(await projectOf(projectId), filters);
  // Raw values are normalized by the service, as for every Manage Assets page.
  const candidates = releaseServiceOf(db);
  const normalized = ({ pageSize, page, ...raw } = {}) => candidates.normalizeCandidateQuery({
    ...raw,
    page: typeof page === 'number' && page > Number.MAX_SAFE_INTEGER ? String(Number.MAX_SAFE_INTEGER) : page,
    pageSize: typeof pageSize === 'number' ? String(pageSize) : pageSize,
  });
  const managed = ({ releaseId, categoryId, ...raw } = {}) => (
    reads.releases.managedAssets(releaseId, { ...normalized(raw), categoryId })
  );

  return {
    ...repository,
    async findProjectAssetsByCategoryInBrowserOrder(projectId, categoryId, options) {
      return (await reads.assets.category(await projectOf(projectId), categoryId, options)).rows.map(rowOf);
    },
    async findProjectAssetPage(projectId, filters = {}) {
      return (await paged(projectId, filters)).rows.map(rowOf);
    },
    async countProjectAssets(projectId, filters = {}) {
      return (await paged(projectId, { ...filters, page: 1, pageSize: 1 })).total;
    },
    async findProjectAssetSlideshowSequence(projectId, filters = {}) {
      return slides((await paged(projectId, { ...filters, page: 1, pageSize: filters.pageSize === 'all' ? 'all' : 1 })).slideshow);
    },
    async findProjectAssetViewerContext(projectId, assetId, filters = {}) {
      const viewed = await reads.assets.asset(projectId, assetId, filters);
      return viewed?.asset ? rowOf(viewed.asset) : undefined;
    },
    async getProjectAssetNavigationCounts(projectId) {
      return (await reads.projects.workspace(projectId))?.navigation ?? { total: 0, uncategorized: 0, missing: 0, byCategoryId: {} };
    },
    findAssetIdsByProjectId: (projectId) => reads.assets.ids(projectId),
    async listProjectAssetExtensions(projectId) {
      return (await reads.assets.context(projectId))?.extensions ?? [];
    },
    getExtensions(projectId) {
      return this.listProjectAssetExtensions(projectId);
    },
    async listAllAssetExtensions({ includeArchived = false, ...scope } = {}) {
      return includeArchived ? reads.library.extensions({ includeArchived }) : (await reads.library.context(scope)).extensions;
    },
    async findAllAssets(filters = {}) {
      const { limit = 25, offset = 0, sortBy, ...rest } = filters;
      const asked = { sort: sortBy, ...rest };
      if (limit === null) return (await reads.library.page({ ...asked, pageSize: 'all' })).rows.map(rowOf);
      if (offset % limit !== 0) {
        return (await reads.library.page({ ...asked, pageSize: 'all' })).rows.slice(offset, offset + limit).map(rowOf);
      }
      const page = offset / limit + 1;
      const answered = await reads.library.page({ ...asked, page, pageSize: limit });
      return answered.page === page ? answered.rows.map(rowOf) : [];
    },
    async countAllAssets(filters = {}) {
      return (await reads.library.page({ ...filters, page: 1, pageSize: 1 })).total;
    },
    async findAllAssetsSlideshowSequence({ sortBy, ...filters } = {}) {
      return slides((await reads.library.page({ sort: sortBy, ...filters, page: 1, pageSize: 1 })).slideshow);
    },
    searchAssetsForPicker: (options) => reads.picker.assets(options),
    searchAssetPickerProjects: (options) => reads.picker.projects(options),
    async countByProjectId(projectId) {
      return (await reads.projects.workspace(projectId)).summary.assetCount;
    },
    async getTotalMissingCount() {
      const { summaries } = await reads.projects.list({ includeArchived: true, limit: 1000, summaries: true });
      return [...summaries.values()].reduce((total, { missingAssetCount }) => total + missingAssetCount, 0);
    },
    async countByProjectIds(ids) {
      const { summaries } = await reads.projects.list({ projectIds: ids, includeArchived: true, limit: ids.length, summaries: true });
      return uniqueSorted([...summaries.keys()]).map((id) => ({
        project_id: id, asset_count: summaries.get(id).assetCount, missing_asset_count: summaries.get(id).missingAssetCount,
      }));
    },
    async countMissingInActiveProjects() {
      return (await reads.projects.dashboard({ limit: 1 })).missingAssetCount;
    },
    listCalendarFilterOptions: () => reads.projects.calendarOptions(),
    async list(options) {
      const { rows, total } = await reads.projects.list(options);
      return { rows, total };
    },
    async countByStatus() {
      return (await reads.projects.dashboard({ limit: 1 })).statusCounts;
    },
    async getManageAssetsPage(options = {}) {
      const taken = await managed(options);
      const saved = new Set(taken?.members.map((member) => member.asset_id));
      return {
        rows: (taken?.rows ?? []).map((row) => ({ ...row, is_saved_member: saved.has(row.id) ? 1 : 0 })),
        total: taken?.total ?? 0,
        candidateTotal: taken?.candidateTotal ?? 0,
        page: taken?.page ?? 1,
        pageCount: taken?.pageCount ?? 1,
        ...(({ pageSize, selection }) => ({ pageSize, selection }))(normalized(options)),
      };
    },
    async getManageAssetsAggregates(options = {}) {
      return (await managed(options))?.aggregates ?? {
        categoryNavigation: { totalCount: 0, uncategorizedCount: 0, byCategoryId: {} }, eligibleAssetCount: 0, eligibleCandidateCount: 0,
      };
    },
    async listReleaseAssetMembership(releaseId) {
      return ((await managed({ releaseId }))?.members ?? []).map((member) => ({
        asset_id: member.asset_id, role: member.role, sort_order: member.sort_order, is_present: member.is_present,
      }));
    },
    async findReleaseUsageForAssetIds(projectId, ids) {
      const { rows } = await paged(projectId, { pageSize: 'all' });
      const wanted = new Set(ids);
      return rows.filter((row) => wanted.has(row.id)).sort((left, right) => left.id - right.id).flatMap((row) => row.release_usage);
    },
    async findReleaseTitlesForAssetIds(ids) {
      const { rows } = await reads.library.page({ pageSize: 'all' });
      const wanted = new Set(ids);
      return rows.filter((row) => wanted.has(row.id)).sort((left, right) => left.id - right.id)
        .flatMap((row) => row.releases.map(({ release_id, title }) => ({ asset_id: row.id, release_id, title })));
    },
  };
}
