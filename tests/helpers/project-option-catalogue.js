import { createAppMetaRepository } from '../../src/data/app-meta-repository.js';
import { createProjectOptionCatalogueReader } from '../../src/services/project-option-catalogue-reader.js';
import { createProjectOptionCatalogueService } from '../../src/services/project-option-catalogue-service.js';
import { catalogueReadsOf } from './catalogue-core.js';
import { catalogueChangesOf } from './catalogue-changes-core.js';

/** The catalogues as project writes check them. */
export function createTestProjectOptionCatalogueReader(db) {
  return createProjectOptionCatalogueReader({ appMetaRepository: createAppMetaRepository(db) });
}

/** The catalogues as pages read and change them, over real Core workers. */
export function createTestProjectOptionCatalogueService(db) {
  return createProjectOptionCatalogueService({ options: catalogueReadsOf(db).options, changes: catalogueChangesOf(db) });
}
