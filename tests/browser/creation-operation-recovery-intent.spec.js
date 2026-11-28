import { expect, test } from '@playwright/test';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { RECOVERY_LOCATION, serverBarrier, withCreationFixture } from '../helpers/creation-browser-fixture.js';
import { shelfScope, WIDGET_TYPE } from '../helpers/creation-fixture-domain.js';

// ID-F2 — F1 (recovery intent by payload availability) and F4 (bounded
// discovery traversal) in a real browser against the production bundle and
// CSP, real SQLite, and an original request genuinely held inside the server
// (a barrier in the domain route, before admission) across a reload.

test.beforeAll(() => {
  execFileSync(process.platform === 'win32' ? (process.env.ComSpec || 'cmd.exe') : 'pnpm',
    process.platform === 'win32' ? ['/d', '/s', '/c', 'pnpm build'] : ['build'],
    { cwd: fileURLToPath(new URL('../..', import.meta.url)), env: { ...process.env, NODE_ENV: 'production' }, stdio: 'ignore' });
});

const SHOTS = process.env.CREATION_IDF2_SHOTS
  ? path.resolve(process.env.CREATION_IDF2_SHOTS)
  : fileURLToPath(new URL('../../test-results/creation-id-f2/browser/screens/', import.meta.url));
const EVIDENCE = path.resolve(SHOTS, '..', 'sqlite');
const opts = (extra = {}) => ({ shots: SHOTS, evidence: EVIDENCE, ...extra });

const UNCONFIRMED = "We couldn't confirm whether your submission was completed. Your draft is still here.";
const MAY_STILL_COMPLETE = 'The original submission may still complete. Its submitted values are no longer available in this browser session.';
const UNBOUND = 'CreatorCrate has no record of its values yet, so re-entered values cannot be checked against it.';
const VERIFY = 'CreatorCrate recorded the values it received, so it can check values you re-enter.';
const MISMATCH = 'The values you re-entered do not match the original submission. Nothing was created or changed, and your draft is still here.';
const CLOSED = 'The original submission was cancelled and will not run. You can submit your current draft as a new creation.';
const CREATED_CHANGED = 'The original submission was created. Your newer changes are still here and have not been saved.';
const CHANGED = 'You have newer unsaved changes. The original submission needs to be resolved separately.';
const CANDIDATES_ONE = 'An earlier submission here was not confirmed. Review it to check its result or cancel it.';
const CANDIDATES_MANY = 'Earlier submissions here were not confirmed. Each one is resolved separately: choose one to review it.';
const A = { title: 'Original A', parts: ['part A', ''] };
const B = { title: 'Changed B', parts: ['part B', ''] };

// Start A, hold it in the server before admission, and "reload".
async function holdAndReload(t, barrier, { beforeReload = null } = {}) {
  await t.open();
  await t.fill(A.title, A.parts);
  await t.create.click();
  await barrier.arrived;
  const [issued] = t.operations();
  expect(issued).toMatchObject({ state: 'issued', payload_fingerprint: null });
  await beforeReload?.();
  await t.open();
  return issued;
}

