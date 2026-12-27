/**
 * The production release service of a test's database, its reads and changes
 * CreatorCrate Core's own (catalogue-core.js, catalogue-changes-core.js).
 */
import { createReleaseService } from '../../src/services/release-service.js';
import { createProjectImageSettingsService } from '../../src/services/project-image-settings-service.js';
import { catalogueChangesOf } from './catalogue-changes-core.js';
import { catalogueReadsOf } from './catalogue-core.js';
import { storedSettings } from './saved-settings.js';

export function releaseServiceOf(db, options = {}) {
  return createReleaseService({
    catalogueReads: catalogueReadsOf(db),
    changes: catalogueChangesOf(db),
    projectImageSettingsService: createProjectImageSettingsService({ settings: storedSettings(db) }),
    ...options,
  });
}
