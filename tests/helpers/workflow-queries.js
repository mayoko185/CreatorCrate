/**
 * The production query service for tests that build it without a web request:
 * the application gives it the image settings it read for the request at hand,
 * these those stored in the test's database.
 */
import { createWorkflowQueryService as createProductionService } from '../../src/services/workflow-query-service.js';
import { createProjectImageSettingsService } from '../../src/services/project-image-settings-service.js';
import { createAppMetaRepository } from '../../src/data/app-meta-repository.js';

export function createWorkflowQueryService({ db, ...options }) {
  return createProductionService({
    projectImageSettingsService: createProjectImageSettingsService({ settings: createAppMetaRepository(db) }), ...options,
  });
}
