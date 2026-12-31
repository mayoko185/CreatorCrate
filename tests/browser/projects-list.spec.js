import { test, expect } from '@playwright/test';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createApp } from '../helpers/app.js';
import { closeDatabase } from '../../src/db.js';
import { installationAuthentication } from '../helpers/native-authentication-double.js';
import { resolveProjectDir } from '../../src/storage/project-storage.js';
import sharp from 'sharp';
import { openTestDatabase } from '../helpers/database.js';
import { primaryImagesOf } from '../helpers/project-primary-images.js';

async function withProjectsApp(run, setup) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'creatorcrate-projects-list-'));
  const projectsRoot = path.join(root, 'projects');
  const appDataRoot = path.join(root, 'app');
  const previewRoot = path.join(root, 'previews');
  fs.mkdirSync(projectsRoot); fs.mkdirSync(appDataRoot); fs.mkdirSync(previewRoot);
  const db = openTestDatabase(path.join(root, 'test.db'));
  let server;
  try {
    const authentication = installationAuthentication(appDataRoot);
    const app = createApp({ appName: 'CreatorCrate', db, projectsRoot, previewRoot }, { appDataRoot, authentication });
    const active = app.locals.projectService.create({
      title: 'Active List Project With A Deliberately Long Title For Truncation',
      status: 'ready',
    });
    const archived = app.locals.projectService.create({ title: 'Archived List Project', status: 'ready' });
    db.prepare("UPDATE projects SET status = 'archived', archived_at = '2026-01-02 00:00:00' WHERE id = ?").run(archived.id);
    const extra = setup ? await setup({ app, db, projectsRoot }) : {};
    server = app.listen(0, '127.0.0.1');
    await new Promise(resolve => server.once('listening', resolve));
    await run({ origin: `http://127.0.0.1:${server.address().port}`, activeId: active.id, archivedId: archived.id, ...extra });
  } finally {
    if (server) await new Promise(resolve => server.close(resolve));
    closeDatabase(db);
    fs.rmSync(root, { recursive: true, force: true });
  }
}

const TITLE_BOUND = '[data-dashboard-title-info-bound="true"]';

// Hovering the sidebar expands it over the content, so "away" is the top-right corner.
async function moveAway(page) {
  const { width } = page.viewportSize();
  await page.mouse.move(width - 4, 4, { steps: 5 });
}

function currentPath(page) {
  const url = new URL(page.url());
  return url.pathname + url.search;
}

function listParts(page, projectId) {
  const row = page.locator(`tr[data-project-id="${projectId}"]`);
  return {
    row,
    title: row.locator('[data-calendar-info-trigger]'),
    card: page.locator(`#projects-list-info-${projectId}`),
  };
}

