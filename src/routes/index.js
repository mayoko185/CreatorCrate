import express from 'express';
import { parseRetainedReleaseIds, renderDashboardPage } from './dashboard-render.js';
import { asyncRoute } from './async-route.js';

export function createIndexRouter({
  appName,
  workflowQueryService,
  projectService,
} = {}) {
  if (!projectService) {
    throw new Error('createIndexRouter requires a projectService dependency.');
  }

  const router = express.Router();

  router.get('/', asyncRoute(async (req, res, next) => {
    await renderDashboardPage(req, res, next, {
      appName,
      workflowQueryService,
      projectService,
      retainedReleaseIds: parseRetainedReleaseIds(req.query.retain),
    });
  }));

  return router;
}
