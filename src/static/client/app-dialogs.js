import {
  isEnhancementBound,
  markEnhancementBound,
  setHidden,
} from './dom.js';
import { enhanceCategoryReorder } from './category-reorder.js';
import { enhanceCategorySlugAutofill } from './category-slug-autofill.js';
import {
  categoryChangeMessage,
  categoryChangeOutcome,
  notifyProjectAssetCategoriesChanged,
  tellCategoryChange,
} from './project-asset-category-sync.js';
import { enhanceAppConfirmationControls } from './confirm-dialog.js';
import {
  cleanupScrollableCategoryDialogDropdowns,
  CC_DROPDOWN_SELECTOR,
  creatorCrateDropdownForNativeSelect,
  enhanceDropdowns,
  initializeCreatorCrateDropdown,
  syncCreatorCrateDropdownDisabledState,
  syncCreatorCrateDropdownFromNative,
  updateAssetViewerFilterDisclosureState,
} from './dropdowns.js';
import {
  ASSET_GRID_SIZE_CONFIG,
  ASSET_LIST_SIZE_CONFIG,
  enhanceAssetGridSize,
  enhanceAssetListSize,
  gridSizeIsValid,
  writeGridSize,
} from './size-preferences.js';
import {
  captureFormIntent,
  CREATION_DISCOVERY_STATES,
  creationIntentsEqual,
  creationOperationRegistry,
  renderCreationRecovery,
  runCreationAction,
} from './creation-operation.js';
export function enhanceAutoSubmit(scope = globalThis.document) {
  if (!scope || typeof scope.querySelectorAll !== 'function') return 0;
  const controls = scope.querySelectorAll('[data-autosubmit]');
  controls.forEach((control) => {
    if (control.form?.matches?.('.page-size-form')) {
      return;
    }
    if (control.dataset?.autosubmit === 'fetch') return;
    if (isEnhancementBound(control, 'autoSubmitBound')) return;
    markEnhancementBound(control, 'autoSubmitBound');

    if (control.dataset?.autosubmit === 'submit') {
      let submitting = false;
      control.addEventListener('change', () => {
        const form = control.form;
        if (!form || submitting) return;
        submitting = true;
        if (typeof form.requestSubmit === 'function') form.requestSubmit();
        else form.submit?.();
      });
      return;
    }

    const state = {
      confirmedChecked: Boolean(control.checked),
      // A change that may have been saved: `confirmedChecked` may be outdated.
      unconfirmed: false,
      pending: false,
      requestedChecked: Boolean(control.checked),
    };

    control.addEventListener('change', (event) => {
      const form = control.form;
      if (!form) return;

      event.preventDefault?.();

      if (state.pending) {
        control.checked = state.requestedChecked;
        return;
      }

      const previousChecked = state.confirmedChecked;
      const requestedChecked = Boolean(control.checked);
      state.pending = true;
      state.requestedChecked = requestedChecked;
      form.setAttribute?.('aria-busy', 'true');
      form.setAttribute?.('data-category-enabled-state', 'pending');
      // In the category's card, which has room for a message the form has not.
      const status = form.closest?.('[data-category-id]')?.querySelector?.('[data-category-enabled-status]');
      tellCategoryChange(status, 'Saving category status.');

      let outcome = { state: 'refused', recovery: false, reason: '' };
      Promise.resolve().then(() => {
        if (typeof globalThis.fetch !== 'function' || typeof globalThis.FormData !== 'function'
          || typeof globalThis.URLSearchParams !== 'function') {
          throw new Error('In-place category status updates are unavailable.');
        }

        const action = form.action || form.getAttribute?.('action');
        const method = String(form.method || form.getAttribute?.('method') || 'POST').toUpperCase();
        const body = new globalThis.URLSearchParams(new globalThis.FormData(form));
        outcome = categoryChangeOutcome(null);
        return globalThis.fetch(action, {
          method,
          // Send as application/x-www-form-urlencoded (not multipart/form-data):
          // the server only parses urlencoded/JSON bodies, so a raw FormData
          // request would arrive with an empty req.body and fail CSRF (403).
          body,
          credentials: 'same-origin',
          redirect: 'follow',
        });
      }).then((response) => {
        const managed = form.closest?.(`#${PROJECT_ASSET_CATEGORY_MANAGEMENT_DIALOG_ID}`);
        outcome = categoryChangeOutcome(response, managed ? (requestedChecked ? 'category_enabled' : 'category_disabled') : null);
        if (outcome.state !== 'confirmed') throw new Error('Category status update failed.');
        state.confirmedChecked = requestedChecked;
        state.unconfirmed = false;
        state.pending = false;
        form.removeAttribute?.('aria-busy');
        form.removeAttribute?.('data-category-enabled-state');
        tellCategoryChange(status, `${requestedChecked ? 'Enabled' : 'Disabled'} status saved.`);
        if (form.closest?.(`#${PROJECT_ASSET_CATEGORY_MANAGEMENT_DIALOG_ID}`)) {
          notifyProjectAssetCategoriesChanged(form);
        }
      }).catch(() => {
        // Only a change that certainly was not saved is taken back.
        const refused = outcome.state === 'refused';
        const known = !state.unconfirmed;
        if (refused) control.checked = previousChecked;
        else state.unconfirmed = true;
        state.pending = false;
        form.removeAttribute?.('aria-busy');
        form.setAttribute?.('data-category-enabled-state', refused ? 'error' : 'unconfirmed');
        tellCategoryChange(status, categoryChangeMessage(outcome, {
          failure: 'Could not save category status.',
          restored: known ? 'The previous status was restored.' : '',
          question: 'whether the category status was saved',
          saved: 'the saved status',
        }), { failed: true });
      });
    });
  });
  return controls.length;
}

const APP_DIALOG_SELECTOR = '[data-app-dialog]';
const APP_DIALOG_TRIGGER_SELECTOR = '[data-dialog-open]';
const APP_DIALOG_INVOCATION_SELECTOR = '[data-dialog-invocation]';
const APP_DIALOG_CLOSE_SELECTOR = '[data-dialog-close]';
const APP_DIALOG_FORM_SELECTOR = '[data-dialog-form]';
const APP_DIALOG_RETURN_LOCATION_SELECTOR = '[data-dialog-return-location]';
const APP_DIALOG_SECONDARY_ACTION_SELECTOR = '[data-dialog-secondary-action]';
const APP_DIALOG_SECONDARY_ACTION_REFUSAL = 'Wait for the save to finish, then try again.';
// The Project Assets defaults form lives in the combined Filters & Defaults
// dialog (WP7), which replaced the separate project-assets-defaults-dialog.
const PROJECT_ASSETS_DEFAULTS_DIALOG_ID = 'project-assets-filter-dialog';
const ASSET_BROWSER_DEFAULT_LIVE_FORM_SELECTOR = '[data-asset-browser-default-live]';
const APP_DIALOG_FOCUSABLE_SELECTOR = 'a[href], button, input, select, textarea, summary, [tabindex]';
const PROJECT_ASSET_CATEGORY_MANAGEMENT_DIALOG_ID = 'project-asset-category-management-dialog';
const PROJECT_ASSET_CATEGORY_MANAGEMENT_BODY_SELECTOR = '.project-asset-category-management-dialog-body';
const PROJECT_ASSET_CATEGORY_MANAGEMENT_ADD_FORM_SELECTOR = '#project-category-management-add-form';
const PROJECT_ASSET_CATEGORY_MANAGEMENT_RENAME_FORM_SELECTOR = '.category-name-form';
const PROJECT_ASSET_CATEGORY_MANAGEMENT_DELETE_FORM_SELECTOR = '[data-category-management-delete-form]';
// A host marks what surrounds an open dialog once a newer server render has
// superseded it. Nothing that dialog holds may be submitted from then on, and
// no later response can lift that: only the host's replacement of it does.
export const DIALOG_HOST_STALE_ATTRIBUTE = 'data-release-detail-stale';

export function dialogHostIsStale(dialog) {
  return Boolean(dialog?.closest?.(`[${DIALOG_HOST_STALE_ATTRIBUTE}]`));
}

function appDialogSubmitLocked(state) {
  return dialogHostIsStale(state.dialog) || state.submitLocked?.() === true;
}

function appDialogDocument(scope) {
  if (!scope) return null;
  if (scope.nodeType === 9) return scope;
  return scope.ownerDocument || globalThis.document || null;
}

function appDialogFocusableAncestorHidden(element, dialog) {
  let ancestor = element?.parentElement || element?.parentNode || null;
  while (ancestor && ancestor !== dialog) {
    if (ancestor.hidden || ancestor.hasAttribute?.('hidden')) return true;
    if (ancestor.tagName === 'DETAILS' && ancestor.open !== true && element.tagName !== 'SUMMARY') return true;
    ancestor = ancestor.parentElement || ancestor.parentNode || null;
  }
  return false;
}

function appDialogFocusable(dialog) {
  return Array.from(dialog?.querySelectorAll?.(APP_DIALOG_FOCUSABLE_SELECTOR) || [])
    .filter((element) => !element.disabled
      && element.getAttribute?.('aria-hidden') !== 'true'
      && element.getAttribute?.('aria-disabled') !== 'true'
      && !element.hidden
      && !element.hasAttribute?.('hidden')
      && !element.closest?.('[inert]')
      && !appDialogFocusableAncestorHidden(element, dialog));
}

function appDialogBodyLock(state, locked) {
  const body = state.document?.body;
  if (!body?.classList) return;
  if (locked) body.classList.add('app-dialog-open');
  else if (!state.document.querySelector?.(`${APP_DIALOG_SELECTOR}[open]`)) body.classList.remove('app-dialog-open');
}

function appDialogTryFocus(document, target) {
  if (typeof target?.focus !== 'function' || !document.contains(target) || target.disabled
    || target.matches?.(':disabled')
    || target.closest?.('[hidden], [inert], [aria-hidden="true"], [aria-disabled="true"]')
    || target.getClientRects?.().length === 0) return false;

  const visibility = document.defaultView?.getComputedStyle(target).visibility;
  if (visibility === 'hidden' || visibility === 'collapse') return false;

  try {
    target.focus({ preventScroll: true });
  } catch {
    return false;
  }
  return document.activeElement === target;
}

function appDialogRestoreFocus(state) {
  const { document, dialog, focusFallbacks, focusReturnGeneration } = state;
  const opener = state.opener && state.document.contains?.(state.opener)
    ? state.opener
    : (state.openerAllowsFallback
      ? state.document.querySelector?.(`${APP_DIALOG_TRIGGER_SELECTOR}[data-dialog-open="${state.dialog.id}"]`)
      : null);
  state.opener = null;
  state.openerAllowsFallback = true;
  state.focusFallbacks = null;
  state.focusReturnGeneration = null;
  if (focusFallbacks) {
    const active = document.activeElement;
    // Native close queues its event. Keep focus if another interaction has
    // already taken it, including a newer dialog that has since closed.
    if ((focusReturnGeneration !== null && focusReturnGeneration !== appDialogOpenCount(document))
      || (active && active !== document.body && !dialog.contains?.(active))) return;

    if (opener?.tabIndex >= 0 && appDialogTryFocus(document, opener)) return;

    for (const selector of focusFallbacks) {
      let target;
      try {
        target = document.querySelector(selector);
      } catch (error) {
        if (error.name !== 'SyntaxError') throw error;
        continue;
      }
      // The page landmark is intentionally focusable outside the tab order.
      const isMainLandmark = target?.tagName === 'MAIN' && target.id === 'main-content';
      if ((target?.tabIndex >= 0 || isMainLandmark) && appDialogTryFocus(document, target)) return;
    }
    return;
  }
  opener?.focus?.({ preventScroll: true });
}

function appDialogValidatedLocalLocation(windowObject, candidate) {
  if (typeof candidate !== 'string' || !candidate.startsWith('/') || candidate.startsWith('//')) return null;
  const currentLocation = windowObject?.location;
  if (!currentLocation) return null;

  try {
    const currentUrl = new URL(
      currentLocation.href || `${currentLocation.origin || 'http://creatorcrate.local'}${currentLocation.pathname || '/'}${currentLocation.search || ''}${currentLocation.hash || ''}`,
    );
    const targetUrl = new URL(candidate, currentUrl);
    if (targetUrl.origin !== currentUrl.origin) return null;
    return `${targetUrl.pathname}${targetUrl.search}${targetUrl.hash}`;
  } catch {
    return null;
  }
}

function appDialogReturnLocation(state) {
  const control = state.dialog.querySelector?.(APP_DIALOG_RETURN_LOCATION_SELECTOR);
  const candidate = control?.value || control?.getAttribute?.('data-dialog-return-location');
  return appDialogValidatedLocalLocation(state.document?.defaultView || globalThis, candidate);
}