test('Projects List renders aligned columns and the shared hover/pin information card', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await page.setViewportSize({ width: 1280, height: 900 });

  await withProjectsApp(async ({ origin, activeId }) => {
    await page.goto(`${origin}/projects?view=list`);
    await page.locator(TITLE_BOUND).first().waitFor({ state: 'attached' });
    await expect(page.locator('.projects-list-table thead th')).toHaveText(
      ['Project', 'Status', 'Type', 'Assets', 'Updated'],
    );
    await expect(page.locator('.projects-list-table tbody tr').first().locator('td')).toHaveCount(5);
    await expect(page.locator('.projects-list-table tbody tr a:visible, .projects-list-table tbody tr .button:visible')).toHaveCount(0);
    const { row, title, card } = listParts(page, activeId);
    const thumb = row.locator('.projects-list-thumb');
    expect(await thumb.evaluate((node) => [node.offsetWidth, node.offsetHeight])).toEqual([48, 48]);
    expect(await title.evaluate((node) => node.scrollWidth > node.clientWidth)).toBe(true);
    expect(await row.evaluate((node) => getComputedStyle(node).transform)).toBe('none');

    // Transient hover follows the pointer and closes when it leaves.
    const titleBox = await title.boundingBox();
    await page.mouse.move(titleBox.x + 4, titleBox.y + 3, { steps: 4 });
    await expect(card).toBeVisible();
    await expect(title).toHaveAttribute('aria-expanded', 'true');
    const hoverBox = await card.boundingBox();
    await page.mouse.move(titleBox.x + titleBox.width - 4, titleBox.y + titleBox.height - 3, { steps: 6 });
    await expect.poll(async () => (await card.boundingBox()).x !== hoverBox.x).toBe(true);
    await moveAway(page);
    await expect(card).toBeHidden();
    await expect(title).toHaveAttribute('aria-expanded', 'false');

    // A click pins the card; clicks inside it neither close it nor navigate the row.
    await title.click();
    await expect(card).toBeVisible();
    await moveAway(page);
    await expect(card).toBeVisible();
    await card.locator('.asset-viewer-grid-card-info-heading').click();
    await expect(card).toBeVisible();
    expect(currentPath(page)).toBe('/projects?view=list');

    // Clicking the pinned title again, an outside click, and Escape all dismiss.
    await title.click();
    await expect(card).toBeHidden();
    await title.click();
    await expect(card).toBeVisible();
    await page.locator('.results-meta').click();
    await expect(card).toBeHidden();
    await title.click();
    await expect(card).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(card).toBeHidden();
    await expect(title).toBeFocused();

    // Keyboard activation pins as well, and the card's Open action navigates.
    await page.keyboard.press('Enter');
    await expect(card).toBeVisible();
    await expect(title).toHaveAttribute('aria-expanded', 'true');
    await card.getByRole('link', { name: 'Open project' }).click();
    await expect.poll(() => currentPath(page)).toBe(`/projects/${activeId}`);
  });
  expect(pageErrors).toEqual([]);
});

test('Projects List text selection from a pinned card onto its title does not navigate the row', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await withProjectsApp(async ({ origin, activeId }) => {
    await page.goto(`${origin}/projects?view=list`);
    await page.locator(TITLE_BOUND).first().waitFor({ state: 'attached' });
    const { row, title, card } = listParts(page, activeId);
    await title.click();
    await expect(card).toBeVisible();
    await moveAway(page);
    await expect(card).toBeVisible();

    // A press on the card heading released over the title clicks their shared wrapper.
    const heading = await card.locator('.asset-viewer-grid-card-info-heading').boundingBox();
    const titleBox = await title.boundingBox();
    await page.mouse.move(heading.x + heading.width - 4, heading.y + heading.height / 2);
    await page.mouse.down();
    await page.mouse.move(titleBox.x + titleBox.width / 2, titleBox.y + titleBox.height / 2, { steps: 8 });
    await page.mouse.up();
    await page.waitForTimeout(300);
    expect(currentPath(page)).toBe('/projects?view=list');

    await page.keyboard.press('Escape');
    await expect(card).toBeHidden();
    await row.locator('td').nth(1).click();
    await expect.poll(() => currentPath(page)).toBe(`/projects/${activeId}`);
  });
});

test('Projects List rows navigate from the background and offer Edit only for non-archived projects', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await withProjectsApp(async ({ origin, activeId, archivedId }) => {
    await page.goto(`${origin}/projects?view=list&status=ready&status=archived`);
    await page.locator(TITLE_BOUND).first().waitFor({ state: 'attached' });

    const archived = listParts(page, archivedId);
    await archived.title.click();
    await expect(archived.card.getByRole('link', { name: 'Open project' })).toBeVisible();
    await expect(archived.card.getByRole('link', { name: 'Edit project' })).toHaveCount(0);
    await page.keyboard.press('Escape');

    const active = listParts(page, activeId);
    await active.row.locator('td').nth(1).click();
    await expect.poll(() => currentPath(page)).toBe(`/projects/${activeId}`);
  });
});

