/**
 * The application's settings as one web request reads them: one snapshot,
 * read by CreatorCrate Core (`settings.application` in catalogue-client.js)
 * before the request is routed and carried, as its authority is
 * (request-authority.js), in the async context of everything it causes. What
 * a page shows of the settings therefore agrees with itself, and whatever
 * presents it may read them synchronously.
 *
 * A request that changed a setting reads them again (`refresh`) for what it
 * shows afterwards. Once that failed, nothing can be read any more: the
 * earlier snapshot is never shown as the settings after the change, and the
 * change itself is not told as failed.
 *
 * Work without a web request has no settings here. Where such work still
 * reads some through this process's own connection, its composition says so
 * (src/app.js).
 */
import { AsyncLocalStorage } from 'node:async_hooks';

const store = new AsyncLocalStorage();

function held() {
  const settings = store.getStore();
  if (!settings) throw new Error('No application settings were read for this work.');
  return settings;
}

function snapshot() {
  const { current, failure } = held();
  if (failure) throw failure;
  return current;
}

function ofProject(projectId) {
  const { project } = snapshot();
  if (project?.id !== projectId) throw new Error(`The settings of project ${projectId} were not read for this request.`);
  return project;
}

/**
 * Reads the settings with `read` and runs `fn` with them.
 * @param {() => Promise<object>} read - one snapshot, as `settings.application` resolves with
 */
export async function runWithRequestSettings(read, fn) {
  return store.run({ read, current: await read(), failure: null }, fn);
}

/** The settings of the request this is called for. */
export const requestSettings = Object.freeze({
  /** A stored value of `app_meta`, or undefined. */
  getValue: (key) => snapshot().values.get(key),
  /** The value a project has of its own for an option of a page, or undefined. */
  getPageOption: (projectId, page, option) => ofProject(projectId).options.get(page)?.get(option),
  /** The stored scope of a project's page, or undefined. */
  getPageScope: (projectId, page) => ofProject(projectId).scopes.get(page),
  /** A project's stored asset browser preference, or undefined. */
  findProjectPreference: (projectId) => ofProject(projectId).preference,
  /** The default asset categories, in their order. */
  listDefaults: () => snapshot().categories.map((category) => ({ ...category })),
  /** Reads the settings again, as they are now. */
  async refresh() {
    const settings = held();
    try {
      settings.current = await settings.read();
      settings.failure = null;
    } catch (err) {
      settings.failure = err;
    }
  },
});