// Whether any registered veto (vetoAppDialogReturn) says this document must
// survive the dismissal. Asked when the navigation would happen, so no answer
// given earlier can lift a later one; a veto that throws counts as a veto.
function appDialogReturnVetoed(state) {
  for (const veto of state.returnVetoes || []) {
    try {
      if (veto()) return true;
    } catch {
      return true;
    }
  }
  return false;
}

function appDialogNavigateToReturnLocation(state, returnLocation) {
  if (!returnLocation || appDialogReturnVetoed(state)) return;
  const windowObject = state.document?.defaultView || globalThis;
  windowObject.location?.assign?.(returnLocation);
}

// Forgets a tracked press and drops the document listeners that watched for its
// end (appDialogBind), so a lifecycle ending mid-press leaves none behind.
function appDialogEndBackdropPress(state) {
  state.backdropPointer = null;
  state.stopBackdropTracking?.();
}

// A host may keep a dialog's whole draft across a close (state.retainsDraft,
// asked at each close and open): its form is neither reset nor given its saved
// values, and its onClose/onOpen hooks do not run, so the same draft, messages
// and locks come back when it reopens. Nothing else about closing changes.
// A host whose form takes part of its submission from the page at open (the
// Project Assets selection) is told of a retained open instead
// (state.onOpenRetained), so it can fill what the retained draft lacks
// without overwriting what it holds.
function appDialogRetainsDraft(state) {
  // ID-03: a creation form also keeps its draft while its operation needs the
  // user (unconfirmed, newer edits beside a created original, …).
  try {
    if (state.creation?.session.retainsDraft() === true) return true;
  } catch { /* fall through to the host's own answer */ }
  try {
    return state.retainsDraft?.() === true;
  } catch {
    return false;
  }
}

function appDialogFinishClose(state) {
  const returnLocation = state.pendingReturnLocation;
  state.pendingReturnLocation = null;
  appDialogEndBackdropPress(state);
  cleanupScrollableCategoryDialogDropdowns(state.dialog);
  const retained = appDialogRetainsDraft(state);
  if (!retained && state.form?.hasAttribute?.('data-dialog-reset-on-close')) {
    state.form.reset?.();
    const resetValues = state.form.getAttribute?.('data-dialog-reset-values');
    if (state.authoritativeBaseline) {
      // A loaded record's confirmed values (setAppDialogBaseline, then each
      // successful save) replace the page markup and its reset values.
      appDialogClearErrors(state);
      appDialogStatus(state, '');
      appDialogApplyValues(state.form, state.savedValues || {});
    } else if (resetValues) {
      const values = JSON.parse(resetValues);
      state.form.querySelectorAll?.('[name]').forEach((control) => {
        if (control.type === 'file' || control.type === 'hidden') return;
        const value = values[control.name];
        if (control.type === 'checkbox' || control.type === 'radio') {
          control.checked = (Array.isArray(value) ? value : [value]).some((item) => String(item) === control.value);
        } else if (control.tagName === 'SELECT' && control.multiple) {
          const selected = new Set((Array.isArray(value) ? value : [value]).map(String));
          Array.from(control.options).forEach((option) => { option.selected = selected.has(option.value); });
        } else {
          control.value = value == null ? '' : String(value);
        }
      });
      state.form.querySelectorAll?.(`${CC_DROPDOWN_SELECTOR}:not([hidden])`)
        .forEach(initializeCreatorCrateDropdown);
    }
    state.form.querySelectorAll?.('select').forEach(syncCreatorCrateDropdownFromNative);
  }
  if (!retained) state.onClose?.();
  state.open = false;
  appDialogBodyLock(state, false);
  appDialogRestoreFocus(state);
  appDialogNavigateToReturnLocation(state, returnLocation);
}

function appDialogCloseOpenDropdown(state) {
  const dropdown = state.dialog.querySelector?.(`${CC_DROPDOWN_SELECTOR}[open]`);
  if (!dropdown) return false;
  dropdown.open = false;
  dropdown.removeAttribute?.('open');
  updateAssetViewerFilterDisclosureState(dropdown);
  dropdown.querySelector?.('summary')?.focus?.({ preventScroll: true });
  return true;
}

function appDialogClose(state, returnLocation = null) {
  state.pendingReturnLocation = returnLocation;
  state.focusReturnGeneration = appDialogOpenCount(state.document);
  if (typeof state.dialog.close === 'function' && state.dialog.open) {
    state.dialog.close();
    return;
  }
  state.dialog.removeAttribute?.('open');
  state.dialog.open = false;
  appDialogFinishClose(state);
}

function appDialogRequestClose(state, opener = null) {
  if (state.closeRequest) return;
  // ID-03: a creation whose request is being prepared or sent keeps its
  // dialog until it settles (the form is frozen meanwhile); afterwards an
  // unresolved one may be closed and reopened with its draft and recovery.
  if (state.creation && state.submitting) return;
  if (typeof state.beforeClose !== 'function') {
    appDialogClose(state, appDialogReturnLocation(state));
    return;
  }

  const lifecycle = state.lifecycle;
  let decision;
  try {
    decision = state.beforeClose({ lifecycle, opener });
  } catch {
    return;
  }

  if (decision === true) {
    appDialogClose(state, appDialogReturnLocation(state));
    return;
  }
  if (!decision || typeof decision.then !== 'function') return;

  const request = { lifecycle };
  state.closeRequest = request;
  Promise.resolve(decision).then((allowed) => {
    if (state.closeRequest !== request) return;
    state.closeRequest = null;
    if (allowed && state.lifecycle === lifecycle && (state.open || state.dialog.open)) {
      appDialogClose(state, appDialogReturnLocation(state));
    }
  }).catch(() => {
    if (state.closeRequest === request) state.closeRequest = null;
  });
}

function appDialogValues(form) {
  const values = {};
  const controls = Array.from(form?.querySelectorAll?.('select, input, textarea') || []);
  controls.forEach((control) => {
    if (!control.name || Object.hasOwn(values, control.name)) return;
    // Repeated checkboxes (and radios) share one name; the group's value is
    // its checked members, not whichever control happens to come first.
    const group = controls.filter((candidate) => candidate.name === control.name);
    const checkboxes = group.filter((candidate) => candidate.type === 'checkbox');
    if (checkboxes.length > 0) {
      values[control.name] = checkboxes.filter((candidate) => candidate.checked)
        .map((candidate) => String(candidate.value));
      return;
    }
    const radios = group.filter((candidate) => candidate.type === 'radio');
    if (radios.length > 0) {
      values[control.name] = String(radios.find((candidate) => candidate.checked)?.value ?? '');
      return;
    }
    if (control.tagName === 'SELECT' && control.multiple) {
      values[control.name] = Array.from(control.options || [])
        .filter((option) => option.selected)
        .map((option) => String(option.value));
      return;
    }
    values[control.name] = control.value;
  });
  return values;
}

export function syncProjectAssetsSizePreferences(dialog, values) {
  const dialogId = dialog?.id || dialog?.getAttribute?.('id');
  if (dialogId !== PROJECT_ASSETS_DEFAULTS_DIALOG_ID) return;

  // An acknowledgement that needs no region reload (same view, or a Grid
  // style-only change) would otherwise leave the rendered size behind the
  // stored one, so the stored size is applied through the size controls' own
  // enhancement: it re-reads the preference and never rebinds a control.
  const document = dialog.ownerDocument;
  if (gridSizeIsValid(values?.gridSize, ASSET_GRID_SIZE_CONFIG)) {
    writeGridSize(values.gridSize, ASSET_GRID_SIZE_CONFIG.storageKey);
    if (document) enhanceAssetGridSize(document);
  }
  if (gridSizeIsValid(values?.listSize, ASSET_LIST_SIZE_CONFIG)) {
    writeGridSize(values.listSize, ASSET_LIST_SIZE_CONFIG.storageKey);
    if (document) enhanceAssetListSize(document);
  }
}

function appDialogAllowsSubmittedValue(form, name, value) {
  if (name !== 'listSize' || value !== 'default') return true;
  const dialog = form?.closest?.(APP_DIALOG_SELECTOR);
  const dialogId = dialog?.id || dialog?.getAttribute?.('id');
  return dialogId !== PROJECT_ASSETS_DEFAULTS_DIALOG_ID;
}

function appDialogApplyValues(form, values = {}) {
  form?.querySelectorAll?.('option[data-dialog-submitted-value]')
    .forEach((option) => option.remove?.());
  Object.entries(values).forEach(([name, value]) => {
    if (name === '_csrf') return;
    const choices = Array.from(form?.querySelectorAll?.(`[name="${name}"]`) || [])
      .filter((candidate) => candidate.type === 'checkbox' || candidate.type === 'radio');
    if (choices.length > 0) {
      const selected = new Set((Array.isArray(value) ? value : [value]).map((member) => String(member ?? '')));
      const dropdowns = new Set();
      choices.forEach((choice) => {
        choice.checked = selected.has(String(choice.value));
        const dropdown = choice.closest?.(CC_DROPDOWN_SELECTOR);
        if (dropdown) dropdowns.add(dropdown);
      });
      dropdowns.forEach(initializeCreatorCrateDropdown);
      return;
    }
    const control = form?.querySelector?.(`[name="${name}"]`);
    if (!control) return;
    const stringValue = String(value ?? '');
    if (control.tagName === 'SELECT' && control.multiple) {
      const selectedValues = Array.isArray(value) ? value : [value];
      const stringValues = selectedValues.map((member) => String(member ?? ''));
      if (!stringValues.every((member) => appDialogAllowsSubmittedValue(form, name, member))) return;
      const selected = new Set(stringValues);
      Array.from(control.options || []).forEach((option) => {
        option.selected = selected.has(String(option.value));
      });
      syncCreatorCrateDropdownFromNative(control);
      return;
    }
    if (!appDialogAllowsSubmittedValue(form, name, stringValue)) {
      syncCreatorCrateDropdownFromNative(control);
      return;
    }
    if (control.tagName === 'SELECT') {
      const options = Array.from(control.options || control.querySelectorAll?.('option') || []);
      if (!options.some((option) => String(option.value) === stringValue)) {
        const option = control.ownerDocument?.createElement?.('option');
        if (option) {
          option.value = stringValue;
          option.textContent = `Submitted value: ${stringValue}`;
          option.setAttribute?.('data-dialog-submitted-value', '');
          control.appendChild?.(option);
        }
      }
    }
    control.value = stringValue;
    syncCreatorCrateDropdownFromNative(control);
  });
}

// A field's error targets: its control (every member of a repeated checkbox
// or radio group), the custom dropdown summary that stands in for it, and the
// error id, which a field may name explicitly when its first control's id
// would not match the server-rendered message.
function appDialogFieldErrorTargets(field, name) {
  const controls = Array.from(field?.querySelectorAll?.('select, input:not([type="hidden"]), textarea') || []);
  const control = controls[0];
  if (!control) return { elements: [], errorId: null };
  const group = control.name ? controls.filter((candidate) => candidate.name === control.name) : [control];
  const dropdown = creatorCrateDropdownForNativeSelect(control) || control.closest?.(CC_DROPDOWN_SELECTOR);
  const summary = dropdown?.querySelector?.('summary');
  return {
    elements: summary ? [...group, summary] : group,
    errorId: field.getAttribute?.('data-dialog-error-ref') || `${control.id || `dialog-${name}`}-error`,
  };
}

// Error ids are added to and removed from aria-describedby rather than
// replacing it, so help-text references survive validation round trips.
function appDialogSetDescribedBy(element, addId, removeIds = []) {
  const tokens = String(element?.getAttribute?.('aria-describedby') || '').split(/\s+/)
    .filter((token) => token && !removeIds.includes(token));
  if (addId && !tokens.includes(addId)) tokens.push(addId);
  if (tokens.length > 0) element?.setAttribute?.('aria-describedby', tokens.join(' '));
  else element?.removeAttribute?.('aria-describedby');
}

function appDialogClearErrors(state) {
  const fields = Array.from(state.form?.querySelectorAll?.('[data-dialog-field]') || []);
  const targets = fields.map((field) => appDialogFieldErrorTargets(field, field.getAttribute?.('data-dialog-field')));
  // Server-rendered errors may reference a sibling field's message (Scheduled
  // date also points at the time error), so strip every field's error id.
  const errorIds = targets.map(({ errorId }) => errorId).filter(Boolean);
  fields.forEach((field, index) => {
    field.classList?.remove('field-error');
    // Server-rendered markup may also mark a nested control wrapper (the
    // Platforms multi-select fieldset), which would keep its invalid border.
    field.querySelectorAll?.('.field-error').forEach((element) => element.classList?.remove('field-error'));
    targets[index].elements.forEach((element) => {
      element.removeAttribute?.('aria-invalid');
      appDialogSetDescribedBy(element, null, errorIds);
    });
    field.querySelectorAll?.('.field-error-message').forEach((message) => message.remove?.());
  });
  const error = state.dialog.querySelector?.('[data-dialog-error]');
  if (error) {
    error.hidden = true;
    error.setAttribute?.('hidden', '');
  }
  const errorText = state.dialog.querySelector?.('[data-dialog-error-text]');
  if (errorText) errorText.textContent = '';
  const errorList = state.dialog.querySelector?.('[data-dialog-error-list]');
  if (errorList) errorList.textContent = '';
}

