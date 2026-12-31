/**
 * What creates or deletes the directory of a project's category: an enabled
 * Add, an enablement and a deletion. A thin client of CreatorCrate Core, which
 * alone decides them, changes the directory and writes the database
 * (native/creatorcrate-native/src/category/creation.rs, .../src/category.rs);
 * nothing here touches a file or the database, and there is no other
 * implementation to fall back to.
 *
 * Each is one retained operation (retained-operation.js) under the calling
 * request's own authority and CSRF evidence, asked for once, within the hold
 * the project's other actions of Core's share (project-hold.js). `project` is
 * the project's record as the caller read it; Core binds the operation to the
 * project, its ownership and the category again before anything physical.
 */
import { createHash } from 'node:crypto';
import { isProjectArchived } from '../services/project-state.js';
import { createRetainedOperation } from './retained-operation.js';

/** The job kinds (crate::category::creation::KIND, crate::category::KIND). */
export const CATEGORY_CREATE_JOB_KIND = 'category_create';
export const CATEGORY_DELETE_JOB_KIND = 'category_delete';

const isId = (value) => Number.isSafeInteger(value) && value > 0;

/**
 * The labels the kinds are submitted under. An Add has no category yet: its
 * label names the directory by the SHA-256 of its exact UTF-8, so two Adds of
 * one directory run in order, however long its name is.
 */
export const categoryAddGrant = (projectId, slug) => (
  `category-create:${projectId}:${createHash('sha256').update(slug, 'utf8').digest('hex')}`
);
const creationGrant = ({ scope, creation }) => (creation.mode === 'add'
  ? categoryAddGrant(scope.project_id, creation.slug) : `category-enable:${scope.project_id}:${creation.category_id}`);
const deletionGrant = ({ scope, category }) => `category:${scope.project_id}:${category.id}`;

const scopeOf = (project) => {
  if (!isId(project?.id)) throw new TypeError('A category directory requires the record of its project.');
  return { project_id: project.id, directory: project.project_dir ?? '', archived: isProjectArchived(project) };
};

/**
 * @param {object} deps
 * @param {object} [deps.connection] - the hosted worker connection
 * @param {() => object} [deps.channel] - its job channel (for tests)
 * @param {ReturnType<import('./project-hold.js').createProjectHold>} deps.hold
 */
export function createCategoryDirectoryClient({
  connection = null, channel = null, hold, pollMs,
} = {}) {
  if (typeof hold?.together !== 'function') throw new TypeError('createCategoryDirectoryClient requires the project hold.');
  const create = createRetainedOperation({
    connection, channel, kind: CATEGORY_CREATE_JOB_KIND, grant: (_, asked) => creationGrant(asked), paths: 1, pollMs,
  });
  const remove = createRetainedOperation({
    connection, channel, kind: CATEGORY_DELETE_JOB_KIND, result: 'category_deletion', grant: (_, asked) => deletionGrant(asked), paths: 1, pollMs,
  });

  return Object.freeze({
    /**
     * Each resolves with Core's summary of the operation, whatever became of it.
     *
     * @param {object} project
     * @param {() => Error} busy - the error of a project this process itself still works on
     * @throws {import('./catalogue-changes.js').CatalogueChangeError} Core was not asked, or what it did is unknown
     */
    add: (project, { displayName, slug }, busy) => hold.together(
      project.id,
      () => create({ scope: scopeOf(project), creation: { mode: 'add', display_name: displayName, slug } }, (told) => told.mode === 'add'),
      busy,
    ),

    /** Core accepts an existing valid directory, or creates a missing one. */
    enable: (project, { categoryId, slug }, busy) => hold.together(
      project.id,
      () => create(
        { scope: scopeOf(project), creation: { mode: 'enable', category_id: categoryId, slug } },
        (told) => told.mode === 'enable' && (told.category_id ?? categoryId) === categoryId,
      ),
      busy,
    ),

    remove: (project, { categoryId, slug }, busy) => hold.together(
      project.id,
      () => remove({ scope: scopeOf(project), category: { id: categoryId, slug } }, (told) => told.category_id === categoryId),
      busy,
    ),
  });
}
