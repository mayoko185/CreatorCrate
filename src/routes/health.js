import express from 'express';
import { asyncRoute } from './async-route.js';

/**
 * `probe()` resolves with whether CreatorCrate Core read the application
 * database just now; it never rejects.
 *
 * `unavailable()` reports the application context's own standing: why it
 * refuses ordinary requests (an authentication change it could not adopt),
 * or null. A responsive database alone never makes a refusing application
 * ready. `superseded()` tells whether another graph has taken this one's
 * place.
 */
export function createHealthRouter({ probe, maintenanceState, unavailable = () => null, superseded = () => false }) {
  const router = express.Router();
  const maintained = () => Boolean(maintenanceState?.active);
  const reportMaintenance = (res) => res.status(503).json({ status: 'maintenance', database: 'unavailable' });

  router.get('/', asyncRoute(async (_req, res) => {
    // A database being replaced is not asked for.
    if (maintained()) return reportMaintenance(res);
    const database = await probe() ? 'ok' : 'error';
    // What was read says nothing of a database whose replacement began, or
    // even ended, meanwhile.
    if (maintained() || superseded()) return reportMaintenance(res);
    if (unavailable() !== null) return res.status(503).json({ status: 'unavailable', database });
    return res.status(database === 'ok' ? 200 : 503).json({ status: database === 'ok' ? 'ok' : 'error', database });
  }));

  return router;
}