function appDialogShowErrors(state, errors = {}, message = 'Fix the highlighted fields and try again.') {
  const error = state.dialog.querySelector?.('[data-dialog-error]');
  if (error) {
    error.hidden = false;
    error.removeAttribute?.('hidden');
  }
  const errorText = state.dialog.querySelector?.('[data-dialog-error-text]');
  if (errorText) errorText.textContent = message;
  const errorList = state.dialog.querySelector?.('[data-dialog-error-list]');
  if (errorList) errorList.textContent = Object.values(errors).join(' ');

  Object.entries(errors).forEach(([name, fieldError]) => {
    const field = Array.from(state.form?.querySelectorAll?.('[data-dialog-field]') || [])
      .find((candidate) => candidate.getAttribute?.('data-dialog-field') === name);
    if (!field) return;
    field.classList?.add('field-error');
    const { elements, errorId } = appDialogFieldErrorTargets(field, name);
    if (elements.length === 0) return;
    elements.forEach((element) => {
      element.setAttribute?.('aria-invalid', 'true');
      appDialogSetDescribedBy(element, errorId);
    });
    const messageElement = elements[0].ownerDocument?.createElement?.('span');
    if (!messageElement) return;
    messageElement.className = 'field-error-message';
    messageElement.id = errorId;
    messageElement.textContent = fieldError;
    field.appendChild?.(messageElement);
  });
  state.form?.querySelector?.('[aria-invalid="true"]')?.focus?.({ preventScroll: true });
}

// ID-06.1 — the binder's error presentation for a creation form that is not
// a dialog (the standalone New Release page). `scope` answers querySelector
// for the form's error summary ([data-dialog-error], [data-dialog-error-text]);
// field errors go on the form's [data-dialog-field] fields exactly as in a
// dialog.
export function showAppDialogFormErrors(scope, form, errors = {}, message = undefined) {
  appDialogShowErrors({ dialog: scope, form }, errors, message);
}

export function clearAppDialogFormErrors(scope, form) {
  appDialogClearErrors({ dialog: scope, form });
}

function appDialogStatus(state, message, error = false) {
  const status = state.dialog.querySelector?.('[data-dialog-status]');
  if (status) status.textContent = message || '';
  if (message) state.dialog.setAttribute?.('data-dialog-state', error ? 'error' : 'pending');
  else state.dialog.removeAttribute?.('data-dialog-state');
}

function appDialogSaveErrorMessage(state) {
  return state.form?.getAttribute?.('data-dialog-error-message')
    || state.dialog.getAttribute?.('data-dialog-error-message')
    || 'Projects defaults could not be saved.';
}

function appDialogPendingMessage(state) {
  return state.form?.getAttribute?.('data-dialog-pending-message')
    || state.dialog.getAttribute?.('data-dialog-pending-message')
    || 'Saving defaults.';
}

function appDialogFailureMessage(state) {
  return state.form?.getAttribute?.('data-dialog-error-message')
    || state.dialog.getAttribute?.('data-dialog-error-message')
    || 'Could not save defaults.';
}

function appDialogNetworkFailureMessage(state) {
  return state.form?.getAttribute?.('data-dialog-network-error-message')
    || state.dialog.getAttribute?.('data-dialog-network-error-message')
    || 'Could not save defaults. Check your connection and try again.';
}

function appDialogSuccessMessage(state) {
  return state.form?.getAttribute?.('data-dialog-success-message')
    || state.dialog.getAttribute?.('data-dialog-success-message')
    || 'Projects defaults saved successfully.';
}

export function appDialogFeedback(document, message, error = false) {
  const feedback = document?.querySelector?.('[data-dialog-feedback]');
  const text = feedback?.querySelector?.('[data-dialog-feedback-text]');
  if (!feedback || !text) return;
  feedback.classList?.remove?.('notice--warning');
  feedback.classList?.toggle?.('notice--error', error);
  feedback.classList?.toggle?.('notice--success', !error);
  text.textContent = message;
  feedback.hidden = false;
  feedback.removeAttribute?.('hidden');
}

function assetBrowserDefaultRoot(form) {
  return form?.closest?.('[data-asset-browser-default]') || form;
}

function assetBrowserDefaultControl(form) {
  return form?.querySelector?.('[name="defaultCategory"]') || null;
}

function assetBrowserDefaultSetDisabled(state, disabled) {
  const control = state.control;
  if (!control) return;
  control.disabled = disabled;
  if (disabled) control.setAttribute?.('disabled', '');
  else control.removeAttribute?.('disabled');

  const dropdown = creatorCrateDropdownForNativeSelect(control);
  if (dropdown) {
    syncCreatorCrateDropdownDisabledState(dropdown);
    updateAssetViewerFilterDisclosureState(dropdown);
  }
}

function assetBrowserDefaultSyncControl(state, value) {
  state.control.value = String(value ?? '');
  syncCreatorCrateDropdownFromNative(state.control);
}

function assetBrowserDefaultClearError(state) {
  const root = assetBrowserDefaultRoot(state.form);
  const error = root?.querySelector?.('[data-asset-browser-default-error]');
  setHidden(error, true);
  const errorText = root?.querySelector?.('[data-asset-browser-default-error-text]');
  if (errorText) errorText.textContent = '';

  state.control.removeAttribute?.('aria-invalid');
  if (state.controlDescribedBy) state.control.setAttribute?.('aria-describedby', state.controlDescribedBy);
  else state.control.removeAttribute?.('aria-describedby');
  const summary = creatorCrateDropdownForNativeSelect(state.control)?.querySelector?.('summary');
  summary?.removeAttribute?.('aria-invalid');
  if (state.summaryDescribedBy) summary?.setAttribute?.('aria-describedby', state.summaryDescribedBy);
  else summary?.removeAttribute?.('aria-describedby');
}

function assetBrowserDefaultShowError(state, message) {
  const root = assetBrowserDefaultRoot(state.form);
  const error = root?.querySelector?.('[data-asset-browser-default-error]');
  const errorText = root?.querySelector?.('[data-asset-browser-default-error-text]');
  if (errorText) errorText.textContent = message;
  setHidden(error, false);

  const errorId = error?.id || 'asset-browser-default-error';
  state.control.setAttribute?.('aria-invalid', 'true');
  state.control.setAttribute?.('aria-describedby', [state.controlDescribedBy, errorId].filter(Boolean).join(' '));
  const summary = creatorCrateDropdownForNativeSelect(state.control)?.querySelector?.('summary');
  summary?.setAttribute?.('aria-invalid', 'true');
  summary?.setAttribute?.('aria-describedby', [state.summaryDescribedBy, errorId].filter(Boolean).join(' '));
}

function assetBrowserDefaultResponseMessage(payload, fallback) {
  const details = Object.values(payload?.errors || {}).filter((value) => typeof value === 'string');
  return [payload?.message, ...details].filter(Boolean).join(' ') || fallback;
}

function assetBrowserDefaultUpdatePresentation(state, payload) {
  const root = assetBrowserDefaultRoot(state.form);
  const fallback = root?.querySelector?.('[data-asset-browser-default-fallback]');
  const fallbackText = root?.querySelector?.('[data-asset-browser-default-fallback-text]');
  if (payload?.fallbackExplanation) {
    if (fallbackText) fallbackText.textContent = payload.fallbackExplanation;
    setHidden(fallback, false);
  } else if (payload?.fallbackExplanation === null) {
    if (fallbackText) fallbackText.textContent = '';
    setHidden(fallback, true);
  }
}

function appDialogBindLiveAssetBrowserDefault(state) {
  const form = state.form;
  if (!form || !form.matches?.(ASSET_BROWSER_DEFAULT_LIVE_FORM_SELECTOR)
    || isEnhancementBound(form, 'assetBrowserDefaultLiveBound')) return;

  const control = assetBrowserDefaultControl(form);
  if (!control) return;

  const dropdown = creatorCrateDropdownForNativeSelect(control);
  const summary = dropdown?.querySelector?.('summary');
  const errorId = assetBrowserDefaultRoot(form)?.querySelector?.('[data-asset-browser-default-error]')?.id || '';
  const withoutErrorId = (value) => String(value || '')
    .split(/\s+/)
    .filter((candidate) => candidate && candidate !== errorId)
    .join(' ');
  const liveState = {
    form,
    control,
    confirmedValue: String(control.value ?? ''),
    // A change that may have been saved: `confirmedValue` may be outdated.
    unconfirmed: false,
    pending: false,
    controlDescribedBy: withoutErrorId(control.getAttribute?.('aria-describedby')),
    summaryDescribedBy: withoutErrorId(summary?.getAttribute?.('aria-describedby')),
  };
  state.assetBrowserDefault = liveState;
  markEnhancementBound(form, 'assetBrowserDefaultLiveBound');

  control.addEventListener?.('change', (event) => {
    const windowObject = state.document?.defaultView || globalThis;
    if (typeof windowObject.fetch !== 'function'
      || typeof windowObject.FormData !== 'function'
      || typeof windowObject.URLSearchParams !== 'function') return;

    const requestedValue = String(control.value ?? '');
    if (liveState.pending) {
      event.preventDefault?.();
      assetBrowserDefaultSyncControl(liveState, liveState.confirmedValue);
      return;
    }
    if (!liveState.unconfirmed && requestedValue === liveState.confirmedValue) return;

    let body;
    try {
      body = new windowObject.URLSearchParams(new windowObject.FormData(form));
    } catch {
      return;
    }

    event.preventDefault?.();
    liveState.pending = true;
    assetBrowserDefaultClearError(liveState);
    form.setAttribute?.('aria-busy', 'true');
    form.setAttribute?.('data-asset-browser-default-state', 'pending');
    const root = assetBrowserDefaultRoot(form);
    const status = root?.querySelector?.('[data-asset-browser-default-status]');
    if (status) status.textContent = 'Saving asset browser default.';
    assetBrowserDefaultSetDisabled(liveState, true);

    const action = form.action || form.getAttribute?.('action');
    const method = String(form.method || form.getAttribute?.('method') || 'POST').toUpperCase();
    Promise.resolve().then(() => windowObject.fetch(action, {
      method,
      body,
      credentials: 'same-origin',
      redirect: 'follow',
      headers: { Accept: 'application/json' },
    })).then(async (response) => ({ response, payload: await appDialogPayload(response) }))
      .then(({ response, payload }) => {
        liveState.pending = false;
        assetBrowserDefaultSetDisabled(liveState, false);
        form.removeAttribute?.('aria-busy');
        if (response?.ok !== true || payload?.status !== 'success') {
          if (changeIsUnconfirmed(response, payload)) {
            assetBrowserDefaultUnconfirmed(liveState, status, payload?.message);
            return;
          }
          assetBrowserDefaultSyncControl(liveState, liveState.confirmedValue);
          const message = `${assetBrowserDefaultResponseMessage(
            payload,
            'Could not save the asset browser default.',
          )} ${liveState.unconfirmed
            ? 'Reload the categories to see the saved setting before trying again.' : 'The previous setting was restored.'}`;
          form.setAttribute?.('data-asset-browser-default-state', 'error');
          if (status) status.textContent = message;
          assetBrowserDefaultShowError(liveState, message);
          return;
        }

        liveState.unconfirmed = false;
        liveState.confirmedValue = String(payload.values?.defaultCategory ?? requestedValue);
        assetBrowserDefaultSyncControl(liveState, liveState.confirmedValue);
        assetBrowserDefaultUpdatePresentation(liveState, payload);
        assetBrowserDefaultClearError(liveState);
        form.setAttribute?.('data-asset-browser-default-state', 'saved');
        if (status) status.textContent = payload.message || 'Asset browser default saved.';
        if (state.dialog.id === PROJECT_ASSET_CATEGORY_MANAGEMENT_DIALOG_ID) {
          notifyProjectAssetCategoriesChanged(state.dialog);
        }
      })
      .catch(() => {
        liveState.pending = false;
        assetBrowserDefaultSetDisabled(liveState, false);
        form.removeAttribute?.('aria-busy');
        assetBrowserDefaultUnconfirmed(liveState, status);
      });
  });
}

// The control keeps showing what was asked for: which value is saved is not known.
function assetBrowserDefaultUnconfirmed(state, status, told = '') {
  const message = told
    || 'Could not confirm whether the asset browser default was saved. Reload the categories to see the saved setting before trying again.';
  state.unconfirmed = true;
  state.form.setAttribute?.('data-asset-browser-default-state', 'unconfirmed');
  if (status) status.textContent = message;
  assetBrowserDefaultShowError(state, message);
}

