// POST /releases (releases.release.create, releases.selected-assets-release.create),
// POST /notes/books/:bookId/chapters (notes.chapter.create), coverless
// POST /notes/books (notes.book.create) and the Settings
// creations (POST /settings/tags, POST /settings/asset-categories and
// POST /settings/defaults/project-options/:catalogue/add) require a creation
// key. Tests whose subject is not the key policy itself submit the way
// every maintained caller does: issue the operation identity for the
// submission's own target first (POST /creation-operations, with the request's
// CSRF token), then send the creation with it as `Idempotency-Key`.
//
// `keyedReleasesPost(agent)`, `keyedChapterPost(agent, url)`,
// `keyedBookPost(agent)` and `keyedSettingsPost(agent, url)` are drop-ins for `agent.post(url)`: every chained call (`send`, `set`, `type`, `field`,
// `expect`, ...) is recorded and replayed on the real request once it is
// awaited. A submission whose target cannot be named, that carries no CSRF
// token, or that already carries a key is sent exactly as written. An
// issuance that does not yield a ticket rejects with its own status and code
// rather than being concealed by an unkeyed request (an unrelated 428).
const RELEASE_TYPE = 'releases.release.create';
const SELECTED_ASSETS_TYPE = 'releases.selected-assets-release.create';
const CHAPTER_TYPE = 'notes.chapter.create';
const TAG_TYPE = 'settings.tag.create';
const CATEGORY_DEFAULT_TYPE = 'settings.asset-category-default.create';
const PROJECT_OPTION_TYPE = 'settings.project-option.create';
const BOOK_TYPE = 'notes.book.create';

export class CreationIssuanceRefused extends Error {
  constructor(target, response) {
    super(`Issuance for ${target.operationType} ${target.scope} was refused: ${response.status} ${response.body?.code ?? ''}`.trim());
    this.name = 'CreationIssuanceRefused';
    this.issuance = { ...target, status: response.status, code: response.body?.code ?? null };
  }
}

function fieldsOf(steps) {
  const fields = {};
  for (const [name, args] of steps) {
    if (name === 'field') {
      fields[args[0]] = args[1];
    } else if (name === 'send') {
      const [value] = args;
      if (typeof value === 'string') {
        for (const [key, entry] of new URLSearchParams(value)) fields[key] = entry;
      } else if (value && typeof value === 'object') {
        Object.assign(fields, value);
      }
    }
  }
  return fields;
}

function headerOf(steps, wanted) {
  let found;
  for (const [name, args] of steps) {
    if (name !== 'set') continue;
    if (typeof args[0] === 'string' && args[0].toLowerCase() === wanted) found = args[1];
    else if (args[0] && typeof args[0] === 'object') {
      for (const [key, value] of Object.entries(args[0])) if (key.toLowerCase() === wanted) found = value;
    }
  }
  return found;
}

function releaseTarget(fields) {
  const selectedAssets = Object.hasOwn(fields, 'releaseCreateFlow') || Object.hasOwn(fields, 'selectedAssetIds');
  if (!selectedAssets) return { operationType: RELEASE_TYPE, scope: 'releases' };
  const projectId = String(fields.projectId ?? '').trim();
  return /^[1-9][0-9]*$/.test(projectId) ? { operationType: SELECTED_ASSETS_TYPE, scope: `project:${projectId}` } : null;
}

function chapterTarget(url) {
  const match = /^\/notes\/books\/([1-9][0-9]*)\/chapters\/?(?:\?.*)?$/.exec(url);
  return match ? { operationType: CHAPTER_TYPE, scope: `book:${match[1]}` } : null;
}

// A selected cover (a non-empty `cover` attachment) is the unkeyed cover
// upload, which is not a keyed creation; an empty part is the unselected
// browser placeholder.
function bookTarget(_fields, steps) {
  const cover = steps.some(([name, args]) => name === 'attach' && args[0] === 'cover'
    && !(Buffer.isBuffer(args[1]) && args[1].length === 0));
  return cover ? null : { operationType: BOOK_TYPE, scope: 'books' };
}

function settingsTarget(url) {
  const path = url.split('?')[0].replace(/\/$/, '');
  if (path === '/settings/tags') return { operationType: TAG_TYPE, scope: 'tags' };
  if (path === '/settings/asset-categories') return { operationType: CATEGORY_DEFAULT_TYPE, scope: 'asset-category-defaults' };
  const option = /^\/settings\/defaults\/project-options\/(status|project-type)\/add$/.exec(path);
  return option ? { operationType: PROJECT_OPTION_TYPE, scope: `project-options:${option[1]}` } : null;
}

export async function issueCreationTicket(agent, csrf, target) {
  const response = await agent.post('/creation-operations').set('Accept', 'application/json')
    .set('X-CSRF-Token', csrf).send(target);
  if (response.status === 201) return response.body.creation.ticket;
  throw new CreationIssuanceRefused(target, response);
}

function keyedPost(agent, url, targetFor) {
  const steps = [];
  let running = null;
  const run = async () => {
    const fields = fieldsOf(steps);
    const csrf = typeof fields._csrf === 'string' ? fields._csrf : headerOf(steps, 'x-csrf-token');
    const explicit = Object.hasOwn(fields, '_creationOperation') || headerOf(steps, 'idempotency-key') !== undefined;
    const target = targetFor(fields, steps);
    const ticket = target && typeof csrf === 'string' && csrf && !explicit
      ? await issueCreationTicket(agent, csrf, target) : null;
    let request = agent.post(url);
    if (ticket) request = request.set('Idempotency-Key', ticket);
    for (const [name, args] of steps) request = request[name](...args);
    return request;
  };
  const builder = new Proxy({}, {
    get(_target, property) {
      if (property === 'then') {
        return (resolve, reject) => {
          running ??= run();
          return running.then(resolve, reject);
        };
      }
      if (property === 'catch' || property === 'finally') {
        return (...args) => {
          running ??= run();
          return running[property](...args);
        };
      }
      return (...args) => {
        steps.push([property, args]);
        return builder;
      };
    },
  });
  return builder;
}

export function keyedReleasesPost(agent, url = '/releases') {
  return keyedPost(agent, url, releaseTarget);
}

export function keyedChapterPost(agent, url) {
  return keyedPost(agent, url, () => chapterTarget(url));
}

export function keyedBookPost(agent, url = '/notes/books') {
  return keyedPost(agent, url, bookTarget);
}

export function keyedSettingsPost(agent, url) {
  return keyedPost(agent, url, () => settingsTarget(url));
}
