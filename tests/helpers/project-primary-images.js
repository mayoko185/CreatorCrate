/**
 * The primary images of a test's projects, for a test that looks at one or
 * chooses one without a request: the application's own service asks Core only
 * under a request's authority.
 */
import { createProjectPrimaryImageService } from '../../src/services/project-primary-image-service.js';
import { catalogueChangesOf } from './catalogue-changes-core.js';
import { catalogueReadsOf } from './catalogue-core.js';

export const primaryImagesOf = (db, options = {}) => createProjectPrimaryImageService({
  reads: catalogueReadsOf(db).projects, changes: catalogueChangesOf(db), db, ...options,
});