// Whether a change that was not answered as saved may have been all the same:
// the server says so by the outcome it tells (`native`), or failed without
// telling anything.
function changeIsUnconfirmed(response, payload) {
  const outcome = payload?.native?.outcome;
  if (outcome) return !['refused', 'failed', 'stopped'].includes(outcome);
  return !payload?.message && !(response?.status >= 400 && response.status < 500);
}

async function appDialogPayload(response) {
  if (typeof response?.json === 'function') {
    try { return await response.json(); } catch {}
  }
  return {};
}

const CATEGORY_MANAGEMENT_UNCONFIRMED = Object.freeze({
  add: 'the category was added',
  rename: 'the category name was saved',
  delete: 'the category was deleted',
});

function categoryManagementUnconfirmed(kind) {
  return `Could not confirm whether ${CATEGORY_MANAGEMENT_UNCONFIRMED[kind] || 'the category was updated'}. Reload the categories to see their saved state before trying again.`;
}

function categoryManagementMutationVerb(kind) {
  return {
    add: 'add the category',
    rename: 'save the category name',
    delete: 'delete the category',
  }[kind] || 'update the category';
}

// `failure` is 'error', 'unconfirmed' or null. It is shown, unless the server's
// own markup already shows it (`shown`): then it is only announced.
function categoryManagementSetStatus(state, message, failure = null, { shown = false } = {}) {
  const status = state.dialog.querySelector?.('[data-category-management-status]');
  tellCategoryChange(status, message || '', { failed: Boolean(failure) && !shown });
  if (failure && shown) {
    status?.setAttribute?.('role', 'alert');
    status?.setAttribute?.('aria-live', 'assertive');
  }
  if (message) state.dialog.setAttribute?.('data-category-management-state', failure || 'pending');
  else state.dialog.removeAttribute?.('data-category-management-state');
}

// The replaced body keeps its scroll position, which may be far below the
// notice at its top that tells why nothing was saved.
function categoryManagementRevealNotice(body) {
  Array.from(body?.children || []).find((child) => child.classList?.contains('notice'))
    ?.scrollIntoView?.({ block: 'nearest' });
}

function categoryManagementFocus(state, focusId, error = false) {
  const dialog = state.dialog;
  const invalid = error ? dialog.querySelector?.('[aria-invalid="true"]') : null;
  const preferred = focusId && state.document?.getElementById?.(focusId);
  const fallback = dialog.querySelector?.('[data-category-reorder-handle]')
    || dialog.querySelector?.('#add-displayName')
    || dialog.querySelector?.('[data-category-management-status]');
  const target = invalid && dialog.contains?.(invalid)
    ? invalid
    : preferred && dialog.contains?.(preferred)
      ? preferred
      : fallback;
  target?.focus?.({ preventScroll: true });
}

// ID-07-F1a (F2): the live Add form whose draft still belongs to an
// unresolved keyed submission (busy, unresolved or otherwise retained by its
// session). A body replaced for another reason (a rename, a delete, their
// refusals) carries this exact element, with its values, host, baseline and
// recovery panel, into the replacement instead of the fresh empty Add form.
// Memory only: nothing of the draft is stored.
function categoryManagementHeldAddForm(currentBody) {
  const form = currentBody?.querySelector?.(PROJECT_ASSET_CATEGORY_MANAGEMENT_ADD_FORM_SELECTOR);
  const session = form?.__creatorCrateDisabledCategoryCreation?.session;
  if (!session) return null;
  try {
    return session.busy() || session.retainsDraft() ? form : null;
  } catch {
    return form;
  }
}

function categoryManagementReplaceBody(state, html, { keepHeldAdd = false } = {}) {
  if (typeof html !== 'string') throw new Error('Category management response did not include markup.');

  const currentBody = state.dialog.querySelector?.(PROJECT_ASSET_CATEGORY_MANAGEMENT_BODY_SELECTOR);
  const windowObject = state.document?.defaultView || globalThis;
  if (!currentBody || typeof windowObject.DOMParser !== 'function') {
    throw new Error('Category management markup could not be applied.');
  }

  const parsed = new windowObject.DOMParser().parseFromString(html, 'text/html');
  const nextBody = parsed.querySelector?.(PROJECT_ASSET_CATEGORY_MANAGEMENT_BODY_SELECTOR);
  if (!nextBody) throw new Error('Category management response did not contain its dialog body.');

  const scrollTop = Number(currentBody.scrollTop) || 0;
  const heldAdd = keepHeldAdd ? categoryManagementHeldAddForm(currentBody) : null;
  const freshAdd = heldAdd ? nextBody.querySelector?.(PROJECT_ASSET_CATEGORY_MANAGEMENT_ADD_FORM_SELECTOR) : null;
  cleanupScrollableCategoryDialogDropdowns(state.dialog);
  if (heldAdd && freshAdd) freshAdd.replaceWith?.(heldAdd);
  currentBody.replaceWith?.(nextBody);
  nextBody.scrollTop = scrollTop;

  // The default form is part of the replaced server-rendered state. Rebind it
  // before the category-specific controls so its custom dropdown remains live.
  state.form = state.dialog.querySelector?.(APP_DIALOG_FORM_SELECTOR) || null;
  enhanceDropdowns(state.dialog);
  appDialogBindLiveAssetBrowserDefault(state);
  enhanceAutoSubmit(nextBody);
  enhanceCategoryReorder(nextBody);
  enhanceAppConfirmationControls(nextBody);
  enhanceProjectAssetCategoryManagement(state.dialog);
  return nextBody;
}

function categoryManagementSetPending(form, pending) {
  if (!form) return;
  if (pending) {
    form.setAttribute?.('aria-busy', 'true');
    form.setAttribute?.('data-category-management-state', 'pending');
  } else {
    form.removeAttribute?.('aria-busy');
    form.removeAttribute?.('data-category-management-state');
  }
  form.querySelectorAll?.('button[type="submit"], input[type="submit"]').forEach((control) => {
    control.disabled = pending;
    if (pending) control.setAttribute?.('disabled', '');
    else control.removeAttribute?.('disabled');
  });
}

function submitCategoryManagementMutation(state, form, kind, event) {
  const windowObject = state.document?.defaultView || globalThis;
  if (typeof windowObject.fetch !== 'function'
    || typeof windowObject.FormData !== 'function'
    || typeof windowObject.URLSearchParams !== 'function'
    || typeof windowObject.DOMParser !== 'function') {
    return; // Leave the traditional POST fallback intact.
  }

  if (state.categoryManagementSubmitting) {
    event.preventDefault?.();
    return;
  }

  let body;
  try {
    body = new windowObject.URLSearchParams(new windowObject.FormData(form));
  } catch {
    return; // A native submit is safer than sending a partial payload.
  }

  event.preventDefault?.();
  state.categoryManagementSubmitting = true;
  const submitter = event.submitter;
  categoryManagementSetPending(form, true);
  categoryManagementSetStatus(state, `Saving ${kind === 'add' ? 'new category' : `category ${kind}`}.`);

  const action = form.action || form.getAttribute?.('action');
  const method = String(form.method || form.getAttribute?.('method') || 'POST').toUpperCase();
  let request;
  try {
    request = windowObject.fetch(action, {
      method,
      body,
      credentials: 'same-origin',
      redirect: 'follow',
      headers: { Accept: 'application/json' },
    });
  } catch (error) {
    request = Promise.reject(error);
  }

  Promise.resolve(request)
    .then(async (response) => ({ response, payload: await appDialogPayload(response) }))
    .then(({ response, payload }) => {
      state.categoryManagementSubmitting = false;
      categoryManagementSetPending(form, false);

      const successful = response?.ok === true && payload?.status === 'success';
      if (!successful) {
        const failure = changeIsUnconfirmed(response, payload) ? 'unconfirmed' : 'error';
        let shown = false;
        if (typeof payload?.html === 'string') {
          try {
            categoryManagementRevealNotice(categoryManagementReplaceBody(state, payload.html, { keepHeldAdd: true }));
            shown = true;
          } catch {
            // Keep the existing controls available when a malformed fragment
            // cannot be applied; the server mutation still remains authoritative.
          }
        }
        const message = payload?.message || (failure === 'unconfirmed'
          ? categoryManagementUnconfirmed(kind) : `Could not ${categoryManagementMutationVerb(kind)}.`);
        if (!shown) form.setAttribute?.('data-category-management-state', failure);
        categoryManagementSetStatus(state, message, failure, { shown });
        categoryManagementFocus(state, payload?.focus, true);
        return;
      }

      notifyProjectAssetCategoriesChanged(state.dialog);
      try {
        categoryManagementReplaceBody(state, payload.html, { keepHeldAdd: true });
      } catch {
        categoryManagementSetStatus(
          state,
          `${payload.message || 'Category updated.'} Refresh the page to verify the current category state.`,
          'error',
        );
        categoryManagementFocus(state, null, true);
        return;
      }
      categoryManagementSetStatus(state, payload.message || 'Category updated.');
      categoryManagementFocus(state, payload.focus, false);
    })
    .catch(() => {
      state.categoryManagementSubmitting = false;
      categoryManagementSetPending(form, false);
      form.setAttribute?.('data-category-management-state', 'unconfirmed');
      categoryManagementSetStatus(state, categoryManagementUnconfirmed(kind), 'unconfirmed');
      categoryManagementFocus(state, submitter?.id, true);
    });
}

// ── ID-07.2c: keyed disabled-category Add ────────────────────────────────
//
// The Manage Categories Add form opts in with
// `data-disabled-category-creation-operation`, `-scope` and `-session`. While
// its Enabled switch is off, Add goes through the shared creation controller
// (creation-operation.js): ticket first, then the exact captured submission
// with `Idempotency-Key`; an uncertain outcome (lost response, 5xx, network
// failure) stays on the recovery panel (Check / Retry / Cancel) with the
// draft intact; a confirmed creation (first delivery or replay) refreshes the
// dialog body as the unkeyed enhanced success does; a genuine refusal (a slug
// already in use) shows the server-rendered field messages with the draft
// kept. With the switch on, Add is the existing unkeyed submission unchanged
// (an enabled category creates its directory), except that it is held back
// while an earlier keyed Add here is still unresolved, or until it is known
// that none is.
const DISABLED_CATEGORY_CREATION_UNRESOLVED = 'An earlier submission here is not resolved yet and may still add a category, so nothing new was sent. Your draft is still here; review the earlier submission first.';
// Nothing earlier is known to be unresolved in these two; it is not known that nothing is.
const CATEGORY_ADD_UNCHECKED = Object.freeze({
  [CREATION_DISCOVERY_STATES.PENDING]: 'Earlier submissions here are still being checked, so nothing was sent. Your draft is still here; try again in a moment.',
  [CREATION_DISCOVERY_STATES.UNAVAILABLE]: 'Earlier submissions here could not be checked, so nothing was sent. Your draft is still here; check for earlier submissions first.',
});
const DISABLED_CATEGORY_CREATION_UNDISPATCHED = Object.freeze({
  noTransport: 'This browser cannot send the submission from here. Nothing was sent; your draft is still here.',
  serializeFailed: 'The submission could not be prepared. Nothing was sent; your draft is still here.',
  issueFailed: 'The submission could not be started. Nothing was sent; your draft is still here.',
  issuanceUnresolved: DISABLED_CATEGORY_CREATION_UNRESOLVED,
});

// ID-07-F1a (F1): the form that sent a session's latest keyed submission (or
// ran its latest recovery action). A confirmed creation swaps in a fresh body
// whose new Add form binds a new host synchronously inside onCreated, so
// whether the submitted draft was retired is a question about that form, not
// about the host attached by then (the Project option Add rule).
const disabledCategorySubmittedForms = new WeakMap();

function categoryAddEnabled(form) {
  const control = form.querySelector?.('input[type="checkbox"][name="enabled"]');
  // Without the switch the form's default applies (enabled).
  return control ? control.checked === true : true;
}

function categoryManagementDisabledCreationPanel(form) {
  const existing = form.querySelector?.('[data-creation-recovery]');
  if (existing) return existing;
  const panel = form.ownerDocument.createElement('div');
  panel.setAttribute('data-creation-recovery', '');
  panel.setAttribute('role', 'status');
  panel.setAttribute('aria-live', 'polite');
  panel.setAttribute('hidden', '');
  panel.className = 'creation-recovery-panel';
  form.append(panel);
  return panel;
}

// The dialog body as the page renders it now (the native success target),
// for a confirmed creation whose answer carried no body (a status check).
async function categoryManagementFetchBody(state, form) {
  const windowObject = state.document?.defaultView || globalThis;
  const returnTo = form.querySelector?.('input[name="returnTo"]')?.value || windowObject.location.href;
  const url = new windowObject.URL(returnTo, windowObject.location.href);
  url.searchParams.set('manage_categories', '1');
  const response = await windowObject.fetch(url.toString(), {
    method: 'GET', credentials: 'same-origin', headers: { Accept: 'text/html' },
  });
  if (!response?.ok) throw new Error('Category management could not be refreshed.');
  return categoryManagementReplaceBody(state, await response.text());
}

