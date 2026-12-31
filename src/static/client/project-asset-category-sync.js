import { syncCreatorCrateDropdownFromNative } from './dropdowns.js';

export const PROJECT_ASSET_CATEGORIES_CHANGED = 'project-asset-categories-changed';

export function syncRenderedSelect(current, rendered, { useRenderedSelection = false } = {}) {
  if (!current || !rendered) return false;
  const previous = current.value;
  const renderedValue = rendered.value;
  current.replaceChildren(...Array.from(rendered.options).map((option) => option.cloneNode(true)));
  const valid = Array.from(current.options).some((option) => option.value === previous && !option.disabled);
  current.value = !useRenderedSelection && valid ? previous : renderedValue;

  const dropdown = current.nextElementSibling;
  const renderedDropdown = rendered.nextElementSibling;
  const panel = dropdown?.querySelector?.('.asset-filter-multiselect-panel');
  const renderedPanel = renderedDropdown?.querySelector?.('.asset-filter-multiselect-panel');
  if (panel && renderedPanel) {
    panel.replaceChildren(...Array.from(renderedPanel.childNodes).map((node) => node.cloneNode(true)));
  }
  syncCreatorCrateDropdownFromNative(current);
  return valid;
}

export function syncProjectAssetCategoryConsumers(document, renderedPage) {
  for (const current of document.querySelectorAll('[data-processing-category-select]')) {
    const rendered = renderedPage.getElementById(current.id);
    if (!rendered) continue;
    const valid = syncRenderedSelect(current, rendered);
    const root = current.closest('[data-processing-root]');
    if (!valid && root && !root.__ccProcessingJob && !root.__ccProcessingBusy
      && root.querySelector('[data-processing-scope-option="category"]')?.checked) {
      const fallback = root.querySelector('[data-processing-scope-option="project"]')
        || root.querySelector('[data-processing-scope-option="selected"]');
      if (fallback) fallback.checked = true;
    }
  }

  for (const output of document.querySelectorAll('[data-processing-field="outputCategorySlug"], [data-processing-field="outputDirectory"]')) {
    const rendered = renderedPage.getElementById(output.id);
    const previous = output.value;
    syncRenderedSelect(output, rendered);
    const root = output.closest('[data-processing-root]');
    if (previous !== output.value && !root?.__ccProcessingJob && !root?.__ccProcessingBusy) {
      const Event = document.defaultView?.Event || globalThis.Event;
      if (typeof Event === 'function') output.dispatchEvent?.(new Event('change', { bubbles: true }));
    }
  }

  const manager = document.getElementById('project-asset-category-management-dialog');
  const currentDefault = manager?.querySelector('[name="defaultCategory"]');
  const renderedDefault = renderedPage.getElementById(currentDefault?.id);
  if (currentDefault && renderedDefault && !manager.__creatorCrateAppDialogState?.assetBrowserDefault?.pending) {
    syncRenderedSelect(currentDefault, renderedDefault, { useRenderedSelection: true });
    const currentFallback = manager.querySelector('[data-asset-browser-default-fallback]');
    const renderedFallback = renderedPage.getElementById(currentFallback?.id);
    if (currentFallback && renderedFallback) {
      currentFallback.replaceChildren(...Array.from(renderedFallback.childNodes).map((node) => node.cloneNode(true)));
      currentFallback.hidden = renderedFallback.hidden;
    }
    const state = manager.__creatorCrateAppDialogState?.assetBrowserDefault;
    if (state) {
      state.confirmedValue = currentDefault.value;
      state.unconfirmed = false;
    }
  }
}

export function notifyProjectAssetCategoriesChanged(element) {
  const document = element?.ownerDocument;
  const Event = document?.defaultView?.Event || globalThis.Event;
  if (document?.dispatchEvent && typeof Event === 'function') {
    document.dispatchEvent(new Event(PROJECT_ASSET_CATEGORIES_CHANGED));
  }
}

