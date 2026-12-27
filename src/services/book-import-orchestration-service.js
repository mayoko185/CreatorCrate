import {
  createBookImportAssociationPersistenceService,
} from './book-import-association-persistence-service.js';
import {
  BookImportCoverPersistenceError,
  createBookImportCoverPersistenceService,
} from './book-import-cover-persistence-service.js';
import { createBookImportDatabaseService } from './book-import-database-service.js';
import { classifyBookPrimaryImageAssetEligibility } from './book-primary-image-service.js';
import { createAssetRepository } from '../data/asset-repository.js';
import { createProjectRepository } from '../data/project-repository.js';

function publicCoverOutcome(outcome) {
  if (outcome.kind === 'none') return { kind: 'none' };
  if (outcome.kind === 'project_asset') {
    return { kind: 'project_asset', relinked: true, locator: outcome.locator };
  }
  if (outcome.sourceKind === 'project_asset') {
    return {
      kind: 'managed',
      sourceKind: 'project_asset',
      relinked: false,
      locator: outcome.locator,
      unresolvedReason: outcome.unresolvedReason,
    };
  }
  return { kind: 'managed', sourceKind: 'managed' };
}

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
 * best-effort activity after it.
 *
 * Who writes them is decided for the archive as a whole. CreatorCrate Core
 * does when no Book needs a file: none has a cover, or each links an asset
 * that is recorded as an image. As soon as one needs a file prepared, probed
 * or replaced by the archive's own copy, all of them are written by this
 * process, in the one transaction that also attaches those files
 * (book-import-cover-persistence-service.js) and can take them back. An
 * archive is never divided between the two.
 */
export function createBookImportOrchestrationService({
  db,
  changes,
  projectRepository = db ? createProjectRepository(db) : undefined,
  assetRepository = db ? createAssetRepository(db) : undefined,
  managedImageService,
  applicationLogger,
  coverPersistenceService = db && managedImageService
    ? createBookImportCoverPersistenceService({ db, managedImageService })
    : undefined,
  associationPersistenceService = db
    ? createBookImportAssociationPersistenceService({ db })
    : undefined,
} = {}) {
  if (!coverPersistenceService || typeof coverPersistenceService.persistValidatedPlan !== 'function') {
    throw new TypeError('createBookImportOrchestrationService requires WP8B cover persistence.');
  }
  if (!associationPersistenceService
    || typeof associationPersistenceService.persistInTransaction !== 'function') {
    throw new TypeError('createBookImportOrchestrationService requires WP8C association persistence.');
  }
  if (!applicationLogger || typeof applicationLogger.record !== 'function') {
    throw new TypeError('createBookImportOrchestrationService requires an application logger.');
  }

  const databaseImport = createBookImportDatabaseService({
    changes,
    coverChanged: (cause) => new BookImportCoverPersistenceError(
      'A Project cover the archive links changed before its Books were imported.',
      { code: 'PROJECT_COVER_CHANGED', cause },
    ),
  });

  // The locator of the asset each Book links as its cover, or null for none;
  // or null altogether when any Book needs a file. Core checks what is linked
  // again when it writes it.
  function coversWithoutFiles({ books }) {
    const covers = [];
    for (const { cover } of books) {
      if (cover.kind === 'none') {
        covers.push(null);
        continue;
      }
      if (cover.kind !== 'project_asset') return null;
      const project = projectRepository.findBySlug(cover.source.project.slug);
      const asset = project && assetRepository.findByProjectIdAndPath(project.id, cover.source.relativePath);
      if (!asset || !classifyBookPrimaryImageAssetEligibility(asset).eligible) return null;
      covers.push({ ...cover.source, project: { ...cover.source.project } });
    }
    return covers;
  }

  async function importValidatedPlan(validatedPlan) {
    const covers = coversWithoutFiles(validatedPlan);
    const persisted = covers
      ? await databaseImport.importPlan(validatedPlan, covers)
      : await coverPersistenceService.persistValidatedPlan(validatedPlan, {
        persistAdditionalInTransaction(result) {
          associationPersistenceService.persistInTransaction(result);
        },
      });

    const associations = publicAssociationReport(persisted.associationOutcome);
    const books = persisted.books.map((book) => ({
      sourceBookKey: book.sourceBookKey,
      sourceTitle: book.sourceTitle,
      destinationBookId: book.destinationBookId,
      destinationTitle: book.destinationTitle,
      renamed: book.renamed,
      coverOutcome: publicCoverOutcome(book.coverOutcome),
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