function bindDisabledCategoryCreation(state, form) {
  if (!form) return;
  const operationType = form.getAttribute?.('data-disabled-category-creation-operation');
  const scope = form.getAttribute?.('data-disabled-category-creation-scope');
  const sessionKey = form.getAttribute?.('data-disabled-category-creation-session');
  const windowObject = state.document?.defaultView || globalThis;
  if (!operationType || !scope || !sessionKey || typeof windowObject.fetch !== 'function'
    || typeof windowObject.FormData !== 'function') return;
  let session;
  try {
    session = creationOperationRegistry(windowObject).session(sessionKey, { operationType, scope });
  } catch {
    return;
  }
  const panel = categoryManagementDisabledCreationPanel(form);
  const serialize = () => captureFormIntent(form, { FormData: windowObject.FormData, encoding: 'urlencoded' });
  // The form as the dialog rendered it, so a recovered operation whose
  // original values are gone can tell newer edits from an untouched form.
  let baseline = null;
  try { baseline = serialize(); } catch { baseline = null; }
  const draftDirty = () => {
    try { return !creationIntentsEqual(baseline, serialize()); } catch { return true; }
  };
  const replaceOrRefresh = async (payload) => {
    if (typeof payload?.html === 'string') return categoryManagementReplaceBody(state, payload.html);
    return categoryManagementFetchBody(state, form);
  };
  const host = {
    serialize,
    // ID-07-F1a (F2): after a page reload, earlier unresolved submissions of
    // this session are found again (server listing plus stored operation
    // ids, never draft contents) and offered for Check / Cancel.
    requiresDiscovery: form.hasAttribute?.('data-creation-discover') === true,
    draftDirty,
    csrfToken: () => form.querySelector?.('[name="_csrf"]')?.value || '',
    // Called only while the form still holds exactly the submitted values:
    // the dialog body is refreshed the way the unkeyed success always was.
    onCreated: async (payload) => {
      notifyProjectAssetCategoriesChanged(state.dialog);
      try {
        await replaceOrRefresh(payload);
      } catch {
        return { refreshed: false };
      }
      categoryManagementSetStatus(state, payload?.message || 'Category added.');
      categoryManagementFocus(state, payload?.focus || 'add-displayName', false);
      return { refreshed: true };
    },
    // The submitted draft is gone once the body was replaced by a fresh one.
    formRetired: () => (disabledCategorySubmittedForms.get(session) || form).isConnected === false,
    // A newer draft is never thrown away by a refresh.
    refresh: async () => {
      if (draftDirty()) return { refreshed: false };
      notifyProjectAssetCategoriesChanged(state.dialog);
      try {
        await categoryManagementFetchBody(state, form);
      } catch {
        return { refreshed: false };
      }
      return { refreshed: true };
    },
    reviewChanges: null,
    allowCreateAnother: false,
    resetDraft: () => {
      form.reset?.();
      categoryManagementSetStatus(state, '');
    },
    onRejected: (outcome, payload) => {
      let shown = false;
      if (typeof payload?.html === 'string') {
        try {
          categoryManagementRevealNotice(categoryManagementReplaceBody(state, payload.html));
          shown = true;
        } catch { /* keep the current controls */ }
      }
      categoryManagementSetStatus(state, payload?.message || outcome?.message || 'Could not add the category.', 'error', { shown });
      categoryManagementFocus(state, payload?.focus, true);
    },
    onUnresolved: () => categoryManagementSetStatus(state, ''),
    onUndispatched: (reason) => categoryManagementSetStatus(
      state,
      DISABLED_CATEGORY_CREATION_UNDISPATCHED[reason] || DISABLED_CATEGORY_CREATION_UNDISPATCHED.issueFailed,
      'error',
    ),
    render: (view) => renderCreationRecovery(panel, view, (id) => {
      disabledCategorySubmittedForms.set(session, form);
      return runCreationAction(session, id);
    }),
  };
  session.attach(host);
  const rerender = () => { if (session.current) host.render(session.view()); };
  form.addEventListener?.('input', rerender);
  form.addEventListener?.('change', rerender);
  form.__creatorCrateDisabledCategoryCreation = { session };
  if (host.requiresDiscovery) session.discover().catch(() => {});
}

async function submitDisabledCategoryCreation(state, form, session) {
  if (state.categoryManagementSubmitting) return;
  state.categoryManagementSubmitting = true;
  categoryManagementSetPending(form, true);
  categoryManagementSetStatus(state, 'Saving new category.');
  try {
    // session.submit() captures the intent synchronously, before any await.
    disabledCategorySubmittedForms.set(session, form);
    await session.submit();
  } catch {
    categoryManagementSetStatus(state, DISABLED_CATEGORY_CREATION_UNDISPATCHED.issueFailed, 'error');
  } finally {
    state.categoryManagementSubmitting = false;
    categoryManagementSetPending(form, false);
    if (state.dialog.querySelector?.('[data-category-management-status]')?.textContent === 'Saving new category.') {
      categoryManagementSetStatus(state, '');
    }
  }
}

// true when the Add submission was handled here (keyed, or held back). A
// disabled Add is never sent unkeyed (the server answers it 428): without a
// bound session it sends nothing and keeps the draft.
function interceptCategoryAdd(state, form, event) {
  const session = form.__creatorCrateDisabledCategoryCreation?.session;
  if (!session) {
    if (categoryAddEnabled(form)) return false;
    event.preventDefault?.();
    categoryManagementSetStatus(state, DISABLED_CATEGORY_CREATION_UNDISPATCHED.noTransport, 'error');
    return true;
  }
  if (!categoryAddEnabled(form)) {
    event.preventDefault?.();
    submitDisabledCategoryCreation(state, form, session);
    return true;
  }
  let allowed = false;
  let held = DISABLED_CATEGORY_CREATION_UNRESOLVED;
  try {
    allowed = session.nativeFallbackAllowed();
    if (!session.busy() && !session.unresolved()) held = CATEGORY_ADD_UNCHECKED[session.discoveryState()] || held;
  } catch { /* held back as unresolved */ }
  if (!allowed) {
    event.preventDefault?.();
    categoryManagementSetStatus(state, held, 'error');
    return true;
  }
  return false;
}

function bindCategoryManagementMutationForm(state, form, kind) {
  if (!form || isEnhancementBound(form, 'categoryManagementMutationBound')) return;
  markEnhancementBound(form, 'categoryManagementMutationBound');
  form.addEventListener?.('submit', (event) => {
    if (kind === 'add' && interceptCategoryAdd(state, form, event)) return;
    submitCategoryManagementMutation(state, form, kind, event);
  });
}

export function enhanceProjectAssetCategoryManagement(scope = globalThis.document) {
  const document = appDialogDocument(scope);
  if (!document || typeof document.querySelectorAll !== 'function') return 0;

  const dialogs = Array.from(document.querySelectorAll(APP_DIALOG_SELECTOR))
    .filter((dialog) => (dialog.id || dialog.getAttribute?.('id')) === PROJECT_ASSET_CATEGORY_MANAGEMENT_DIALOG_ID);
  dialogs.forEach((dialog) => {
    const state = dialog.__creatorCrateAppDialogState;
    const body = dialog.querySelector?.(PROJECT_ASSET_CATEGORY_MANAGEMENT_BODY_SELECTOR);
    if (!state || !body) return;

    const addForm = body.querySelector?.(PROJECT_ASSET_CATEGORY_MANAGEMENT_ADD_FORM_SELECTOR);
    enhanceCategorySlugAutofill(body);
    if (addForm && !isEnhancementBound(addForm, 'disabledCategoryCreationBound')) {
      markEnhancementBound(addForm, 'disabledCategoryCreationBound');
      bindDisabledCategoryCreation(state, addForm);
    }
    bindCategoryManagementMutationForm(state, addForm, 'add');
    body.querySelectorAll?.(PROJECT_ASSET_CATEGORY_MANAGEMENT_RENAME_FORM_SELECTOR)
      .forEach((form) => bindCategoryManagementMutationForm(state, form, 'rename'));
    body.querySelectorAll?.(PROJECT_ASSET_CATEGORY_MANAGEMENT_DELETE_FORM_SELECTOR)
      .forEach((form) => bindCategoryManagementMutationForm(state, form, 'delete'));
  });
  return dialogs.length;
}

// Submit controls may sit outside the form (a dialog footer button associated
// through its form attribute); all of them stay disabled while a save is
// pending, and each returns to its own prior disabled state afterwards, unless
// submitting was locked in the meantime.
function appDialogDisableSubmitControls(state) {
  const form = state.form;
  const formId = form?.id || form?.getAttribute?.('id');
  const controls = Array.from(state.dialog.querySelectorAll?.('[data-dialog-submit]') || [])
    .filter((control) => control.form === form
      || (formId && control.getAttribute?.('form') === formId)
      || form?.contains?.(control));
  const previous = controls.map((control) => Boolean(control.disabled));
  controls.forEach((control) => {
    control.disabled = true;
    control.setAttribute?.('disabled', '');
  });
  return () => {
    const locked = appDialogSubmitLocked(state);
    controls.forEach((control, index) => {
      control.disabled = previous[index] || locked;
      if (!control.disabled) control.removeAttribute?.('disabled');
    });
  };
}

// Nothing in the form may change while its save is pending: the request already
// holds the values, and a success resets the form, which would drop later edits.
// Inert blocks the pointer, keyboard, editor and file picker alike, and leaves
// every value in place for a refused save. The form's own status live region and
// close controls are left out, so they stay announced and dismissal keeps its guards.
function appDialogFreezeForm(state) {
  return appDialogFreezeWithin(state, state.form);
}

// The whole dialog, for a deletion or a move: it reaches past the form to the draft
// and actions beside it. Its status and the action's own message stay available.
export function freezeAppDialog(state) {
  return appDialogFreezeWithin(state, state.dialog);
}

function appDialogFreezeWithin(state, root) {
  const { dialog, document } = state;
  const focused = document?.activeElement;
  const exempt = Array.from(dialog.querySelectorAll?.(
    `[data-dialog-status], [data-book-edit-save-status], [data-dialog-delete-error], [data-dialog-move-notice], ${APP_DIALOG_CLOSE_SELECTOR}`,
  ) || []);
  const inertTargets = (element) => (exempt.some((control) => element.contains?.(control))
    ? Array.from(element.children || []).filter((child) => !exempt.includes(child)).flatMap(inertTargets)
    : [element]);
  // The form itself stays hit-testable, so a click on a frozen field never
  // falls through to the dialog and reads as a click on the backdrop.
  const targets = Array.from(root?.children || []).filter((child) => !exempt.includes(child)).flatMap(inertTargets);
  targets.forEach((target) => target.setAttribute?.('inert', ''));
  // Focus stays on the dialog: from the body, Escape would skip the dialog's
  // key guard, and a repeated one closes a modal natively, save or no save.
  const holdFocus = !focused || focused === document?.body || focused.disabled
    || targets.some((target) => target.contains?.(focused));
  if (holdFocus) {
    dialog.setAttribute?.('tabindex', '-1');
    dialog.focus?.({ preventScroll: true });
  }
  return () => {
    targets.forEach((target) => target.removeAttribute?.('inert'));
    if (!holdFocus) return;
    const heldFocus = document?.activeElement === dialog;
    dialog.removeAttribute?.('tabindex');
    if (heldFocus) focused?.focus?.({ preventScroll: true });
  };
}