test('Projects List Edit opens Edit Project in place and Cancel, errors and Save keep the list context', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await withProjectsApp(async ({ origin, activeId }) => {
    const listPath = '/projects?view=list&status=ready&sort=title&order=asc';
    const openEdit = async () => {
      const { title, card } = listParts(page, activeId);
      await title.click();
      await expect(card).toBeVisible();
      await card.getByRole('link', { name: 'Edit project' }).click();
      const dialog = page.locator('#project-edit-dialog');
      await expect(dialog).toBeVisible();
      await expect(dialog.locator('#edit-project-title')).toBeVisible();
      await expect(card).toBeHidden();
      expect(currentPath(page)).toBe(listPath);
      return dialog;
    };
    await page.goto(origin + listPath);
    await page.locator(TITLE_BOUND).first().waitFor({ state: 'attached' });
    await page.evaluate(() => { window.__projectsListMarker = true; });

    // Close leaves the list as it was and returns focus to the title.
    let dialog = await openEdit();
    await dialog.getByRole('button', { name: 'Close Edit Project' }).click();
    await expect(dialog).toBeHidden();
    await expect(listParts(page, activeId).title).toBeFocused();
    expect(currentPath(page)).toBe(listPath);

    // Validation errors stay in the dialog with the draft kept; New Project's
    // same-named field is untouched.
    dialog = await openEdit();
    await dialog.locator('#edit-project-title').fill('');
    await dialog.locator('#edit-project-description').fill('Draft kept');
    await dialog.getByRole('button', { name: 'Save changes' }).click();
    await expect(dialog.locator('#edit-project-title')).toHaveAttribute('aria-invalid', 'true');
    await expect(dialog.locator('#edit-project-description')).toHaveValue('Draft kept');
    await expect(page.locator('#project-create-dialog #title')).not.toHaveAttribute('aria-invalid', 'true');
    expect(currentPath(page)).toBe(listPath);

    // Save stays on the same list and refreshes it in place.
    await dialog.locator('#edit-project-title').fill('Renamed From The List');
    await dialog.getByRole('button', { name: 'Save changes' }).click();
    await expect(dialog).toBeHidden();
    await expect(listParts(page, activeId).title).toHaveText('Renamed From The List');
    await expect(page.locator('[data-dialog-feedback]')).toContainText('Project updated.');
    expect(currentPath(page)).toBe(listPath);
    expect(await page.evaluate(() => window.__projectsListMarker)).toBe(true);

    // Reopening loads the saved values.
    dialog = await openEdit();
    await expect(dialog.locator('#edit-project-title')).toHaveValue('Renamed From The List');
    await expect(dialog.locator('#edit-project-description')).toHaveValue('Draft kept');
    await page.keyboard.press('Escape');
    await expect(dialog).toBeHidden();
  });
});

test('Projects List information cards work after live replacement and Back/Forward', async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await withProjectsApp(async ({ origin, activeId }) => {
    await page.goto(`${origin}/projects?view=grid`);
    await page.evaluate(() => { window.__projectsListMarker = true; });

    await page.getByRole('link', { name: 'List view' }).click();
    await expect(page.locator('[data-projects-list-table]')).toBeVisible();
    expect(await page.evaluate(() => window.__projectsListMarker)).toBe(true);
    await expect.poll(() => currentPath(page)).toBe('/projects?view=list');

    const { title, card } = listParts(page, activeId);
    await title.click();
    await expect(card).toBeVisible();
    await page.keyboard.press('Escape');

    await page.goBack();
    await expect(page.locator('.project-grid')).toBeVisible();
    await page.goForward();
    await expect(page.locator('[data-projects-list-table]')).toBeVisible();
    const replayed = listParts(page, activeId);
    await replayed.title.click();
    await expect(replayed.card).toBeVisible();
    expect(await page.evaluate(() => window.__projectsListMarker)).toBe(true);
  });
});