test.describe('ID-F2 F1 — recovery after the original intent was lost', () => {
  test('B first, metadata present (A/C/D/K): the draft cannot claim the original; Close wins; the late original is fenced; B is created intentionally', async ({ page }) => {
    const barrier = serverBarrier(A.title);
    await withCreationFixture(page, async (t) => {
      const issued = await holdAndReload(t, barrier);
      await expect(t.hint).toContainText(UNCONFIRMED);
      await t.openDialog();
      await expect(t.panel).toContainText(MAY_STILL_COMPLETE);
      await expect(t.panel).toContainText(UNBOUND);
      await expect(t.action('Verify re-entered values')).toHaveCount(0);
      await expect(t.action('Retry original submission')).toHaveCount(0);
      await expect(t.panel.getByRole('button')).toHaveText(['Check result', 'Cancel original submission', 'Discard draft']);
      await t.fill(B.title, B.parts);
      // The formerly unsafe path: Create (and any re-entry) cannot send B under K.
      const domainBefore = t.domainPosts();
      await t.create.click();
      await expect(t.panel).toContainText(MAY_STILL_COMPLETE);
      expect(t.domainPosts()).toBe(domainBefore);
      const refused = await page.evaluate(async () => {
        const session = window.__creatorCrateCreationOperations.sessions.get('dialog:widget-create-dialog');
        return session.retryWithCurrentDraft();
      });
      expect(refused).toMatchObject({ kind: 'refused', reason: 'original-unbound' });
      expect(t.domainPosts()).toBe(domainBefore);
      expect(t.operation(issued.operation_id)).toMatchObject({ state: 'issued', payload_fingerprint: null });
      await t.shot('f1-unbound-original-recovered.png', t.dialog);
      // Check result: still not received; nothing changes.
      await t.action('Check result').click();
      await expect(t.panel).toContainText(UNBOUND);
      // K: Close wins before the held original is admitted.
      await t.action('Cancel original submission').click();
      await expect(t.panel.locator('[data-creation-recovery-message]')).toHaveText(CLOSED);
      await expect(t.title).toHaveValue(B.title);
      await t.shot('f1-close-won-draft-kept.png', t.dialog);
      barrier.release();
      expect(await barrier.finished).toBe(409);
      expect(t.widgetRows()).toEqual([]);
      // A fresh, intentional creation of B under a new key (no reload needed).
      await t.create.click();
      await expect(t.dialog).not.toHaveAttribute('open', '');
      await expect(t.feedback).toContainText('Widget created.');
      const ops = t.operations();
      const fresh = ops.find((op) => op.operation_id !== issued.operation_id);
      expect(t.operation(issued.operation_id)).toMatchObject({ state: 'closed', payload_fingerprint: null });
      expect(fresh).toMatchObject({ state: 'committed' });
      const widgets = t.widgetRows();
      expect(widgets).toEqual([{ id: widgets[0].id, shelf_id: 1, title: B.title, creation_key: fresh.operation_id }]);
      expect(t.partRows()).toEqual([{ widget_id: widgets[0].id, position: 0, label: 'part B' }, { widget_id: widgets[0].id, position: 1, label: '' }]);
      expect(JSON.parse(fresh.result_refs)).toEqual([{ kind: 'fixture_widget', id: widgets[0].id, key: fresh.operation_id }]);
      expect(t.issuePosts()).toBe(2);
      t.evidence('f1-b-first-close-wins', { original: t.operation(issued.operation_id), fresh, widgets, parts: t.partRows(), lateOriginalStatus: 409, issuePosts: t.issuePosts(), domainPosts: t.domainPosts() });
      await t.clean();
    }, opts({ hooks: barrier.hooks }));
  });

  test('A released first (B/L): the original commits under K; its result is recovered and the newer draft kept for an explicit separate creation', async ({ page }) => {
    const barrier = serverBarrier(A.title);
    await withCreationFixture(page, async (t) => {
      const issued = await holdAndReload(t, barrier);
      await t.openDialog();
      await t.fill(B.title, B.parts);
      barrier.release();
      expect(await barrier.finished).toBe(201);
      // L: Close after the original committed recovers the result instead.
      await t.action('Cancel original submission').click();
      await expect(t.panel.locator('[data-creation-recovery-message]')).toHaveText(CREATED_CHANGED);
      await expect(t.title).toHaveValue(B.title);
      await expect(t.panel.getByRole('link', { name: 'View result' })).toHaveAttribute('href', /\/fixture\/widgets\/\d+$/);
      await t.shot('f1-original-won-newer-draft-kept.png', t.dialog);
      expect(t.widgetRows().map((w) => [w.title, w.creation_key])).toEqual([[A.title, issued.operation_id]]);
      await t.action('Create another').click();
      await expect(t.dialog).not.toHaveAttribute('open', '');
      const widgets = t.widgetRows();
      expect(widgets.map((w) => w.title)).toEqual([A.title, B.title]);
      expect(widgets[1].creation_key).not.toBe(issued.operation_id);
      expect(t.partRows().filter((p) => p.widget_id === widgets[0].id).map((p) => p.label)).toEqual(['part A', '']);
      t.evidence('f1-a-first-original-recovered', { operations: t.operations(), widgets, parts: t.partRows() });
      await t.clean();
    }, opts({ hooks: barrier.hooks }));
  });

  test('metadata cleared (E): the server-only unused operation is offered, not attached; reviewing it gives Check and Cancel only', async ({ page }) => {
    const barrier = serverBarrier(A.title);
    await withCreationFixture(page, async (t) => {
      const issued = await holdAndReload(t, barrier, { beforeReload: () => page.evaluate(() => localStorage.clear()) });
      await expect(t.hint).toContainText(CANDIDATES_ONE);
      await t.openDialog();
      await expect(t.panel.locator('[data-creation-recovery-message]')).toHaveText(CANDIDATES_ONE);
      const candidate = t.panel.locator(`[data-creation-candidate="${issued.operation_id}"]`);
      await expect(candidate).toContainText('not received yet');
      await t.shot('f1-server-only-candidate.png', t.dialog);
      // Keyboard selection: focus the Review control and press Enter.
      await candidate.getByRole('button', { name: /^Review submission:/ }).focus();
      await page.keyboard.press('Enter');
      await expect(t.panel).toContainText(MAY_STILL_COMPLETE);
      await expect(t.panel.getByRole('button')).toHaveText(['Check result', 'Cancel original submission', 'Discard draft']);
      await t.fill(B.title, B.parts);
      await t.create.click();
      expect(t.domainPosts()).toBe(1);
      barrier.release();
      expect(await barrier.finished).toBe(201);
      await t.action('Check result').click();
      await expect(t.panel.locator('[data-creation-recovery-message]')).toHaveText(CREATED_CHANGED);
      expect(t.widgetRows().map((w) => [w.title, w.creation_key])).toEqual([[A.title, issued.operation_id]]);
      await t.clean();
    }, opts({ hooks: barrier.hooks }));
  });

  test('storage unavailable (F) and a lost Close answer (M): the original stays unresolved until confirmed', async ({ page }) => {
    const barrier = serverBarrier(A.title);
    await withCreationFixture(page, async (t) => {
      const issued = await holdAndReload(t, barrier, {
        beforeReload: () => page.addInitScript(() => {
          Object.defineProperty(window, 'localStorage', { get() { throw new DOMException('denied', 'SecurityError'); } });
        }),
      });
      await t.openDialog();
      await t.panel.getByRole('button', { name: /^Review submission:/ }).click();
      await expect(t.panel).toContainText(UNBOUND);
      // M: the Close commits on the server but its answer is lost.
      await page.route('**/creation-operations/close', async (route) => { await route.fetch(); await route.abort('connectionreset'); });
      await t.action('Cancel original submission').click();
      await expect(t.panel).toContainText('The latest request could not reach CreatorCrate.');
      await expect(t.panel.locator('[data-creation-recovery-message]')).toHaveText(UNCONFIRMED);
      expect(t.operation(issued.operation_id).state).toBe('closed');
      await page.unroute('**/creation-operations/close');
      await t.action('Check result').click();
      await expect(t.panel.locator('[data-creation-recovery-message]')).toHaveText(CLOSED);
      barrier.release();
      expect(await barrier.finished).toBe(409);
      expect(t.widgetRows()).toEqual([]);
      await t.clean();
    }, opts({ hooks: barrier.hooks }));
  });

  test('JavaScript-disabled native recovery (G): an unbound original cannot be resumed; it is cancelled natively and the late original is fenced', async ({ page, browser }) => {
    const barrier = serverBarrier(A.title);
    await withCreationFixture(page, async (t) => {
      const issued = await holdAndReload(t, barrier, { beforeReload: () => page.evaluate(() => localStorage.clear()) });
      const { context, native } = await t.nativeContext(browser);
      const nativePosts = [];
      native.on('request', (request) => { if (request.method() === 'POST') nativePosts.push(new URL(request.url()).pathname); });
      try {
        await native.goto(`${t.origin}${RECOVERY_LOCATION}`);
        const row = native.locator(`[data-creation-recovery-operation="${issued.operation_id}"]`);
        await expect(row).toHaveAttribute('data-creation-recovery-category', 'unused');
        await expect(row).toContainText('The original may still complete');
        await expect(row.getByRole('link', { name: /verify|resume/i })).toHaveCount(0);
        expect(await native.content()).not.toMatch(/cc[or]1\./);
        await t.shot('f1-native-unbound-row.png', native);
        // A crafted resume link is refused without a claimable form.
        const crafted = await native.goto(`${t.origin}/fixture/shelves/1/widgets/new?resumeOperation=${issued.operation_id}`);
        expect(crafted.status()).toBe(409);
        await expect(native.locator('[data-native-unverifiable="true"]')).toContainText('may still complete');
        await expect(native.locator('input[name="_creationOperation"]')).toHaveCount(0);
        await native.goto(`${t.origin}${RECOVERY_LOCATION}`);
        await row.getByRole('button', { name: 'Cancel this submission' }).click();
        await expect(native.locator('.notice')).toContainText('The submission was cancelled.');
        expect(nativePosts).toEqual(['/creation-operations/recovery/close']);
      } finally {
        await context.close();
      }
      barrier.release();
      expect(await barrier.finished).toBe(409);
      expect(t.operation(issued.operation_id)).toMatchObject({ state: 'closed', payload_fingerprint: null });
      expect(t.widgetRows()).toEqual([]);
      await t.clean();
    }, opts({ hooks: barrier.hooks }));
  });

  test('original durably admitted (H/I/J), enhanced and native: different values are refused, identical values complete it once', async ({ page, browser }) => {
    const failures = { remaining: 1 };
    await withCreationFixture(page, async (t) => {
      await t.open();
      await t.fill(A.title, A.parts);
      await t.create.click();
      await expect(t.panel.locator('[data-creation-recovery-message]')).toHaveText(UNCONFIRMED);
      const [accepted] = t.operations();
      expect(accepted).toMatchObject({ state: 'accepted', payload_fingerprint: expect.stringMatching(/^[0-9a-f]{64}$/) });
      await t.open();
      await t.openDialog();
      await expect(t.panel).toContainText(MAY_STILL_COMPLETE);
      await expect(t.panel).toContainText(VERIFY);
      await t.fill(B.title, B.parts);
      await t.action('Verify re-entered values').click();
      await expect(t.panel.locator('[data-creation-recovery-message]')).toHaveText(MISMATCH);
      await expect(t.title).toHaveValue(B.title);
      expect(t.operations()).toEqual([accepted]);
      expect(t.widgetRows()).toEqual([]);
      await t.shot('f1-verification-mismatch.png', t.dialog);
      // Native verification with JavaScript disabled, different values first.
      const { context, native } = await t.nativeContext(browser);
      try {
        await native.goto(`${t.origin}${RECOVERY_LOCATION}`);
        await native.locator(`[data-creation-recovery-operation="${accepted.operation_id}"]`).getByRole('link', { name: 'Re-enter and verify' }).click();
        await expect(native.locator('[data-native-resumed="true"]')).toContainText('will check the values');
        await native.fill('#n-title', 'Native B');
        await native.fill('#n-part', 'q');
        const wrong = native.waitForResponse((r) => r.request().method() === 'POST');
        await native.getByRole('button', { name: 'Verify and create' }).click();
        expect((await wrong).status()).toBe(409);
        expect(t.operations()).toEqual([accepted]);
      } finally {
        await context.close();
      }
      // I: identical values through the dialog complete the original.
      await t.fill(A.title, A.parts);
      await t.action('Verify re-entered values').click();
      await expect(t.dialog).not.toHaveAttribute('open', '');
      await expect(t.feedback).toContainText('Widget created.');
      const widgets = t.widgetRows();
      expect(widgets.map((w) => [w.title, w.creation_key])).toEqual([[A.title, accepted.operation_id]]);
      expect(t.operations()).toEqual([expect.objectContaining({ operation_id: accepted.operation_id, state: 'committed', payload_fingerprint: accepted.payload_fingerprint })]);
      expect(t.issuePosts()).toBe(1);
      t.evidence('f1-admitted-verification', { operations: t.operations(), widgets, parts: t.partRows() });
      await t.clean();
    }, opts({ failures }));
  });

  test('original intent held in memory (N/O): Retry sends exactly A while unbound; the changed draft stays separate', async ({ page }) => {
    await withCreationFixture(page, async (t) => {
      await t.open();
      t.network.mode = 'drop-before';
      await t.fill(A.title, A.parts);
      await t.create.click();
      await expect(t.panel.locator('[data-creation-recovery-message]')).toHaveText(UNCONFIRMED);
      expect(t.operations()[0]).toMatchObject({ state: 'issued', payload_fingerprint: null });
      t.network.mode = 'pass';
      await t.title.fill(B.title);
      await expect(t.panel).toContainText(CHANGED);
      await t.action('Retry original submission').click();
      await expect(t.panel.locator('[data-creation-recovery-message]')).toHaveText(CREATED_CHANGED);
      await expect(t.title).toHaveValue(B.title);
      expect(t.widgetRows().map((w) => w.title)).toEqual([A.title]);
      expect(t.partRows().map((p) => p.label)).toEqual(['part A', '']);
      await t.clean();
    }, opts());
  });
});