function appDialogBindForm(state) {
  const form = state.form;
  if (!form || form.getAttribute?.('data-dialog-async') === 'false'
    || isEnhancementBound(form, 'appDialogFormBound')) return;
  markEnhancementBound(form, 'appDialogFormBound');
  state.savedValues = appDialogValues(form);

  form.addEventListener?.('submit', (event) => {
    const submitter = event.submitter;
    if (submitter?.matches?.(APP_DIALOG_CLOSE_SELECTOR) || submitter?.getAttribute?.('formmethod') === 'dialog') {
      event.preventDefault?.();
      appDialogClose(state);
      return;
    }

    const windowObject = state.document?.defaultView || globalThis;
    if (typeof windowObject.fetch !== 'function'
      || typeof windowObject.FormData !== 'function'
      || typeof windowObject.URLSearchParams !== 'function') {
      // The native submission goes ahead, unless a host whose fields it cannot
      // send faithfully refuses it (WP02-F3: notes-editor.js
      // refusesNativeSubmission). A refusal sends nothing and changes nothing
      // but the dialog's error, which says why. A submission already canceled
      // is left to whoever canceled it.
      if (event.defaultPrevented) return;
      // ID-Notes-F1 (N-F2): an opted-in creation form is never sent unkeyed
      // while its session holds an operation that may still complete, or
      // before its required discovery has shown none (appDialogCreationNativeRefusal).
      const refusal = state.refusesNativeSubmit?.(event) || appDialogCreationNativeRefusal(state);
      if (typeof refusal === 'string' && refusal) {
        event.preventDefault?.();
        appDialogShowErrors(state, {}, refusal);
        appDialogStatus(state, refusal, true);
      }
      return;
    }

    event.preventDefault?.();
    if (state.submitting || appDialogSubmitLocked(state)) return;
    if (state.creation) {
      // ID-07.1a: a host may send one submission outside the controller
      // (state.creationBypass: the New Book cover upload, which is not a durable
      // creation). It is sent only while the session shows that no earlier
      // submission here may still complete; otherwise nothing is sent.
      if (state.creationBypass?.() !== true) {
        appDialogSubmitCreation(state);
        return;
      }
      const refusal = appDialogCreationBypassRefusal(state);
      if (refusal) {
        appDialogShowErrors(state, {}, refusal);
        appDialogStatus(state, refusal, true);
        return;
      }
    } else if (appDialogCreationKeyRequired(state)) {
      appDialogShowErrors(state, {}, APP_DIALOG_CREATION_KEY_REQUIRED_REFUSED);
      appDialogStatus(state, APP_DIALOG_CREATION_KEY_REQUIRED_REFUSED, true);
      return;
    }
    // Serialized here, before the form freezes, so the request holds exactly what
    // the user sees; a serialization failure settles as a failed save below.
    const requestBody = new Promise((resolve) => {
      // A form that declares multipart carries files, which URL encoding would lose.
      const formData = new windowObject.FormData(form);
      // A host may shape this request's own entries (and only these).
      state.prepareRequestData?.(formData);
      resolve(form.enctype === 'multipart/form-data' ? formData : new windowObject.URLSearchParams(formData));
    });
    state.submitting = true;
    appDialogClearErrors(state);
    appDialogStatus(state, appDialogPendingMessage(state));
    form.setAttribute?.('aria-busy', 'true');
    const restoreSubmitControls = appDialogDisableSubmitControls(state);
    const restoreFrozenForm = appDialogFreezeForm(state);
    const settle = () => {
      state.submitting = false;
      form.removeAttribute?.('aria-busy');
      restoreSubmitControls();
      restoreFrozenForm();
    };
    const action = form.action || form.getAttribute?.('action');
    const method = String(form.method || form.getAttribute?.('method') || 'POST').toUpperCase();

    // WP02-F2 (C): whether the request was issued. A body that could not be built
    // or serialized, or a fetch that threw before returning, sent nothing; a host
    // may say so (onUndispatchedSubmit) rather than report an unknown outcome.
    // Once fetch has returned, any later failure may follow a committed write.
    let dispatched = false;
    requestBody.then((body) => {
      const request = windowObject.fetch(action, {
        method,
        body,
        credentials: 'same-origin',
        redirect: 'follow',
        headers: { Accept: 'application/json' },
      });
      dispatched = true;
      state.onRequestDispatched?.();
      return request;
    }).then(async (response) => ({ response, payload: await appDialogPayload(response) }))
      .then(({ response, payload }) => {
        settle();
        if (response?.ok === false || payload?.status !== 'success') {
          if (!state.preserveValuesOnError) {
            appDialogApplyValues(form, payload?.values || appDialogValues(form));
          }
          appDialogShowErrors(state, payload?.errors || {}, payload?.message || appDialogSaveErrorMessage(state));
          appDialogStatus(state, payload?.message || appDialogFailureMessage(state), true);
          // Hosts may explain a refused save further; the draft stays as kept above.
          state.onFailedSubmit?.(payload, response);
          return;
        }
        // A successful-submit hook that begins navigation owns the terminal lifecycle.
        if (state.onSuccessfulSubmit?.(payload, response) === true) return;
        state.savedValues = payload?.values || appDialogValues(form);
        syncProjectAssetsSizePreferences(state.dialog, state.savedValues);
        appDialogStatus(state, '');
        appDialogFeedback(state.document, payload?.message || appDialogSuccessMessage(state));
        appDialogClose(state);
      })
      .catch(() => {
        settle();
        appDialogShowErrors(state, {}, `${appDialogSaveErrorMessage(state)} Your selections were kept.`);
        appDialogStatus(state, appDialogNetworkFailureMessage(state), true);
        // The outcome is unknown; a host whose request may have committed reports that.
        // One never issued is no unknown outcome, for a host that tells them apart.
        if (!dispatched && typeof state.onUndispatchedSubmit === 'function') state.onUndispatchedSubmit();
        else state.onUnconfirmedSubmit?.();
      });
  });
}

// ── ID-03: opt-in idempotent creation forms ─────────────────────────────
//
// A dialog form opts in with `data-creation-operation="<type>"` and
// `data-creation-scope="<scope>"` (optionally `data-creation-session`, the
// session key, default `dialog:<dialog id>`, and `data-creation-discover` to
// look for earlier unresolved submissions on load). Its submit then goes
// through the shared creation controller (creation-operation.js): ticket
// first, then the exact captured request with `Idempotency-Key`, and the
// shared recovery panel for unconfirmed outcomes. Every other dialog keeps
// the binder's ordinary submission. Pending-submit protection, the freeze,
// submitter handling, prepareRequestData, native refusal and the success and
// failure hooks keep their meaning; creation adds hooks a host may set:
//   onCreationRefresh({ op, result }) → host refresh after a created original
//     whose newer edits are kept, and the Refresh retry (resolve
//     { refreshed: false } to report a failed refresh)
//   onCreationReview({ op, result })  → Review changes (newer edits)
//   onCreationDiscard()               → after the binder restores the baseline
//   onCreationRetire()                → WP04A-F5: after a completed creation,
//     replace a draft the form was rendered with by its fresh defaults
//     (true when retired; otherwise the controller keeps the form guarded)
//   creationAllowsAnother             → offer an explicit Create another
// The operation itself lives in the window's creation registry, outside this
// dialog's DOM: a replaced dialog that binds the same session key shows it.
function appDialogCreationPanel(state) {
  const existing = state.dialog.querySelector?.('[data-creation-recovery]');
  if (existing) return existing;
  const document = state.document;
  if (typeof document?.createElement !== 'function') return null;
  const panel = document.createElement('div');
  panel.setAttribute('data-creation-recovery', '');
  panel.setAttribute('role', 'status');
  panel.setAttribute('aria-live', 'polite');
  panel.setAttribute('hidden', '');
  panel.className = 'creation-recovery-panel';
  const status = state.dialog.querySelector?.('[data-dialog-status]');
  const footer = state.dialog.querySelector?.('.app-dialog-footer');
  if (status?.parentNode && !state.form?.contains?.(status)) status.parentNode.insertBefore(panel, status);
  else if (footer?.parentNode) footer.parentNode.insertBefore(panel, footer);
  else state.dialog.querySelector?.('.app-dialog-card')?.append?.(panel);
  return panel;
}

async function appDialogCreationSucceeded(state, payload, response, context, retire = () => {}) {
  const form = state.form;
  if (state.onSuccessfulSubmit?.(payload, response) !== true) {
    // A creation form's baseline stays its blank defaults: the next open is a
    // new intentional creation, not the record just created (unless the
    // server supplies the next baseline).
    if (payload?.values) state.savedValues = payload.values;
    syncProjectAssetsSizePreferences(state.dialog, state.savedValues);
    appDialogStatus(state, '');
    appDialogFeedback(state.document, form?.getAttribute?.('data-dialog-success-message') || payload?.message || appDialogSuccessMessage(state));
    appDialogClose(state);
  }
  // WP04A-F5: the completed form is retired before the host's refresh (which
  // may leave the page, keeping this document for Back): a form rendered
  // holding a draft no longer restores it on any later open, reset or
  // restored document.
  retire();
  // The creation is confirmed whatever happens next; only the host's read of
  // it can fail, and only that is retried.
  if (!state.onCreationRefresh) return { refreshed: true };
  try {
    const refreshed = await state.onCreationRefresh({ ...context, result: payload?.creation?.result ?? null });
    return refreshed?.refreshed === false ? { refreshed: false } : { refreshed: true };
  } catch {
    return { refreshed: false };
  }
}

// While its dialog is closed, a session that still needs the user (an
// unconfirmed original, a failed refresh, an earlier submission recovered
// after a reload) is announced beside the page feedback, with a control
// that reopens the dialog. Nothing is shown otherwise.
function appDialogCreationHint(state) {
  const { document, dialog } = state;
  let hint = document.querySelector?.(`[data-creation-hint="${dialog.id}"]`);
  if (hint || typeof document?.createElement !== 'function') return hint;
  hint = document.createElement('div');
  hint.setAttribute('data-creation-hint', dialog.id);
  hint.setAttribute('role', 'status');
  hint.setAttribute('hidden', '');
  const feedback = document.querySelector?.('[data-dialog-feedback]');
  if (feedback?.parentNode) feedback.parentNode.insertBefore(hint, feedback.nextSibling);
  else (document.querySelector?.('main') || document.body)?.prepend?.(hint);
  return hint;
}

function appDialogRenderCreationHint(state, view) {
  const hint = appDialogCreationHint(state);
  if (!hint) return;
  // ID-Notes-F1: a view about no operation (discovery) is the dialog's alone.
  const show = view.visible && view.hint !== false && !state.dialog.open;
  hint.replaceChildren();
  if (!show) {
    hint.setAttribute('hidden', '');
    hint.className = '';
    return;
  }
  hint.removeAttribute('hidden');
  hint.className = `creation-recovery-hint notice notice--${view.tone}`;
  const text = state.document.createElement('p');
  text.textContent = view.messages[0] || '';
  const open = state.document.createElement('button');
  open.type = 'button';
  open.className = 'button button-small button-secondary';
  open.textContent = 'Review submission';
  open.setAttribute('data-creation-hint-open', '');
  open.addEventListener('click', () => appDialogOpen(state, open, false));
  const row = state.document.createElement('div');
  row.className = 'creation-recovery-actions';
  row.append(open);
  hint.append(text, row);
}

// ID-Notes-F1 (N-F2): the native fallback of a creation form bound to the
// shared controller. It sends no creation key, so it is refused whenever the
// session cannot show that no earlier submission may still complete
// (session.nativeFallbackAllowed). A host may word it itself first
// (refusesNativeSubmit). A form outside the controller is not affected.
const APP_DIALOG_CREATION_NATIVE_REFUSED = 'This browser cannot send the submission from here, so nothing was sent. An earlier submission here could not be checked or is still unresolved, and it may still complete. Your draft is still here.';

// A form marked `data-creation-key-required` submits a creation the server
// answers 428 without a key, and only the controller sends one. Wherever the
// controller cannot send it (no fetch, or a session that could not be bound),
// Create sends nothing and keeps the draft rather than sending it unkeyed.
// `data-creation-unkeyed-file="<name>"` names a file input whose selected
// file makes the submission a different, unkeyed one (the New Book cover
// upload), which the requirement does not cover.
const APP_DIALOG_CREATION_KEY_REQUIRED_REFUSED = 'This browser cannot send the submission from here. Nothing was sent; your draft is still here.';

function appDialogCreationKeyRequired(state) {
  const form = state.form;
  if (form?.hasAttribute?.('data-creation-key-required') !== true) return false;
  const fileName = form.getAttribute?.('data-creation-unkeyed-file');
  if (!fileName) return true;
  const input = Array.from(form.querySelectorAll?.('input[type="file"]') || [])
    .find((candidate) => candidate.name === fileName);
  return (input?.files?.length ?? 0) === 0;
}

function appDialogCreationNativeRefusal(state) {
  if (appDialogCreationKeyRequired(state)) return APP_DIALOG_CREATION_KEY_REQUIRED_REFUSED;
  const session = state.creation?.session;
  if (!session) return null;
  try {
    return session.nativeFallbackAllowed() === true ? null : APP_DIALOG_CREATION_NATIVE_REFUSED;
  } catch {
    return APP_DIALOG_CREATION_NATIVE_REFUSED;
  }
}

// ID-07.1a: a submission a host sends outside the controller (creationBypass).
const APP_DIALOG_CREATION_BYPASS_REFUSED = 'An earlier submission here is not resolved yet and may still complete, so nothing new was sent. Your draft is still here; review the earlier submission first.';

function appDialogCreationBypassRefusal(state) {
  const session = state.creation?.session;
  if (!session) return null;
  try {
    return session.nativeFallbackAllowed() === true ? null : APP_DIALOG_CREATION_BYPASS_REFUSED;
  } catch {
    return APP_DIALOG_CREATION_BYPASS_REFUSED;
  }
}