test('Projects List keeps aligned columns with horizontal scrolling at phone width', async ({ page }) => {
  await page.setViewportSize({ width: 375, height: 740 });
  await withProjectsApp(async ({ origin, activeId }) => {
    await page.goto(`${origin}/projects?view=list`);
    await page.locator(TITLE_BOUND).first().waitFor({ state: 'attached' });
    const scroller = page.locator('.projects-list-scroll');
    expect(await scroller.evaluate((node) => node.scrollWidth > node.clientWidth)).toBe(true);
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);
    const { row, title, card } = listParts(page, activeId);
    expect(await row.evaluate((node) => getComputedStyle(node).display)).toBe('table-row');
    await title.click();
    await expect(card).toBeVisible();
    const box = await card.boundingBox();
    expect(box.x >= 0 && box.x + box.width <= 375).toBe(true);
  });
});

async function seedGridStyleImages({ app, db, projectsRoot }) {
  const seed = async (title, width, height) => {
    const project = app.locals.projectService.create({ title, status: 'ready' });
    const { project_dir: projectDir } = db.prepare('SELECT project_dir FROM projects WHERE id = ?').get(project.id);
    const categories = app.locals.projectAssetCategoryService;
    if (!categories.listForReorder(project.id).some((candidate) => candidate.directory_slug === 'wip')) {
      categories.addWithDirectory(project.id, { displayName: 'WIP', directorySlug: 'wip' });
    }
    const categoryDir = path.join(resolveProjectDir(projectsRoot, projectDir), 'wip');
    fs.mkdirSync(categoryDir, { recursive: true });
    await sharp({ create: { width, height, channels: 3, background: '#3366cc' } }).png()
      .toFile(path.join(categoryDir, 'cover.png'));
    app.locals.assetScanner.scanProjectAssets(project.id);
    const asset = app.locals.assetScanner.repository.findByProjectId(project.id)[0];
    await primaryImagesOf(db).setPrimaryImage(project.id, asset.id);
    return project.id;
  };
  return { wideId: await seed('Wide Cover Project', 640, 160), tallId: await seed('Tall Cover Project', 160, 640) };
}

function gridPreview(page, projectId) {
  const card = page.locator('[data-project-card]', { has: page.locator(`a[href="/projects/${projectId}"]`) });
  return {
    link: card.locator('.project-grid-card-preview-link'),
    image: card.locator('[data-preview-image]'),
    info: card.locator('[data-project-info-card]'),
  };
}

async function linkSize(link) {
  return link.evaluate((node) => {
    const box = node.getBoundingClientRect();
    return { width: Math.round(box.width), height: Math.round(box.height) };
  });
}