test.describe('ID-F2 F4 — every unresolved operation is discoverable', () => {
  test('101 admitted operations: JavaScript-disabled native pages reach all; an omitted older one is closed natively', async ({ page, browser }) => {
    await withCreationFixture(page, async (t) => {
      await t.open();
      const csrf = await t.dialog.locator('[name="_csrf"]').inputValue();
      const issued = (await (await page.request.post(`${t.origin}/creation-operations`, {
        headers: { Accept: 'application/json', 'X-CSRF-Token': csrf }, data: { operationType: WIDGET_TYPE, scope: shelfScope(1) },
      })).json()).creation;
      const ownerKey = t.db.prepare('SELECT owner_key FROM creation_operations WHERE operation_id = ?').pluck().get(issued.operationId);
      const orchestrator = t.app.locals.creationOperationOrchestrator;
      const admit = (ticket) => orchestrator.admit({ operationType: WIDGET_TYPE, scope: shelfScope(1), ownerKey, ticket, input: { title: 'Unresolved', parts: [] } });
      const ids = [issued.operationId];
      expect(admit(issued.ticket).disposition).toBe('admitted');
      for (let n = 0; n < 100; n += 1) {
        const row = orchestrator.issue({ operationType: WIDGET_TYPE, scope: shelfScope(1), ownerKey });
        expect(admit(row.ticket).disposition).toBe('admitted');
        ids.push(row.operationId);
      }
      // A few receipts and unused tickets interleaved.
      for (let n = 0; n < 3; n += 1) {
        const done = orchestrator.issue({ operationType: WIDGET_TYPE, scope: shelfScope(1), ownerKey });
        orchestrator.deliver({ operationType: WIDGET_TYPE, scope: shelfScope(1), ownerKey, ticket: done.ticket, input: { title: `Done ${n}`, parts: [] } });
        orchestrator.issue({ operationType: WIDGET_TYPE, scope: shelfScope(1), ownerKey });
      }
      const { context, native } = await t.nativeContext(browser);
      const nativePosts = [];
      let omitted = null;
      native.on('request', (request) => { if (request.method() === 'POST') nativePosts.push(new URL(request.url()).pathname); });
      try {
        await native.goto(`${t.origin}${RECOVERY_LOCATION}`);
        await expect(native.locator('[data-creation-recovery-counts]')).toContainText('104 submissions need attention.');
        await t.shot('f4-native-page-1.png', native);
        const seen = [];
        let pages = 0;
        for (;;) {
          pages += 1;
          const rows = await native.locator('[data-creation-recovery-operation]').evaluateAll((nodes) => nodes.map((n) => [n.dataset.creationRecoveryOperation, n.dataset.creationRecoveryCategory]));
          expect(rows.length).toBeLessThanOrEqual(20);
          seen.push(...rows);
          const next = native.locator('[data-creation-recovery-next]');
          if (await next.count() === 0) break;
          // Keyboard navigation: focus Next page and activate it.
          await next.focus();
          await Promise.all([native.waitForURL(/cursor=/), native.keyboard.press('Enter')]);
          await expect(native.locator('[data-creation-recovery-first]')).toBeVisible();
          if (pages === 3) await t.shot('f4-native-page-3.png', native);
        }
        const accepted = seen.filter(([, category]) => category === 'submitted-unresolved').map(([id]) => id);
        expect(accepted).toHaveLength(101);
        expect(new Set(accepted).size).toBe(101);
        expect([...accepted].sort()).toEqual([...ids].sort());
        expect(seen.filter(([, category]) => category === 'unused')).toHaveLength(3);
        expect(seen.filter(([, category]) => category === 'committed')).toHaveLength(3);
        // Priority: every admitted row precedes every unused and settled row.
        const firstOther = seen.findIndex(([, category]) => category !== 'submitted-unresolved');
        expect(firstOther).toBe(101);
        expect(pages).toBe(6);
        // The last admitted row (omitted from page 1) is closed from its own page.
        omitted = accepted.at(-1);
        await native.goto(`${t.origin}${RECOVERY_LOCATION}`);
        await expect(native.locator(`[data-creation-recovery-operation="${omitted}"]`)).toHaveCount(0);
        for (let n = 0; n < 5; n += 1) {
          if (await native.locator(`[data-creation-recovery-operation="${omitted}"]`).count()) break;
          await Promise.all([native.waitForURL(/cursor=/), native.locator('[data-creation-recovery-next]').click()]);
        }
        const target = native.locator(`[data-creation-recovery-operation="${omitted}"]`);
        await expect(target).toBeVisible();
        const before = native.url();
        await target.getByRole('button', { name: 'Cancel this submission' }).click();
        await expect(native.locator('.notice')).toContainText('The submission was cancelled.');
        expect(new URL(native.url()).searchParams.get('cursor')).toBe(new URL(before).searchParams.get('cursor'));
        await expect(native.locator(`[data-creation-recovery-operation="${omitted}"]`)).toHaveAttribute('data-creation-recovery-category', 'closed');
        await native.setViewportSize({ width: 360, height: 760 });
        expect(await native.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
        await t.shot('f4-native-page-narrow.png', native);
        expect(nativePosts).toEqual(['/creation-operations/recovery/close']);
        expect(await native.content()).not.toMatch(/cc[or]1\./);
      } finally {
        await context.close();
      }
      expect(omitted).not.toBeNull();
      expect(t.db.prepare('SELECT state FROM creation_operations WHERE operation_id = ?').pluck().get(omitted)).toBe('closed');
      expect(t.db.prepare("SELECT COUNT(*) FROM creation_operations WHERE state = 'accepted'").pluck().get()).toBe(100);
      expect(t.db.prepare('SELECT COUNT(*) FROM fixture_widgets').pluck().get()).toBe(3);
      t.evidence('f4-native-traversal', { admitted: 101, pages: 6, closedFromLaterPage: omitted, acceptedAfter: 100 });
      await t.clean();
    }, opts());
  });

  test('several unresolved operations in the dialog: distinct candidates, deliberate keyboard selection, Show more pages the listing', async ({ page }) => {
    await withCreationFixture(page, async (t) => {
      await t.open();
      const csrf = await t.dialog.locator('[name="_csrf"]').inputValue();
      const first = (await (await page.request.post(`${t.origin}/creation-operations`, {
        headers: { Accept: 'application/json', 'X-CSRF-Token': csrf }, data: { operationType: WIDGET_TYPE, scope: shelfScope(1) },
      })).json()).creation;
      const ownerKey = t.db.prepare('SELECT owner_key FROM creation_operations WHERE operation_id = ?').pluck().get(first.operationId);
      const orchestrator = t.app.locals.creationOperationOrchestrator;
      const admit = (ticket, title) => orchestrator.admit({ operationType: WIDGET_TYPE, scope: shelfScope(1), ownerKey, ticket, input: { title, parts: [] } });
      admit(first.ticket, 'Candidate 0');
      const tickets = new Map([[first.operationId, first.ticket]]);
      for (let n = 1; n < 24; n += 1) {
        const op = orchestrator.issue({ operationType: WIDGET_TYPE, scope: shelfScope(1), ownerKey });
        admit(op.ticket, `Candidate ${n}`);
        tickets.set(op.operationId, op.ticket);
      }
      await page.evaluate(() => localStorage.clear());
      await t.open();
      await expect(t.hint).toContainText(CANDIDATES_MANY);
      await t.openDialog();
      const rows = t.panel.locator('[data-creation-candidate]');
      await expect(rows).toHaveCount(5);
      expect(t.operations().every((op) => op.state === 'accepted')).toBe(true);
      await t.shot('f4-dialog-candidates.png', t.dialog);
      // Show more: 5 → … → 20 locally, then the next listing page by cursor.
      for (let n = 0; n < 4; n += 1) await t.action('Show more').click();
      await expect(rows).toHaveCount(24);
      await expect(t.action('Show more')).toHaveCount(0);
      const ids = await rows.evaluateAll((nodes) => nodes.map((n) => n.dataset.creationCandidate));
      expect(new Set(ids).size).toBe(24);
      expect([...ids].sort()).toEqual([...tickets.keys()].sort());
      // Deliberate selection by keyboard; the focused title keeps no stale click target.
      await t.title.focus();
      const chosen = ids[17];
      await t.panel.locator(`[data-creation-candidate="${chosen}"] button`).focus();
      await page.keyboard.press('Enter');
      await expect(t.panel).toContainText(VERIFY);
      await expect(t.panel).toContainText('Other earlier submissions here were not confirmed either.');
      await t.shot('f4-dialog-selected.png', t.dialog);
      const title = await t.db.prepare('SELECT operation_id FROM creation_operations WHERE operation_id = ?').pluck().get(chosen);
      expect(title).toBe(chosen);
      await page.setViewportSize({ width: 360, height: 760 });
      const overflow = await t.dialog.evaluate((node) => {
        const card = node.querySelector('.app-dialog-card');
        return card.scrollWidth - card.clientWidth;
      });
      expect(overflow).toBeLessThanOrEqual(0);
      await t.shot('f4-dialog-selected-narrow.png', page);
      await page.setViewportSize({ width: 1280, height: 800 });
      // Cancel only the chosen one; the others stay distinct and unresolved.
      await t.action('Cancel original submission').click();
      await expect(t.panel.locator('[data-creation-recovery-message]')).toHaveText(CLOSED);
      expect(t.db.prepare("SELECT COUNT(*) FROM creation_operations WHERE state = 'closed'").pluck().get()).toBe(1);
      expect(t.db.prepare('SELECT state FROM creation_operations WHERE operation_id = ?').pluck().get(chosen)).toBe('closed');
      expect(t.domainPosts()).toBe(0);
      expect(t.posts.filter((p) => p === '/creation-operations/recover')).toHaveLength(1);
      await t.clean();
    }, opts());
  });
});