const APP_DIALOG_CREATION_UNDISPATCHED = Object.freeze({
  noTransport: 'This browser cannot send the submission from here. Nothing was sent; your draft is still here.',
  serializeFailed: 'The submission could not be prepared. Nothing was sent; your draft is still here.',
  issueFailed: 'The submission could not be started. Nothing was sent; your draft is still here.',
  // WP04A-F3: the server refused to start a new operation (CREATION_UNRESOLVED).
  issuanceUnresolved: 'An earlier submission here is not resolved yet and may still create it, so nothing new was started. Your draft is still here; review the earlier submission first.',
});

function appDialogBindCreation(state) {
  const form = state.form;
  const operationType = form?.getAttribute?.('data-creation-operation');
  const scope = form?.getAttribute?.('data-creation-scope');
  if (!operationType || !scope || form.getAttribute?.('data-dialog-async') === 'false') return;
  const windowObject = state.document?.defaultView || globalThis;
  let session;
  try {
    session = creationOperationRegistry(windowObject).session(
      form.getAttribute?.('data-creation-session') || `dialog:${state.dialog.id}`,
      { operationType, scope },
    );
  } catch {
    return;
  }
  const panel = appDialogCreationPanel(state);
  const serialize = () => captureFormIntent(form, { FormData: windowObject.FormData, prepare: state.prepareRequestData });
  // ID-F2: the form's untouched submission (its defaults), so a recovered
  // operation whose original values are gone can tell newer edits apart
  // from an untouched form. Re-captured whenever the binder resets the form.
  let baseline = null;
  const captureBaseline = () => {
    try { baseline = serialize(); } catch { baseline = null; }
  };
  captureBaseline();
  const association = appDialogTakeOverNativeForm(state, windowObject);
  // WP04A-F5: whether the latest success path retired this form (null: no
  // success path has run). A form the server rendered with a native
  // association, or a host that renders drafts of its own
  // (onCreationRetire), is retired only by that host's own answer; any other
  // form's baseline is already its blank defaults.
  let retired = null;
  const retire = () => {
    try {
      retired = state.onCreationRetire ? state.onCreationRetire() === true : association === null;
    } catch {
      retired = false;
    }
  };
  const host = {
    serialize,
    // ID-Notes-F1 (N-F2): a form that looks for earlier submissions
    // (data-creation-discover) starts no new operation, and sends nothing
    // natively, until that discovery has completed.
    requiresDiscovery: form.hasAttribute?.('data-creation-discover') === true,
    draftDirty: () => {
      if (!baseline) return true;
      try {
        return !creationIntentsEqual(baseline, serialize());
      } catch {
        return true;
      }
    },
    csrfToken: () => form.querySelector?.('input[name="_csrf"]')?.value || '',
    onCreated: async (payload, response, context) => {
      retired = false;
      const outcome = await appDialogCreationSucceeded(state, payload, response, context, retire);
      captureBaseline();
      return outcome;
    },
    formRetired: () => retired === true,
    refresh: (context) => (state.onCreationRefresh ? state.onCreationRefresh(context) : undefined),
    get reviewChanges() {
      return state.onCreationReview ? (context) => state.onCreationReview(context) : null;
    },
    get allowCreateAnother() {
      return state.creationAllowsAnother === true || form.hasAttribute?.('data-creation-allow-another') === true;
    },
    resetDraft: () => {
      appDialogApplyValues(form, state.savedValues || {});
      appDialogClearErrors(state);
      state.onCreationDiscard?.();
      // ID-05: after the host's own reset (its editor and connections, which
      // the binder cannot reach), so the untouched baseline is what it shows.
      captureBaseline();
    },
    onRejected: (outcome, payload, response) => {
      const message = outcome?.message || payload?.message || appDialogSaveErrorMessage(state);
      appDialogShowErrors(state, outcome?.fields || {}, message);
      appDialogStatus(state, message, true);
      state.onFailedSubmit?.(payload, response);
    },
    onUnresolved: () => {
      appDialogStatus(state, '');
      state.onUnconfirmedSubmit?.();
    },
    onUndispatched: (reason, detail = null) => {
      // ID-05: a form may name its own wording for a creation target that no
      // longer exists (issuance refused with CREATION_SCOPE_NOT_FOUND).
      const scopeGone = detail?.code === 'CREATION_SCOPE_NOT_FOUND'
        ? form.getAttribute?.('data-creation-scope-unavailable-message') : null;
      const message = scopeGone || APP_DIALOG_CREATION_UNDISPATCHED[reason] || APP_DIALOG_CREATION_UNDISPATCHED.issueFailed;
      appDialogShowErrors(state, {}, message);
      appDialogStatus(state, message, true);
      state.onUndispatchedSubmit?.();
    },
    render: (view) => {
      if (state.creation?.host !== host) return;
      renderCreationRecovery(panel, view, (id) => runCreationAction(session, id));
      if (view.visible) state.dialog.setAttribute?.('data-creation-state', view.state);
      else state.dialog.removeAttribute?.('data-creation-state');
      appDialogRenderCreationHint(state, view);
    },
  };
  state.creation = { session, panel, host, captureBaseline };
  // WP04A-F3: this form's own native operation (or none: a replacement form
  // without one retires an earlier association's pending answer).
  if (typeof windowObject.fetch === 'function') session.associate?.(association);
  session.attach(host);
  // The page hint follows the dialog's own open/close.
  state.dialog.addEventListener?.('close', () => appDialogRenderCreationHint(state, session.view()));
  // A changed draft changes what the recovery panel says (never the operation).
  const rerender = () => { if (session.current) host.render(session.view()); };
  form.addEventListener?.('input', rerender);
  form.addEventListener?.('change', rerender);
  if (form.hasAttribute?.('data-creation-discover') && typeof windowObject.fetch === 'function') {
    session.discover().catch(() => {});
  }
}

// WP04A-4 — a server-rendered creation form that can also be submitted
// natively (the standalone New Page, routes/notes.js) may carry an operation
// identity of its own: a hidden `_creationOperation` field marked
// `data-native-creation-ticket` with its mode. Once script takes the form over
// (fetch available), every submission is the controller's own, under its own
// ticket in a header; the field is never part of an intent
// (creation-operation.js TRANSPORT_FIELDS) and is removed here so nothing can
// send it.
//
// WP04A-F1: the rendered mode is no authority over the operation it names. A
// `fresh` mark says only that the server issued it for that render; the
// document may be an older copy (history, a replayed or restored page) whose
// original was submitted since, and is now accepted, committed or still in
// flight. So nothing here closes or checks it, and the operation stays in
// the ledger exactly as it is. An ordinary visit carries no ticket at all
// (`unprepared`), so a normal enhanced visit leaves nothing to recover. Its
// Create's native preparation target (`formaction`, POST
// /notes/new/prepare) is removed too: with script, Create is the
// controller's.
//
// WP04A-F3: the form keeps its association with that operation. The
// rendered `data-native-creation-operation` (its ticket's operation, or the
// one it resumes; never the ticket) is returned here before the ticket field
// goes, and the session reads exactly that operation (owner, type and scope
// checked) and adopts it whatever its state: still issued or accepted (Check,
// Cancel, or verification of an admitted one), or already committed (its
// result shown; Create another only by explicit choice). The generic
// unresolved listing alone would omit a committed one and let the form look
// fresh.
function appDialogTakeOverNativeForm(state, windowObject) {
  const form = state.form;
  if (!form || typeof windowObject.fetch !== 'function') return null;
  const marker = form.querySelector?.('input[data-native-creation-operation]');
  const rendered = marker?.getAttribute?.('data-native-creation-operation') ?? null;
  const association = typeof rendered === 'string' && /^[0-9a-f]{32}$/.test(rendered) ? rendered : null;
  form.querySelector?.('input[name="_creationOperation"][data-native-creation-ticket]')?.remove?.();
  const scope = state.dialog || form;
  scope.querySelectorAll?.('[data-native-creation-prepare]')?.forEach?.((control) => {
    control.removeAttribute?.('formaction');
    control.removeAttribute?.('data-native-creation-prepare');
  });
  return association;
}

function appDialogSubmitCreation(state) {
  const { session } = state.creation;
  state.submitting = true;
  appDialogClearErrors(state);
  appDialogStatus(state, appDialogPendingMessage(state));
  state.form.setAttribute?.('aria-busy', 'true');
  const restoreSubmitControls = appDialogDisableSubmitControls(state);
  const restoreFrozenForm = appDialogFreezeForm(state);
  const settle = () => {
    state.submitting = false;
    state.form.removeAttribute?.('aria-busy');
    restoreSubmitControls();
    restoreFrozenForm();
  };
  // session.submit() captures the intent synchronously, before any await,
  // so the request holds exactly what the user saw when they pressed Create.
  let pending;
  try {
    pending = session.submit();
  } catch {
    pending = Promise.resolve({ kind: 'undispatched', reason: 'serialization-failed' });
  }
  Promise.resolve(pending).then((outcome) => {
    settle();
    // ID-05: a refusal was shown while the form was still frozen, so its
    // first invalid field takes focus now that the form is editable again
    // (as the binder's own refusal path does, after it settles).
    if (outcome?.kind === 'rejected') state.form?.querySelector?.('[aria-invalid="true"]')?.focus?.({ preventScroll: true });
    // Nothing was sent: Create keeps focus (it was disabled while frozen).
    if (outcome?.kind === 'undispatched') {
      (state.form?.querySelector?.('[aria-invalid="true"]')
        || state.dialog.querySelector?.('[data-dialog-submit]'))?.focus?.({ preventScroll: true });
    }
    // Refused (an unresolved original or an explicit choice is needed): the
    // recovery panel already says why; the pending status goes.
    if (outcome?.kind === 'refused' || outcome?.kind === 'terminal' || outcome?.kind === 'unresolved') appDialogStatus(state, '');
  }, () => settle());
}

// Move and Delete sit in forms of their own beside the form being saved, and their
// native submit would navigate away and cancel its request. While that form is busy
// (the binder's save, or a Book autosave up to the end of its reconciliation) they
// are refused, not queued. Being read from the form at each attempt, the refusal
// holds no state of its own and ends when the save settles.
function appDialogSecondaryActionRefused(form) {
  if (!form?.matches?.(APP_DIALOG_SECONDARY_ACTION_SELECTOR)) return false;
  const dialog = form.closest?.(APP_DIALOG_SELECTOR);
  if (!dialog?.querySelector?.(`${APP_DIALOG_FORM_SELECTOR}[aria-busy="true"]`)) return false;
  const status = dialog.querySelector('[data-dialog-status], [data-book-edit-save-status]');
  if (status && !status.textContent.includes(APP_DIALOG_SECONDARY_ACTION_REFUSAL)) {
    status.textContent = `${status.textContent} ${APP_DIALOG_SECONDARY_ACTION_REFUSAL}`.trim();
  }
  return true;
}

// How many app dialogs each document has opened. A load that started before the
// latest open has lost its turn, even when that dialog has since been dismissed.
const appDialogOpenCounts = new WeakMap();

export function appDialogOpenCount(document) {
  return appDialogOpenCounts.get(document) ?? 0;
}

function appDialogOpen(state, opener = null, openerAllowsFallback = true, focusFallbacks = null) {
  appDialogOpenCounts.set(state.document, appDialogOpenCount(state.document) + 1);
  // An accepted close whose native close event is still queued must finish
  // (reset, onClose, focus) before the next lifecycle begins; its late event
  // then arrives stale and is ignored by the close listener. Reopening
  // supersedes that close's return navigation, as it always has.
  if (state.open && !state.dialog.open) {
    state.pendingReturnLocation = null;
    appDialogFinishClose(state);
  }
  state.lifecycle += 1;
  state.closeRequest = null;
  appDialogEndBackdropPress(state);
  state.pendingReturnLocation = null;
  state.opener = opener || (openerAllowsFallback
    ? state.document.querySelector?.(`${APP_DIALOG_TRIGGER_SELECTOR}[data-dialog-open="${state.dialog.id}"]`)
    : null);
  state.openerAllowsFallback = openerAllowsFallback;
  state.focusFallbacks = focusFallbacks;
  state.focusReturnGeneration = null;
  if (!appDialogRetainsDraft(state)) {
    appDialogApplyValues(state.form, state.savedValues || {});
    state.onOpen?.();
  } else {
    state.onOpenRetained?.();
  }
  try {
    if (typeof state.dialog.showModal === 'function') {
      if (state.dialog.open) {
        // Re-showing an already-open (e.g. server-rendered) dialog as modal is
        // not a dismissal and must not finish the lifecycle or reset drafts.
        state.reshowing = true;
        try {
          state.dialog.close?.();
        } finally {
          state.reshowing = false;
        }
      }
      state.dialog.showModal();
    } else {
      state.dialog.setAttribute?.('open', '');
      state.dialog.open = true;
    }
  } catch {
    state.dialog.setAttribute?.('open', '');
    state.dialog.open = true;
  }
  state.open = true;
  appDialogBodyLock(state, true);
  if (state.creation) appDialogRenderCreationHint(state, state.creation.session.view());
  (state.dialog.querySelector?.('[autofocus]')
    || state.dialog.querySelector?.(APP_DIALOG_CLOSE_SELECTOR)
    || appDialogFocusable(state.dialog)[0])?.focus?.({ preventScroll: true });
}

