/**
 * The selection of a Krita document as a project's primary image or a Book's
 * cover, as CreatorCrate Core makes it (native/creatorcrate-native/src/krita.rs).
 * Core alone finds the document, proves its project's directory, has it read
 * and records the selection; nothing here touches a file or the database, and
 * there is no other implementation to fall back to.
 *
 * Each selection is one retained operation (retained-operation.js) under the
 * calling web request's own authority and CSRF evidence, asked once. Any other
 * image is selected by its record alone (catalogue-changes.js), which refuses
 * a document as `ASSET_NEEDS_PROBE`.
 */
import { CatalogueChangeError, CatalogueChangeRefusal, coverSourceOf } from './catalogue-changes.js';
import { createRetainedOperation } from './retained-operation.js';

/** The job kind (crate::krita::KIND), and the label it is submitted under. */
export const KRITA_SELECTION_JOB_KIND = 'krita_selection';
export const KRITA_SELECTION_JOB_GRANT = 'krita-selection';

/**
 * @param {object} deps
 * @param {object} [deps.connection] - the hosted worker connection
 * @param {() => object} [deps.channel] - its job channel (for tests)
 */
export function createKritaSelectionClient({ connection = null, channel = null, pollMs } = {}) {
  // Without a connection no document is selected, and nothing in its place.
  const ask = connection || channel
    ? createRetainedOperation({ connection, channel, kind: KRITA_SELECTION_JOB_KIND, grant: KRITA_SELECTION_JOB_GRANT, pollMs })
    : async () => { throw new CatalogueChangeError('not_performed'); };

  async function select(operation, asset, members) {
    const told = await ask({ operation, asset, ...members }, (answer) => answer.operation === operation && answer.id === asset);
    switch (told.outcome) {
      case 'done': return { changed: told.changed, project_id: told.project_id };
      case 'refused': throw new CatalogueChangeRefusal(operation, told.code);
      case 'failed': throw new CatalogueChangeError('not_performed', { failed: true });
      default: throw new CatalogueChangeError('uncertain');
    }
  }

  return Object.freeze({
    /**
     * Makes a document with a merged image its project's primary image, chosen
     * by hand: `{ changed, project_id }`, as `selectPrimaryImage` of the
     * catalogue changes. Beside the refusals of that, `ASSET_UNSUPPORTED` is
     * also told of a document without one, or that cannot be proven to be the
     * project's own, and `SOURCE_CHANGED` of one that changed as it was read.
     */
    selectPrimaryImage: (project, asset) => select('select_primary_image', asset, { project }),

    /** Likewise the cover of a Book, with `expected` only while it has that cover (`{ kind, id }`) or none (null). */
    selectBookCover: (book, asset, { expected } = {}) => select('select_cover', asset, {
      book, ...(expected === undefined ? {} : { expected: coverSourceOf(expected) }),
    }),
  });
}
