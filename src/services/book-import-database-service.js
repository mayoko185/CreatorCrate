/**
 * The import of a validated archive, whose covers were decided before: each Book
 * has none, one that links an asset the database alone tells to be an image, or
 * one the archive brings, staged with CreatorCrate Core
 * (managed-cover-client.js). Core writes all of its Books in one transaction or
 * none (native/creatorcrate-native/src/persistence/transfer.rs).
 *
 * The plan is sent once and names what is in it by position, and an
 * association only by what finds it. Core answers with the ids it made and
 * one bit for each association, so what is reported of them is made here from
 * the plan itself.
 */
import { CatalogueChangeRefusal, wellFormed } from '../native/catalogue-changes.js';
import { importedBookTitle } from './book-import-service.js';

// Each locator once, as only its first can add a connection.
function distinct(locators, keyOf) {
  const seen = new Set();
  return locators.filter((locator) => {
    const key = keyOf(locator);
    return !seen.has(key) && seen.add(key);
  });
}

const distinctProjects = ({ projects }) => distinct(projects, ({ slug }) => slug);
const assetKey = ({ project, relativePath }) => `${project.slug}\u0000${relativePath}`;
const distinctAssets = ({ assets }) => distinct(assets, assetKey);
const located = ({ project, relativePath }) => [wellFormed(project.slug), wellFormed(relativePath)];

const connections = (associations) => ({
  projects: distinctProjects(associations).map(({ slug }) => wellFormed(slug)),
  assets: distinctAssets(associations).map(located),
});

function planned(book, cover) {
  const chapterAt = new Map(book.chapters.map(({ key }, index) => [key, index]));
  const pageAt = new Map(book.pages.map(({ key }, index) => [key, index]));
  const times = ({ createdAt, updatedAt }) => ({ created_at: createdAt, updated_at: updatedAt });
  return {
    title: wellFormed(book.title),
    ...times(book),
    chapters: book.chapters.map((chapter) => ({
      title: wellFormed(chapter.title), ...times(chapter), pages: chapter.pageKeys.map((key) => pageAt.get(key)),
    })),
    pages: book.pages.map((page) => ({
      title: wellFormed(page.title),
      content: wellFormed(page.rawMarkdown),
      ...times(page),
      ...connections(page.associations),
      revisions: page.revisions.map((revision) => ({
        title: wellFormed(revision.title),
        content: wellFormed(revision.rawMarkdown),
        source_updated_at: revision.sourceUpdatedAt,
        created_at: revision.createdAt,
        ...connections(revision.associations),
      })),
    })),
    contents: book.rootContents.map(({ type, key }) => (
      type === 'chapter' ? { chapter: chapterAt.get(key) } : { page: pageAt.get(key) }
    )),
    preview: {
      mode: book.previewSettings.mode,
      random_count: book.previewSettings.randomCount,
      pages: book.previewSettings.selectedPageKeys.map((key) => pageAt.get(key)),
    },
    ...(cover ? { cover: cover.staged ? { staged: cover.staged } : located(cover.locator) } : {}),
  };
}

const emptyReport = () => ({
  resolvedProjectAssociationCount: 0,
  resolvedAssetAssociationCount: 0,
  unresolvedProjectLocators: [],
  unresolvedAssetLocators: [],
  historicalUnresolvedProjectCount: 0,
  historicalUnresolvedAssetCount: 0,
});

// The report of one Book, its associations taken in the order they were sent.
function reported(book, unresolved) {
  const report = emptyReport();
  const add = (pageKey, revisionKey, associations) => {
    report.historicalUnresolvedProjectCount += associations.unresolvedProjectCount;
    report.historicalUnresolvedAssetCount += associations.unresolvedAssetCount;
    const told = (locator) => ({ sourceBookKey: book.key, pageKey, revisionKey, locator });
    for (const { title, slug, projectType } of distinctProjects(associations)) {
      if (unresolved()) report.unresolvedProjectLocators.push(told({ slug, title, projectType }));
      else report.resolvedProjectAssociationCount += 1;
    }
    for (const locator of distinctAssets(associations)) {
      if (unresolved()) report.unresolvedAssetLocators.push(told({ ...locator, project: { ...locator.project } }));
      else report.resolvedAssetAssociationCount += 1;
    }
  };
  for (const page of book.pages) {
    add(page.key, null, page.associations);
    for (const revision of page.revisions) add(page.key, revision.key, revision.associations);
  }
  return report;
}

function total(reports) {
  const sum = emptyReport();
  for (const report of reports) {
    for (const [name, value] of Object.entries(report)) {
      if (Array.isArray(value)) for (const locator of value) sum[name].push(locator);
      else sum[name] += value;
    }
  }
  return sum;
}

/** An asset the archive links could not be linked any more; nothing was imported. */
export class BookImportCoverChangedError extends Error {
  constructor(cause) {
    super('A Project cover the archive links changed before its Books were imported.', { cause });
    this.name = 'BookImportCoverChangedError';
    this.code = 'PROJECT_COVER_CHANGED';
    this.status = 500;
  }
}

function coverOutcome(cover) {
  if (!cover) return { kind: 'none' };
  if (!cover.staged) return { kind: 'project_asset', relinked: true, locator: cover.locator };
  if (!cover.locator) return { kind: 'managed', sourceKind: 'managed' };
  return {
    kind: 'managed', sourceKind: 'project_asset', relinked: false, locator: cover.locator, unresolvedReason: cover.unresolvedReason,
  };
}

/**
 * @param {object} deps
 * @param {object} deps.changes - Core's catalogue changes (catalogue-changes.js)
 */
export function createBookImportDatabaseService({ changes } = {}) {
  if (typeof changes?.importBooks !== 'function') {
    throw new TypeError('createBookImportDatabaseService requires the Core catalogue changes.');
  }

  return Object.freeze({
    /**
     * Imports every Book of the plan. `covers` has null for each without one,
     * `{ locator }` for an asset to link, or `{ staged }` for one that `operation`
     * staged, with the `locator` it replaces and the `unresolvedReason` where it
     * stands for an asset. Resolves with each imported Book, its cover and what
     * became of its associations, and those of all together.
     */
    async importPlan({ books }, covers, operation = null) {
      const plan = books.map((book, index) => planned(book, covers[index]));
      const staged = covers.filter((cover) => cover?.staged).map((cover) => cover.staged);
      let told;
      try {
        // Core has one operation for each: one that changes the database alone,
        // and one that brings images.
        told = staged.length > 0 ? await operation.importBooks(plan, staged) : await changes.importBooks(plan);
      } catch (cause) {
        if (cause instanceof CatalogueChangeRefusal && cause.code === 'PROJECT_COVER_CHANGED') throw new BookImportCoverChangedError(cause);
        throw cause;
      }
      const bits = Buffer.from(told.unresolved, 'base64');
      let at = 0;
      const unresolved = () => {
        const bit = (bits[at >> 3] >> (at & 7)) & 1;
        at += 1;
        return bit === 1;
      };
      const imported = books.map((book, index) => {
        const [destinationBookId, suffix] = told.books[index];
        const destinationTitle = importedBookTitle(book.title, suffix);
        return {
          sourceBookKey: book.key,
          sourceTitle: book.title,
          destinationBookId,
          destinationTitle,
          renamed: book.title !== destinationTitle,
          coverOutcome: coverOutcome(covers[index]),
          associationOutcome: reported(book, unresolved),
        };
      });
      return { books: imported, associationOutcome: total(imported.map((book) => book.associationOutcome)) };
    },
  });
}
