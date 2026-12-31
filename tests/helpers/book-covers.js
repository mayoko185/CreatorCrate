/** What the cover service is composed of: real Core workers of `db` and the projects in `projectsRoot`, and its image policy. */
import { createProjectImageSettingsService } from '../../src/services/project-image-settings-service.js';
import { catalogueChangesOf, kritaSelectionsOf } from './catalogue-changes-core.js';
import { catalogueReadsOf } from './catalogue-core.js';
import { storedSettings } from './saved-settings.js';

export function coverCoreOf(db, projectsRoot = null) {
  return {
    reads: catalogueReadsOf(db).books,
    changes: catalogueChangesOf(db),
    documents: kritaSelectionsOf(db, projectsRoot),
    projectImageSettingsService: createProjectImageSettingsService({ settings: storedSettings(db) }),
  };
}
