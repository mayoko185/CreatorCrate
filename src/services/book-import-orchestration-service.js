import { createBookImportDatabaseService } from './book-import-database-service.js';
import { validateManagedImageBuffer } from './managed-image-service.js';

// Why the archive's own copy stands for an asset it links, by Core's code. What
// only a Krita document's file could tell is not asked: the copy is used.
const UNRESOLVED = Object.freeze({
  ASSET_NOT_FOUND: 'asset_not_found',
  ASSET_MISSING: 'asset_missing',
  ASSET_UNSUPPORTED: 'asset_unsupported',
  ASSET_NEEDS_PROBE: 'asset_unsupported',
});

const copyOf = ({ project, relativePath, filename, extension, mimeType }) => ({
  project: { ...project }, relativePath, filename, extension, mimeType,
});

function publicAssociationReport(report) {
  return {
    resolvedProjectAssociationCount: report.resolvedProjectAssociationCount,
    resolvedAssetAssociationCount: report.resolvedAssetAssociationCount,
    unresolvedProjectLocators: report.unresolvedProjectLocators,
    unresolvedAssetLocators: report.unresolvedAssetLocators,
    historicalUnresolvedProjectCount: report.historicalUnresolvedProjectCount,
    historicalUnresolvedAssetCount: report.historicalUnresolvedAssetCount,
  };
}

/**
 * The import of a validated archive, all of its Books or none, and one
 * best-effort activity after it. CreatorCrate Core writes them
 * (book-import-database-service.js) in one transaction, with the covers the
 * archive brings, which are decoded here and staged with Core one by one before
 * it (managed-cover-client.js).
 *
 * @param {object} deps
 * @param {object} deps.reads - Core's Book reads (catalogue-client.js)
 * @param {object} deps.changes - Core's catalogue changes (catalogue-changes.js)
 * @param {object} deps.managedCovers - Core's managed covers (managed-cover-client.js)
 * @param {object} deps.applicationLogger
 */
export function createBookImportOrchestrationService({ reads, changes, managedCovers, applicationLogger } = {}) {
  if (typeof reads?.coverLink !== 'function' || typeof managedCovers?.operate !== 'function') {
    throw new TypeError('createBookImportOrchestrationService requires the Core Book reads and managed covers.');
  }
  if (!applicationLogger || typeof applicationLogger.record !== 'function') {
    throw new TypeError('createBookImportOrchestrationService requires an application logger.');
  }

  const databaseImport = createBookImportDatabaseService({ changes });

  // The cover of a Book as it can be decided without its image: null for none,
  // `{ locator }` for an asset to link, which Core checks again as it links it,
  // or, with `brings`, that the archive's own is to be staged.
  async function decide({ cover }) {
    if (cover.kind === 'none') return null;
    if (cover.kind === 'managed') return { brings: true };
    if (cover.kind !== 'project_asset') throw new TypeError('The validated plan contains an unknown cover kind.');
    const locator = copyOf(cover.source);
    const link = await reads.coverLink(locator.project.slug, locator.relativePath);
    if (link && link.refusal === null) return { locator };
    return { brings: true, locator, unresolvedReason: link ? UNRESOLVED[link.refusal] ?? 'asset_unsupported' : 'project_not_found' };
  }

  async function importWithCovers(validatedPlan) {
    const decisions = [];
    // One after another, so that an import never takes the reads of others.
    // eslint-disable-next-line no-await-in-loop
    for (const book of validatedPlan.books) decisions.push(await decide(book));
    if (!decisions.some((decision) => decision?.brings)) return databaseImport.importPlan(validatedPlan, decisions);
    return managedCovers.operate(async (operation) => {
      const covers = [];
      // One after another, as a decoded image may take a lot of memory.
      for (const [index, decision] of decisions.entries()) {
        if (!decision?.brings) {
          covers.push(decision);
          continue;
        }
        const { brings, ...told } = decision;
        const { bytes } = validatedPlan.books[index].cover.media;
        // eslint-disable-next-line no-await-in-loop
        covers.push({ ...told, staged: await operation.stage(bytes, await validateManagedImageBuffer(bytes)) });
      }
      return databaseImport.importPlan(validatedPlan, covers, operation);
    });
  }

  async function importValidatedPlan(validatedPlan) {
    const persisted = await importWithCovers(validatedPlan);

    const associations = publicAssociationReport(persisted.associationOutcome);
    const books = persisted.books.map((book) => ({
      sourceBookKey: book.sourceBookKey,
      sourceTitle: book.sourceTitle,
      destinationBookId: book.destinationBookId,
      destinationTitle: book.destinationTitle,
      renamed: book.renamed,
      coverOutcome: book.coverOutcome,
      associations: publicAssociationReport(book.associationOutcome),
    }));
    const unresolvedAssociationCount = associations.unresolvedProjectLocators.length
      + associations.unresolvedAssetLocators.length
      + associations.historicalUnresolvedProjectCount
      + associations.historicalUnresolvedAssetCount;
    const context = {
      importedBookCount: books.length,
      renamedBookCount: books.filter((book) => book.renamed).length,
      unresolvedAssociationCount,
      destinationBookIds: books.map((book) => book.destinationBookId),
    };

    let activityRecorded = false;
    try {
      // Awaited, since the answer tells whether it was recorded.
      activityRecorded = await applicationLogger.record({
        level: 'info',
        event: 'book.imported',
        kind: 'activity',
        subsystem: 'notes',
        message: 'Book import completed.',
        context,
      }) === true;
    } catch {
      // Post-commit activity is deliberately non-fatal.
    }

    return {
      success: true,
      importedBookCount: books.length,
      destinationBookIds: context.destinationBookIds,
      books,
      associations,
      activity: activityRecorded
        ? { recorded: true }
        : { recorded: false, warning: 'activity_not_recorded' },
    };
  }

  return Object.freeze({ importValidatedPlan });
}
