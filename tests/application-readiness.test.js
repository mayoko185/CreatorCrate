import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import request from 'supertest';

// A13: readiness follows the application context's own standing. A committed
// native security transition the graph cannot adopt leaves the context
// refusing requests (`blocked`) until an explicit restart; /health must not
// report that application ready merely because SQLite still answers, neither
// during the transition's maintenance nor after its release.

const MIGRATIONS_DIR = fileURLToPath(new URL('../migrations', import.meta.url));
const deferred = () => {
  let resolve;
  const promise = new Promise((r) => { resolve = r; });
  return { promise, resolve };
};

let tmp;
let dbPath;
let modules;

beforeEach(async () => {
  // Maintenance admission is process-wide (managed-upload-tracker.js); a
  // fresh module graph gives each case its own.
  vi.resetModules();
  modules = {
    db: await import('../src/db.js'),
    app: await import('../src/app.js'),
    context: await import('../src/app-context.js'),
    authState: await import('../src/auth/auth-state.js'),
  };
  tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-readiness-'));
  dbPath = path.join(tmp, 'app.db');
  const db = modules.db.openDatabase(dbPath);
  modules.db.runMigrations(db, MIGRATIONS_DIR);
  modules.db.closeDatabase(db);
});

afterEach(() => {
  fs.rmSync(tmp, { recursive: true, force: true });
});

// The connected composition's context over a native authority whose enable
// decision the test holds. The graph itself is the ordinary disabled-mode
// application (the native authority's request handling is not under test);
// building the enabled graph fails when `adoptionFails` says so, which is the
// adoption failure the transitions must turn into the blocked standing.
function connectedContext({ authority, adoptionFails = () => false }) {
  const db = modules.db.openDatabase(dbPath, { existing: true });
  const { csrfPepper } = modules.authState.ensureAuthEnablement(tmp);
  const maintenanceState = { active: false };
  let transitions = null;
  const appFactory = (deps, opts) => {
    if (opts.nativeAuthEnabled === true && adoptionFails()) {
      throw new Error('the enabled graph could not be built');
    }
    const {
      nativeAuthority: _authority, nativeSecurityTransitions, nativeAuthEnabled: _mode, authConfig: _settings, ...ordinary
    } = opts;
    transitions = nativeSecurityTransitions;
    return modules.app.createApp(deps, ordinary);
  };
  const context = modules.context.createApplicationContext({
    appName: 'CreatorCrate',
    appOpts: {
      appDataRoot: tmp,
      authState: { csrfPepper },
      maintenanceState,
      nativeAuthority: authority,
      nativeAuthEnabled: false,
      authSettings: {},
    },
  }, db, appFactory);
  return { context, db, maintenanceState, transitions: () => transitions };
}

function heldAuthority() {
  const decision = deferred();
  return {
    decision,
    authority: {
      enable: () => decision.promise,
      sessionTransition: async () => ({ outcome: 'refused' }),
      standing: async () => ({ enabled: true }),
    },
  };
}

describe('application readiness', () => {
  it('reports a normally available application ready', async () => {
    const { authority } = heldAuthority();
    const { context, db } = connectedContext({ authority });
    try {
      expect(context.blocked).toBeNull();
      const health = await request(context.handleRequest).get('/health').expect(200);
      expect(health.body).toEqual({ status: 'ok', database: 'ok' });
    } finally {
      modules.db.closeDatabase(db);
    }
  });

  it('never reports ready after a committed transition the graph could not adopt, through and after maintenance', async () => {
    const { authority, decision } = heldAuthority();
    const { context, db, maintenanceState, transitions } = connectedContext({
      authority, adoptionFails: () => true,
    });
    try {
      await request(context.handleRequest).get('/health').expect(200);

      const outcome = transitions().enable({ username: 'operator', password: 'x', confirmation: 'x' });
      await vi.waitFor(() => expect(maintenanceState.active).toBe(true));
      const during = await request(context.handleRequest).get('/health').expect(503);
      expect(during.body).toEqual({ status: 'maintenance', database: 'unavailable' });

      decision.resolve({ outcome: 'committed' });
      expect(await outcome).toEqual({ outcome: 'adoption_failed' });

      // The maintenance is released, the database still answers, and the
      // application refuses ordinary requests: it is not ready.
      expect(maintenanceState.active).toBe(false);
      expect(context.blocked).toMatch(/could not adopt/);
      expect(db.prepare('SELECT 1').pluck().get()).toBe(1);
      const after = await request(context.handleRequest).get('/health').expect(503);
      expect(after.body).toEqual({ status: 'unavailable', database: 'ok' });
      await request(context.handleRequest).head('/health').expect(503);
      await request(context.handleRequest).get('/health/').expect(503);
      const ordinary = await request(context.handleRequest).get('/').expect(503);
      expect(ordinary.text).toMatch(/could not apply while running/);
    } finally {
      modules.db.closeDatabase(db);
    }
  });

  it('restores readiness through the approved recovery, an explicit restart over the same database', async () => {
    const failing = heldAuthority();
    const first = connectedContext({ authority: failing.authority, adoptionFails: () => true });
    const outcome = first.transitions().enable({ username: 'operator', password: 'x', confirmation: 'x' });
    failing.decision.resolve({ outcome: 'committed' });
    expect(await outcome).toEqual({ outcome: 'adoption_failed' });
    await request(first.context.handleRequest).get('/health').expect(503);
    modules.db.closeDatabase(first.db);

    // A restarted frontend builds its graph from the owner's committed
    // standing; nothing carries the blocked standing across.
    const restarted = connectedContext({ authority: heldAuthority().authority });
    try {
      expect(restarted.context.blocked).toBeNull();
      const health = await request(restarted.context.handleRequest).get('/health').expect(200);
      expect(health.body).toEqual({ status: 'ok', database: 'ok' });
    } finally {
      modules.db.closeDatabase(restarted.db);
    }
  });

  it('keeps an adopted transition ready', async () => {
    const { authority, decision } = heldAuthority();
    const { context, db, transitions } = connectedContext({ authority });
    try {
      const outcome = transitions().enable({ username: 'operator', password: 'x', confirmation: 'x' });
      decision.resolve({ outcome: 'committed' });
      expect(await outcome).toEqual({ outcome: 'committed' });
      expect(context.blocked).toBeNull();
      await request(context.handleRequest).get('/health').expect(200);
    } finally {
      modules.db.closeDatabase(db);
    }
  });
});
