/** What the cover service is composed of beside its own repositories: real Core workers of `db`, and its image policy. */
import { createProjectImageSettingsService } from '../../src/services/project-image-settings-service.js';
import { catalogueChangesOf } from './catalogue-changes-core.js';
import { catalogueReadsOf } from './catalogue-core.js';
import { storedSettings } from './saved-settings.js';

export function coverCoreOf(db) {
  return {
    reads: catalogueReadsOf(db).books,
    changes: catalogueChangesOf(db),
    projectImageSettingsService: createProjectImageSettingsService({ settings: storedSettings(db) }),
  };
}