function appDialogBind(state) {
  if (isEnhancementBound(state.dialog, 'appDialogBound')) return;
  markEnhancementBound(state.dialog, 'appDialogBound');
  state.form = state.dialog.querySelector?.(APP_DIALOG_FORM_SELECTOR) || null;
  appDialogBindForm(state);
  appDialogBindCreation(state);
  appDialogBindLiveAssetBrowserDefault(state);
  state.dialog.addEventListener?.('close', () => {
    // Only a genuine close that has not been finalized completes the
    // lifecycle. Events from re-showing an open dialog, or from a close that
    // appDialogOpen() already finalized before a rapid reopen, arrive while
    // the dialog is open again or after state.open was cleared.
    if (state.reshowing || state.dialog.open || !state.open) return;
    appDialogFinishClose(state);
  });
  state.dialog.addEventListener?.('cancel', (event) => {
    event.preventDefault?.();
    if (appDialogCloseOpenDropdown(state)) return;
    appDialogRequestClose(state, state.document.activeElement);
  });
  state.dialog.addEventListener?.('keydown', (event) => {
    if (event.key !== 'Escape' || event.defaultPrevented) return;
    event.preventDefault?.();
    if (appDialogCloseOpenDropdown(state)) return;
    appDialogRequestClose(state, state.document.activeElement);
  });
  // The document listeners that see where a press ends exist only while a
  // press on this dialog is tracked, so a dialog removed from the page (for
  // example a replaced, dynamically mounted one) leaves none behind. A close or
  // reopen forgets the press (appDialogEndBackdropPress) and drops them too.
  let tracking = false;
  const stopTracking = () => {
    if (!tracking) return;
    tracking = false;
    state.document.removeEventListener?.('pointerup', onDocumentPointerUp);
    state.document.removeEventListener?.('pointercancel', onDocumentPointerCancel);
  };
  state.stopBackdropTracking = stopTracking;
  // Another pointer's end leaves the tracked press alone; with none tracked,
  // nothing is left to watch for.
  function onDocumentPointerUp(event) {
    if (!state.backdropPointer) {
      stopTracking();
      return;
    }
    if (state.backdropPointer.id !== event.pointerId) return;
    state.backdropPointer.endedOnBackdrop = event.target === state.dialog;
    stopTracking();
  }
  function onDocumentPointerCancel(event) {
    if (state.backdropPointer && state.backdropPointer.id !== event.pointerId) return;
    state.backdropPointer = null;
    stopTracking();
  }
  state.dialog.addEventListener?.('pointerdown', (event) => {
    state.backdropPointer = {
      id: event.pointerId,
      startedOnBackdrop: event.target === state.dialog,
      endedOnBackdrop: false,
    };
    if (tracking) return;
    tracking = true;
    state.document.addEventListener?.('pointerup', onDocumentPointerUp);
    state.document.addEventListener?.('pointercancel', onDocumentPointerCancel);
  });
  state.dialog.addEventListener?.('click', (event) => {
    const dismissFromBackdrop = event.target === state.dialog
      && state.backdropPointer?.startedOnBackdrop
      && state.backdropPointer?.endedOnBackdrop;
    state.backdropPointer = null;
    if (!dismissFromBackdrop) return;
    event.preventDefault?.();
    if (state.dialog.hasAttribute?.('data-dialog-backdrop-static')) return;
    appDialogRequestClose(state, state.document.activeElement);
  });
  state.dialog.querySelectorAll?.(APP_DIALOG_CLOSE_SELECTOR).forEach((control) => {
    if (isEnhancementBound(control, 'appDialogCloseBound')) return;
    markEnhancementBound(control, 'appDialogCloseBound');
    control.addEventListener?.('click', (event) => {
      event.preventDefault?.();
      appDialogRequestClose(state, control);
    });
  });
  state.dialog.addEventListener?.('keydown', (event) => {
    if (event.key !== 'Tab') return;
    const focusable = appDialogFocusable(state.dialog);
    if (focusable.length === 0) return;
    const index = focusable.indexOf(state.document.activeElement);
    if (!event.shiftKey && (index === focusable.length - 1 || index === -1)) {
      event.preventDefault?.();
      focusable[0].focus?.();
    } else if (event.shiftKey && index <= 0) {
      event.preventDefault?.();
      focusable[focusable.length - 1].focus?.();
    }
  });
  if (state.dialog.hasAttribute?.('open')) appDialogOpen(state);
}

export function openAppDialogById(document, id, opener = null, { focusFallbacks = null } = {}) {
  const dialog = document?.getElementById?.(id);
  const state = dialog?.__creatorCrateAppDialogState;
  if (!state) return false;
  appDialogOpen(state, opener, false, focusFallbacks);
  return true;
}

export function closeAppDialogById(document, id) {
  const dialog = document?.getElementById?.(id);
  const state = dialog?.__creatorCrateAppDialogState;
  if (!state || (!state.open && !dialog.open)) return false;
  appDialogRequestClose(state, document.activeElement);
  return true;
}

/**
 * Replace a dialog form's confirmed values with an authoritative model (for
 * example a freshly loaded record) and show them. Later opens and dismissals
 * restore to this baseline instead of the values rendered with the page, and
 * a successful save replaces it with the saved model.
 */
export function setAppDialogBaseline(document, id, values) {
  const dialog = document?.getElementById?.(id);
  const state = dialog?.__creatorCrateAppDialogState;
  if (!state?.form || !values || typeof values !== 'object') return false;
  // Replaced wholesale (arrays copied) so no earlier record's values linger.
  state.savedValues = Object.fromEntries(Object.entries(values)
    .map(([name, value]) => [name, Array.isArray(value) ? [...value] : value]));
  state.authoritativeBaseline = true;
  appDialogClearErrors(state);
  appDialogStatus(state, '');
  appDialogApplyValues(state.form, state.savedValues);
  return true;
}

/**
 * The values a dialog form holds now, by field name (repeated checkboxes as
 * arrays), in the shape its saved baseline uses. Reads only.
 */
export function readAppDialogValues(form) {
  return appDialogValues(form);
}

/**
 * Show draft values in a dialog form without touching its saved baseline:
 * dismissal and the next confirmed save still restore to the baseline.
 */
export function applyAppDialogDraft(document, id, values) {
  const state = document?.getElementById?.(id)?.__creatorCrateAppDialogState;
  if (!state?.form || !values || typeof values !== 'object') return false;
  appDialogApplyValues(state.form, values);
  return true;
}

/**
 * Register a predicate that, while it returns true, keeps a dismissal of this
 * dialog from following its return location ([data-dialog-return-location],
 * a deep link's returnTo): the dialog still closes, and the page stays. Each
 * predicate is asked at every dismissal, so it should read live state rather
 * than be toggled; none can lift another's veto. Registering the same
 * predicate again changes nothing. Returns false without such a dialog.
 */
// ID-07.1a: a host that shapes the creation request (prepareRequestData)
// after the binder bound the form re-captures its untouched baseline, so the
// baseline is serialized exactly as every later submission is.
export function recaptureAppDialogCreationBaseline(document, id) {
  const state = document?.getElementById?.(id)?.__creatorCrateAppDialogState;
  if (!state?.creation?.captureBaseline) return false;
  state.creation.captureBaseline();
  return true;
}

export function vetoAppDialogReturn(document, id, predicate) {
  const state = document?.getElementById?.(id)?.__creatorCrateAppDialogState;
  if (!state || typeof predicate !== 'function') return false;
  state.returnVetoes ||= new Set();
  state.returnVetoes.add(predicate);
  return true;
}

export function enhanceAppDialogs(scope = globalThis.document) {
  const document = appDialogDocument(scope);
  if (!document || typeof document.querySelectorAll !== 'function') return 0;
  const dialogs = Array.from(document.querySelectorAll(APP_DIALOG_SELECTOR));
  dialogs.forEach((dialog) => {
    if (dialog.__creatorCrateAppDialogState) return;
    const state = {
      document,
      dialog,
      form: null,
      opener: null,
      openerAllowsFallback: true,
      focusFallbacks: null,
      focusReturnGeneration: null,
      savedValues: null,
      authoritativeBaseline: false,
      open: false,
      reshowing: false,
      submitting: false,
      lifecycle: 0,
      closeRequest: null,
      backdropPointer: null,
      pendingReturnLocation: null,
      returnVetoes: new Set(),
      beforeClose: null,
      retainsDraft: null,
      preserveValuesOnError: false,
      submitLocked: null,
      onOpen: null,
      onOpenRetained: null,
      onClose: null,
      onSuccessfulSubmit: null,
      onFailedSubmit: null,
      onUnconfirmedSubmit: null,
      prepareRequestData: null,
      onRequestDispatched: null,
      onUndispatchedSubmit: null,
      refusesNativeSubmit: null,
      creation: null,
      onCreationRefresh: null,
      onCreationReview: null,
      onCreationDiscard: null,
      onCreationRetire: null,
      creationAllowsAnother: false,
    };
    dialog.__creatorCrateAppDialogState = state;
    appDialogBind(state);
  });
  if (!isEnhancementBound(document, 'appDialogsBound')) {
    markEnhancementBound(document, 'appDialogsBound');
    // Captured, so a refused click never reaches the confirmation control, and a
    // confirmed action replayed after a save began stops here too.
    document.addEventListener?.('click', (event) => {
      const control = event.target?.closest?.('button[type="submit"], input[type="submit"]');
      if (!appDialogSecondaryActionRefused(control?.form)) return;
      event.preventDefault?.();
      event.stopPropagation?.();
    }, true);
    document.addEventListener?.('submit', (event) => {
      if (!appDialogSecondaryActionRefused(event.target)) return;
      event.preventDefault?.();
      event.stopPropagation?.();
    }, true);
    document.addEventListener?.('click', (event) => {
      const trigger = event.target?.closest?.(APP_DIALOG_TRIGGER_SELECTOR);
      const dialog = trigger
        ? document.getElementById?.(trigger.getAttribute?.('data-dialog-open'))
        : null;
      // ID-03: a creation dialog whose DOM was replaced after load is bound
      // now; its operation (kept in the window registry) is shown again.
      if (dialog && !dialog.__creatorCrateAppDialogState && dialog.matches?.(APP_DIALOG_SELECTOR)
        && dialog.querySelector?.('[data-creation-operation]')) {
        enhanceAppDialogs(document);
      }
      const state = dialog?.__creatorCrateAppDialogState;
      if (state) {
        event.preventDefault?.();
        appDialogOpen(state, trigger);
      }

      const invocationTrigger = event.target?.closest?.(APP_DIALOG_INVOCATION_SELECTOR);
      if (invocationTrigger) {
        const windowObject = document.defaultView || globalThis;
        const currentLocation = windowObject.location;
        const invocationLocation = currentLocation
          ? `${currentLocation.pathname || ''}${currentLocation.search || ''}${currentLocation.hash || ''}`
          : '';
        const invocationDialogId = invocationTrigger.getAttribute?.('data-dialog-open');
        const invocationDialog = invocationDialogId
          ? document.getElementById?.(invocationDialogId)
          : null;
        const invocationForm = invocationTrigger.form
          || invocationTrigger.closest?.('form')
          || invocationDialog?.querySelector?.(APP_DIALOG_FORM_SELECTOR);
        const returnControl = invocationForm?.querySelector?.('input[name="returnTo"]')
          || invocationDialog?.querySelector?.('input[name="returnTo"]');
        const target = returnControl ? null : appDialogValidatedLocalLocation(
          windowObject,
          invocationTrigger.getAttribute?.('href'),
        );
        // ID-06-F2 (F2): a return destination the page was rendered with as
        // the dialog's own origin (data-dialog-return-fixed: the Releases
        // handoff's Project Assets location) is not the invoking page's, so
        // reopening the dialog from this page keeps it.
        const returnFixed = returnControl?.hasAttribute?.('data-dialog-return-fixed') === true;
        if (returnControl && invocationLocation && !returnFixed) {
          returnControl.value = invocationLocation;
          returnControl.setAttribute?.('value', invocationLocation);
        } else if (target && invocationLocation) {
          const targetUrl = new URL(target, currentLocation.href || currentLocation.origin);
          targetUrl.searchParams.set('returnTo', invocationLocation);
          invocationTrigger.setAttribute?.('href', `${targetUrl.pathname}${targetUrl.search}${targetUrl.hash}`);
        }
      }
    });
  }
  return dialogs.length;
}
