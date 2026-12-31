// The application's own cycle of project scans over a real CreatorCrate Core:
// which projects it scans and in which order, what the catalogue, the log and
// the Settings page have of it, and that nobody else can cause it.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import request from 'supertest';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { closeDatabase, databaseGeneration } from '../src/db.js';
import { createScheduledScanClient } from '../src/native/scan-client.js';
import { createAutomaticProjectScanScheduler } from '../src/services/automatic-project-scan-scheduler.js';
import { createApp, logsOf } from './helpers/app.js';
import { installationAuthentication } from './helpers/native-authentication-double.js';
import { archiveProjectRecord } from './helpers/catalogue-records.js';
import { openTestDatabase } from './helpers/database.js';
import { adoptionRecords } from './helpers/project-ownership.js';

const AT = new Date(2026, 0, 2, 13, 5, 0);

describe('the application\'s own project scans', () => {
  let tmpDir;
  let projectsRoot;
  let db;
  let app;
  let scheduler;
  let applicationLogger;

  beforeEach(() => {
    tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-own-scans-'));
    projectsRoot = path.join(tmpDir, 'projects');
    fs.mkdirSync(projectsRoot);
    db = openTestDatabase(path.join(tmpDir, 'test.db'));
    adoptionRecords(db).complete();
    app = createApp({ appName: 'CreatorCrate', db, projectsRoot }, {
      appDataRoot: tmpDir, startGeneratedImageRebuild: false, autoScanIntervalMinutes: 15,
    });
    applicationLogger = { warn: vi.fn() };
    scheduler = createAutomaticProjectScanScheduler({
      intervalMinutes: 15, getScanDependencies: () => ({ scheduledScans: app.locals.scheduledScans }),
      logger: { log: vi.fn(), error: vi.fn() }, applicationLogger, now: () => AT,
    });
  });

  afterEach(async () => {
    scheduler.stop();
    await scheduler.waitForIdle();
    closeDatabase(db);
    fs.rmSync(tmpDir, { recursive: true, force: true });
  });

  it('scans nothing before Core looked at every older project of the database, and says why', async () => {
    db.prepare("DELETE FROM app_meta WHERE key = 'project_ownership.adoption.v1'").run();
    const project = create('Waiting');
    fs.writeFileSync(path.join(project.dir, 'a.png'), 'a');
    await expect(scheduler.runCycle()).resolves.toMatchObject({ scanned: 0, skipped: true, reason: 'ownership-adoption-pending' });
    expect(paths(project)).toEqual([]);
    expect(stored('auto_scan.last_completed_at')).toBeUndefined();
    adoptionRecords(db).complete();
    await expect(scheduler.runCycle()).resolves.toMatchObject({ scanned: 1 });
    expect(paths(project)).toEqual([['a.png', 1]]);
  });

  const create = (title) => {
    const project = app.locals.projectService.create({ title, status: 'tbd', projectType: 'images' });
    return { ...project, dir: path.join(projectsRoot, project.project_dir) };
  };
  const paths = (project) => db.prepare('SELECT relative_path, is_present FROM assets WHERE project_id = ? ORDER BY relative_path').raw().all(project.id);
  const stored = (key) => db.prepare('SELECT value FROM app_meta WHERE key = ?').pluck().get(key);

  it('scans the active projects in their order, fails each alone, and shows when in Settings', async () => {
    const [last, broken, first, archived] = ['zeta', 'Middle', 'alpha', 'Beta'].map(create);
    for (const { dir } of [last, broken, first, archived]) fs.writeFileSync(path.join(dir, 'a.txt'), 'a');
    fs.rmSync(broken.dir, { recursive: true });
    archiveProjectRecord(db, archived.id);
    await expect(app.locals.scheduledScans.listEligibleProjects()).resolves.toEqual([first.id, broken.id, last.id]);
    logsOf(app).clear();

    await expect(scheduler.runCycle()).resolves.toEqual({ scanned: 2, failed: 1, coalesced: 0 });
    expect(paths(first)).toEqual([['a.txt', 1]]);
    expect(paths(last)).toEqual([['a.txt', 1]]);
    expect(paths(archived)).toEqual([]);
    expect(applicationLogger.warn.mock.calls.map(([{ event, projectId }]) => [event, projectId])).toEqual([['project.scan.partial', broken.id]]);
    const logged = logsOf(app).findPage({}).filter(({ event }) => event === 'project.scan.completed');
    expect(logged.map(({ kind, project_id: id }) => [kind, id])).toEqual([['diagnostic', last.id], ['diagnostic', first.id]]);
    expect(stored('auto_scan.last_completed_at')).toBe(AT.toISOString());

    const page = await request(app).get('/settings').expect(200);
    expect(page.text).toContain('2026-01-02 13:05');
    expect(page.text).toContain('2026-01-02 13:20');

    fs.rmSync(path.join(first.dir, 'a.txt'));
    fs.writeFileSync(path.join(first.dir, 'b.txt'), 'b');
    await scheduler.runCycle();
    expect(paths(first)).toEqual([['a.txt', 0], ['b.txt', 1]]);
  }, 60_000);

  it('does nothing for a graph of another database', async () => {
    const project = create('Alone');
    fs.writeFileSync(path.join(project.dir, 'a.txt'), 'a');
    const { nativeConnection } = installationAuthentication('another').composition({ database: () => db, projectsRoot });
    const other = createScheduledScanClient({ connection: nativeConnection, generation: '0'.repeat(32) });
    expect(databaseGeneration(db)).not.toBe(other.generation);
    for (const ask of [
      () => other.listEligibleProjects(), () => other.scanScheduledProject(project.id),
      () => other.recordScheduleTiming({ lastCompletedAt: AT.toISOString() }),
    ]) await expect(ask()).rejects.toMatchObject({ code: 'SCAN_INTERRUPTED' });
    expect(paths(project)).toEqual([]);
    expect(stored('auto_scan.last_completed_at')).toBeUndefined();
  }, 60_000);
});