// Notices of a category change whose outcome the server could not establish.
const UNCONFIRMED_NOTICES = new Set([
  'category_outcome_unknown', 'category_create_unconfirmed', 'category_create_unsettled',
  'category_delete_unconfirmed', 'category_mutation_unconfirmed',
]);
// Of these, and of a change that was not saved, those whose folder work is left to recovery.
const RECOVERY_NOTICES = new Set([
  'category_create_unconfirmed', 'category_create_unsettled', 'category_delete_unconfirmed',
  'category_create_refused_unsettled', 'category_create_removal_unrecorded', 'category_create_removed_unconfirmed',
  'category_create_removed_unsettled', 'category_create_removal_uncertain', 'category_create_unfinished',
  'category_directory_in_use',
]);
const RECOVERY = 'Open Recovery Details for this project and use Check again.';
// Why a change was certainly not saved, where its notice establishes that.
const REFUSAL_REASONS = Object.freeze({
  category_project_busy: 'Another project operation is already in progress; try again once it has finished.',
  category_directory_in_use: "This category's folder is in use or awaiting recovery.",
  category_enable_failed: "The category's folder may be inaccessible.",
  category_native_busy: 'CreatorCrate is busy; try again shortly.',
  category_native_unavailable: 'Category changes are unavailable right now.',
  category_create_folder_unestablished: 'What became of the folder it created could not be established; check the project folder before trying again.',
});

/**
 * What the answer to a category change establishes, which arrives as the page
 * it redirected to: `{ state, recovery, reason }`, where `state` is 'confirmed',
 * 'refused' (certainly not saved) or 'unconfirmed'. Without an answer, with a
 * server failure or an answer that tells neither, the change may have been
 * saved. `notice` is the only one that confirms it; without one, any
 * successful answer that tells no failure does.
 */
export function categoryChangeOutcome(response, notice = null) {
  const outcome = (state, told = null) => ({
    state,
    recovery: RECOVERY_NOTICES.has(told),
    reason: (state === 'refused' && REFUSAL_REASONS[told]) || '',
  });
  let told = null;
  let path = '';
  try {
    const url = new URL(response.url);
    told = url.searchParams.get('notice');
    path = url.pathname;
  } catch {
    // An answer that names no page.
  }
  if (UNCONFIRMED_NOTICES.has(told)) return outcome('unconfirmed', told);
  if (response?.ok) {
    if (notice === null ? !/_(?:failed|invalid)$/.test(told ?? '') : response.redirected && told === notice) return outcome('confirmed');
    // The session ended before the change was asked for.
    return outcome(told || path === '/login' ? 'refused' : 'unconfirmed', told);
  }
  return outcome(response?.status >= 400 && response.status < 500 ? 'refused' : 'unconfirmed', told);
}

/**
 * That outcome in words: `failure` tells what was not saved and `restored` that
 * the control shows the former state again, which is said only where it does;
 * `question` is what is not known, and `saved` what a reload then shows.
 */
export function categoryChangeMessage({ state, recovery, reason }, { failure, restored, question, saved }) {
  const reload = `Reload the categories to see ${saved} before trying again.`;
  const parts = state === 'refused'
    ? [failure, restored || reload, reason, recovery ? RECOVERY : '']
    : [`Could not confirm ${question}.`, recovery ? RECOVERY : '', reload];
  return parts.filter(Boolean).join(' ');
}

/**
 * Tells how a category change stands in its live region. Progress and success
 * are for a screen reader alone, as the control shows them. A change that was
 * not saved, or may not have been, is shown to everyone: its control looks the
 * same as a saved one. It is one element either way, so nothing is announced twice.
 */
export function tellCategoryChange(region, message, { failed = false } = {}) {
  if (!region) return;
  region.classList?.toggle('sr-only', !failed);
  region.classList?.toggle('error-summary', failed);
  region.setAttribute?.('role', failed ? 'alert' : 'status');
  region.setAttribute?.('aria-live', failed ? 'assertive' : 'polite');
  region.textContent = message;
}