test('Projects Grid style crops previews to squares only when Cropped is saved', async ({ page }) => {
  const pageErrors = [];
  page.on('pageerror', (error) => pageErrors.push(error.message));
  await page.setViewportSize({ width: 1280, height: 900 });

  await withProjectsApp(async ({ origin, wideId, tallId, activeId }) => {
    // Uncropped (default): previews keep their source aspect ratios.
    await page.goto(`${origin}/projects?view=grid`);
    await expect(page.locator('.project-grid')).toHaveAttribute('data-grid-style', 'uncropped');
    const wide = gridPreview(page, wideId);
    const tall = gridPreview(page, tallId);
    await expect(wide.image).toBeVisible();
    await expect(tall.image).toBeVisible();
    const uncroppedWide = await linkSize(wide.link);
    const uncroppedTall = await linkSize(tall.link);
    expect(uncroppedWide.width).toBeGreaterThan(uncroppedWide.height * 3);
    expect(uncroppedTall.height).toBeGreaterThan(uncroppedTall.width * 3);

    // WP10b: choose Cropped in Filters & Defaults (applies to the current
    // page at once), then save it explicitly with Save new defaults.
    await page.getByRole('link', { name: 'Filters & Defaults', exact: true }).click();
    await expect(page.locator('[data-projects-defaults-save]')).toBeEnabled();
    await page.locator('#projects-grid-style').selectOption('cropped', { force: true });
    await expect(page.locator('.project-grid')).toHaveAttribute('data-grid-style', 'cropped');
    await page.locator('[data-projects-defaults-save]').click();
    await expect(page.locator('#projects-defaults-form [data-settings-fetch-save-status]')).toHaveText('Defaults saved.');
    await expect(page.locator('.project-grid')).toHaveAttribute('data-grid-style', 'cropped');
    await page.keyboard.press('Escape');
    await expect(page.locator('#projects-filter-dialog')).toBeHidden();
    // The pointer is still where Save was clicked, now over a grid card whose
    // hover card would cover the next target; start the hover checks from a
    // neutral pointer position with no information card open.
    await moveAway(page);
    await expect(page.locator('[data-project-info-card]:visible')).toHaveCount(0);

    for (const preview of [gridPreview(page, wideId), gridPreview(page, tallId)]) {
      await expect(preview.image).toBeVisible();
      const size = await linkSize(preview.link);
      expect(Math.abs(size.width - size.height)).toBeLessThanOrEqual(1);
      const styles = await preview.image.evaluate((node) => {
        const box = node.getBoundingClientRect();
        const link = node.parentElement.getBoundingClientRect();
        const computed = getComputedStyle(node);
        return {
          objectFit: computed.objectFit,
          objectPosition: computed.objectPosition,
          fills: Math.abs(box.width - link.width) <= 1 && Math.abs(box.height - link.height) <= 1,
          overflow: getComputedStyle(node.parentElement).overflow,
        };
      });
      expect(styles).toEqual({ objectFit: 'cover', objectPosition: '50% 50%', fills: true, overflow: 'hidden' });
    }

    // Missing-image cards share the square viewport and keep their message.
    const missing = gridPreview(page, activeId);
    await expect(missing.link).toHaveText('No image');
    const missingSize = await linkSize(missing.link);
    expect(Math.abs(missingSize.width - missingSize.height)).toBeLessThanOrEqual(1);

    // Hover information cards are not clipped by the square viewport.
    const croppedWide = gridPreview(page, wideId);
    await croppedWide.link.hover();
    await expect(croppedWide.info).toBeVisible();
    const infoBox = await croppedWide.info.boundingBox();
    const linkBox = await croppedWide.link.boundingBox();
    expect(infoBox.height).toBeGreaterThan(0);
    const hit = await page.evaluate(({ x, y }) => (
      document.elementFromPoint(x, y)?.closest('[data-project-info-card]') !== null
    ), { x: infoBox.x + infoBox.width / 2, y: infoBox.y + infoBox.height - 4 });
    expect(hit).toBe(true);
    expect(infoBox.y + infoBox.height > linkBox.y + linkBox.height
      || infoBox.x + infoBox.width > linkBox.x + linkBox.width
      || infoBox.x < linkBox.x).toBe(true);
    await moveAway(page);

    // Card navigation still follows the preview link.
    await croppedWide.link.click();
    await expect.poll(() => currentPath(page)).toBe(`/projects/${wideId}`);

    // List is unaffected, and returning to Grid keeps Cropped.
    await page.goto(`${origin}/projects?view=list`);
    await expect(page.locator('[data-projects-list-table]')).toBeVisible();
    await expect(page.locator('[data-grid-style]')).toHaveCount(0);
    await page.getByRole('link', { name: 'Grid view' }).click();
    await expect(page.locator('.project-grid')).toHaveAttribute('data-grid-style', 'cropped');
    await page.reload();
    await expect(page.locator('.project-grid')).toHaveAttribute('data-grid-style', 'cropped');
  }, seedGridStyleImages);
  expect(pageErrors).toEqual([]);
});
