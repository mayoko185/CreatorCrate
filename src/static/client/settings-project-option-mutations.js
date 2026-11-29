import { enhanceAppConfirmationControls, requestAppConfirmation } from './confirm-dialog.js';
import {
  captureFormIntent,
  creationIntentsEqual,
  creationOperationRegistry,
  renderCreationRecovery,
  runCreationAction,
} from './creation-operation.js';
import { isEnhancementBound, markEnhancementBound } from './dom.js';
import { normalizeProjectOptionColor, enhanceProjectOptionColorPickers } from './project-option-color-picker.js';
import { carryHeldProjectOptionAdd, registerKeyedProjectOptionAdd } from './settings-project-option-held-add.js';
import { enhanceProjectOptionReorder } from './settings-project-option-reorder.js';
import { enhanceSettingsFetchSave, queueSettingsFetchSave } from './settings-fetch-save.js';

const REGION = '[data-settings-project-option-editor]';
const ADD_FORM = '[data-project-option-add-form]';
const COLOR_FORM = '[data-project-option-color-form]';
const DELETE_FORM = '[data-project-option-delete-form]';
const MUTATION_FORMS = `${ADD_FORM}, ${COLOR_FORM}, ${DELETE_FORM}`;
const regionListenerDocuments = new WeakSet();
const pendingDeleteControls = new WeakSet();

function mutationRegion(form) {
  return form?.closest?.(REGION) || null;
}

function regionRequestPending(region) {
  return Boolean(region?.hasAttribute?.('data-project-option-mutation-pending')
    || region?.querySelector?.('[data-project-option-list][aria-busy="true"]'));
}

function matchingResponseRegion(form, html) {
  if (typeof html !== 'string' || html === '') return null;
  const region = mutationRegion(form);
  const DOMParser = form?.ownerDocument?.defaultView?.DOMParser || globalThis.DOMParser;
  if (!region || typeof DOMParser !== 'function') return null;
  const parsed = new DOMParser().parseFromString(html, 'text/html');
  return [...parsed.querySelectorAll(REGION)]
    .find(node => node.dataset.settingsProjectOptionEditor === region.dataset.settingsProjectOptionEditor) || null;
}

function setClientError(region, message) {
  if (!region) return;
  let feedback = region.querySelector('[data-project-option-feedback]');
  if (!feedback) {
    feedback = region.ownerDocument.createElement('div');
    feedback.dataset.projectOptionFeedback = '';
    const heading = region.querySelector('h3');
    if (heading?.nextSibling) region.insertBefore(feedback, heading.nextSibling);
    else if (heading) heading.after(feedback);
    else region.prepend(feedback);
  }
  feedback.className = 'notice notice--error';
  feedback.setAttribute('role', 'alert');
  feedback.dataset.projectOptionFeedbackCode = 'CLIENT_REQUEST_ERROR';
  feedback.replaceChildren(Object.assign(region.ownerDocument.createElement('p'), { textContent: message }));
}

function enhanceReplacement(region) {
  if (!region) return;
  enhanceProjectOptionMutations(region);
  enhanceProjectOptionReorder(region);
  enhanceProjectOptionColorPickers(region);
}

function replaceMutationRegion(form, html, { keepHeldAdd = false } = {}) {
  const current = mutationRegion(form);
  const next = matchingResponseRegion(form, html);
  if (!current || !next || !current.parentNode) return null;
  if (keepHeldAdd) carryHeldProjectOptionAdd(current, next);
  if (typeof current.replaceWith === 'function') current.replaceWith(next);
  else current.parentNode.replaceChild(next, current);
  enhanceReplacement(next);
  return next;
}

function setFormPending(form, pending) {
  const region = mutationRegion(form);
  form.toggleAttribute?.('aria-busy', pending);
  form.querySelectorAll?.('button, input[type="text"]').forEach((control) => {
    control.disabled = pending;
  });
  if (region) region.toggleAttribute?.('data-project-option-mutation-pending', pending);
}

function restoreColor(form, color) {
  const normalized = normalizeProjectOptionColor(color);
  const control = form?.querySelector?.('[data-project-option-color-control]');
  const value = control?.querySelector?.('[data-project-option-color-value]');
  if (!normalized || !control || !value) return;
  value.value = normalized;
  control.dataset.projectOptionPendingColor = normalized;
  control.querySelector?.('.project-option-color-swatch')?.style
    .setProperty('--project-option-color', normalized);
  const code = control.querySelector?.('.project-option-color-code');
  if (code) code.textContent = normalized;
  const hex = control.querySelector?.('.project-option-color-panel input');
  if (hex) hex.value = normalized;
  control.querySelectorAll?.('[data-color]').forEach((swatch) => {
    swatch.setAttribute('aria-pressed', String(swatch.dataset.color === normalized));
  });
  const preview = control.querySelector?.('[data-color-preview]');
  if (preview) preview.textContent = `Selected color: ${normalized}`;
}

function requestFailureMessage(type) {
  return type === 'network'
    ? 'Could not update this catalogue because the network request failed. No unconfirmed change was kept.'
    : 'Could not update this catalogue because the server response was incomplete. Reload and try again.';
}

// ── ID-07.2d: keyed Add ──────────────────────────────────────────────────
//
// The Add row opts in with `data-project-option-creation-operation`,
// `-scope` and `-session`. Add then goes through the shared creation
// controller (creation-operation.js): ticket first, then the exact captured
// submission with `Idempotency-Key`; an uncertain outcome (lost response,
// 5xx, network failure) stays on the recovery panel (Check / Retry / Cancel)
// with the draft intact; a confirmed creation (first delivery or replay)
// swaps in the refreshed editor region; a genuine refusal (a name already in
// use) swaps in the server-rendered region with its field message and the
// draft name kept. The type requires a key, which only the controller sends:
// where it cannot run (no fetch, or no session), Add sends nothing and keeps
// the draft, since an unkeyed submission would only be answered 428.
const ADD_UNDISPATCHED = Object.freeze({
  noTransport: 'This browser cannot send the submission from here. Nothing was sent; your draft is still here.',
  serializeFailed: 'The submission could not be prepared. Nothing was sent; your draft is still here.',
  issueFailed: 'The submission could not be started. Nothing was sent; your draft is still here.',
  issuanceUnresolved: 'An earlier submission here is not resolved yet and may still add the option, so nothing new was started. Your draft is still here; review the earlier submission first.',
});

// While a keyed Add is in flight the draft is held read-only rather than
// disabled: the controller compares the live draft with the submitted values
// when the answer arrives, and a disabled control is not part of the form's
// values.
function setKeyedAddPending(form, pending) {
  const region = mutationRegion(form);
  form.toggleAttribute?.('aria-busy', pending);
  form.querySelectorAll?.('button').forEach((control) => { control.disabled = pending; });
  form.querySelectorAll?.('input[type="text"]').forEach((control) => { control.readOnly = pending; });
  if (region) region.toggleAttribute?.('data-project-option-mutation-pending', pending);
}

// The form that sent a session's latest keyed submission. A swapped-in
// region binds its fresh Add form (a new host) synchronously, so whether the
// submitted draft was retired is a question about that form, not about the
// host currently attached.
const submittedForms = new WeakMap();

function ensureRecoveryPanel(form) {
  const existing = form.querySelector('[data-creation-recovery]');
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

function bindKeyedAddForm(form) {
  const operationType = form.getAttribute('data-project-option-creation-operation');
  const scope = form.getAttribute('data-project-option-creation-scope');
  const sessionKey = form.getAttribute('data-project-option-creation-session');
  const windowObject = form.ownerDocument?.defaultView || globalThis;
  const routeId = mutationRegion(form)?.dataset?.settingsProjectOptionEditor;
  if (!operationType || !scope || !sessionKey || !routeId || typeof windowObject.fetch !== 'function'
    || typeof windowObject.FormData !== 'function') return false;
  let session;
  try {
    session = creationOperationRegistry(windowObject).session(sessionKey, { operationType, scope });
  } catch {
    return false;
  }
  const panel = ensureRecoveryPanel(form);
  const initialColor = form.querySelector('[data-project-option-color-value]')?.value || null;
  const serialize = () => captureFormIntent(form, { FormData: windowObject.FormData, encoding: 'urlencoded' });
  // The form as the page rendered it, so a recovered operation whose
  // original values are gone can tell newer edits from an untouched form.
  let baseline = null;
  try { baseline = serialize(); } catch { baseline = null; }
  const draftDirty = () => {
    try { return !creationIntentsEqual(baseline, serialize()); } catch { return true; }
  };
  // The region as the native success renders it, for a confirmed creation
  // whose answer carried no region (a status check, or a render failure).
  const refreshFromServer = async () => {
    const url = new windowObject.URL('/settings/defaults', windowObject.location.href);
    url.searchParams.set('catalogue', routeId);
    url.searchParams.set('notice', 'project_option_added');
    const response = await windowObject.fetch(url.toString(), {
      method: 'GET', credentials: 'same-origin', headers: { Accept: 'text/html' },
    });
    if (!response?.ok) throw new Error('The Project option editor could not be refreshed.');
    if (!replaceMutationRegion(form, await response.text())) {
      throw new Error('The Project option editor could not be refreshed.');
    }
  };
  const host = {
    serialize,
    // ID-07-F1a (F2): after a page reload, earlier unresolved submissions of
    // this session are found again (server listing plus stored operation
    // ids, never draft contents) and offered for Check / Cancel.
    requiresDiscovery: form.hasAttribute('data-creation-discover'),
    draftDirty,
    csrfToken: () => form.querySelector('[name="_csrf"]')?.value || '',
    // Called only while the form still holds exactly the submitted values.
    onCreated: async (payload) => {
      try {
        if (typeof payload?.html !== 'string' || !replaceMutationRegion(form, payload.html)) await refreshFromServer();
      } catch {
        return { refreshed: false };
      }
      return { refreshed: true };
    },
    // The submitted draft is gone once the region was replaced by a fresh one.
    formRetired: () => (submittedForms.get(session) || form).isConnected === false,
    // A newer draft is never thrown away by a refresh.
    refresh: async () => {
      if (draftDirty()) return { refreshed: false };
      try {
        await refreshFromServer();
      } catch {
        return { refreshed: false };
      }
      return { refreshed: true };
    },
    reviewChanges: null,
    allowCreateAnother: false,
    resetDraft: () => {
      form.reset?.();
      if (initialColor) restoreColor(form, initialColor);
    },
    onRejected: (outcome, payload) => {
      if (typeof payload?.html === 'string' && replaceMutationRegion(form, payload.html)) return;
      setClientError(mutationRegion(form), payload?.message || outcome?.message || 'The option was not added.');
    },
    onUnresolved: () => {},
    onUndispatched: (reason) => setClientError(
      mutationRegion(form),
      ADD_UNDISPATCHED[reason] || ADD_UNDISPATCHED.issueFailed,
    ),
    render: (view) => renderCreationRecovery(panel, view, (id) => {
      submittedForms.set(session, form);
      return runCreationAction(session, id);
    }),
  };
  session.attach(host);
  registerKeyedProjectOptionAdd(form, session);
  const rerender = () => { if (session.current) host.render(session.view()); };
  form.addEventListener('input', rerender);
  form.addEventListener('change', rerender);
  if (host.requiresDiscovery) session.discover().catch(() => {});

  let submitting = false;
  form.addEventListener('submit', (event) => {
    event.preventDefault();
    if (submitting || regionRequestPending(mutationRegion(form))) return;
    submitting = true;
    let pending;
    try {
      // session.submit() captures the intent synchronously.
      submittedForms.set(session, form);
      pending = session.submit();
    } catch (error) {
      pending = Promise.reject(error);
    }
    setKeyedAddPending(form, true);
    Promise.resolve(pending)
      .catch(() => setClientError(mutationRegion(form), ADD_UNDISPATCHED.issueFailed))
      .finally(() => {
        submitting = false;
        setKeyedAddPending(form, false);
        form.dispatchEvent(new windowObject.Event('project-option-creation-settled'));
      });
  });
  return true;
}

function refuseUnkeyedAdd(form) {
  form.addEventListener('submit', (event) => {
    event.preventDefault();
    setClientError(mutationRegion(form), ADD_UNDISPATCHED.noTransport);
  });
}

function bindMutationForm(form) {
  if (isEnhancementBound(form, 'projectOptionMutationBound')) return false;
  if (form.matches(ADD_FORM)) {
    markEnhancementBound(form, 'projectOptionMutationBound');
    if (bindKeyedAddForm(form)) return true;
    refuseUnkeyedAdd(form);
    return false;
  }
  const queueControl = form.matches(COLOR_FORM)
    ? form.querySelector('[data-project-option-color-value]')
    : form.querySelector('[name="_csrf"]');
  if (!queueControl) return false;
  queueControl.setAttribute('data-autosubmit', 'fetch');

  const state = { pending: false, previousColor: null };
  const finishWithoutReplacement = (type) => {
    if (form.matches(COLOR_FORM)) restoreColor(form, state.previousColor);
    state.pending = false;
    setFormPending(form, false);
    setClientError(mutationRegion(form), requestFailureMessage(type));
  };
  const reconcile = (html, type) => {
    const next = replaceMutationRegion(form, html, { keepHeldAdd: true });
    if (!next) finishWithoutReplacement(type);
  };
  const bound = enhanceSettingsFetchSave({ querySelectorAll: () => [queueControl] }, {
    onStart: () => {
      state.pending = true;
      setFormPending(form, true);
    },
    onSuccess: ({ html }) => reconcile(html, 'malformed'),
    onError: ({ html, type }) => {
      if (html && matchingResponseRegion(form, html)) reconcile(html, type);
      else finishWithoutReplacement(type);
    },
  });
  if (!bound) return false;

  if (form.matches(COLOR_FORM)) {
    form.addEventListener('project-option-color-change', (event) => {
      const color = normalizeProjectOptionColor(event.detail?.color);
      const previousColor = normalizeProjectOptionColor(event.detail?.previousColor);
      if (!color || !previousColor || state.pending || regionRequestPending(mutationRegion(form))) {
        if (state.pending) restoreColor(form, state.previousColor);
        else if (previousColor) restoreColor(form, previousColor);
        return;
      }
      state.previousColor = previousColor;
      queueSettingsFetchSave(queueControl);
    });
  } else {
    form.addEventListener('submit', (event) => {
      if (state.pending || regionRequestPending(mutationRegion(form))) {
        event.preventDefault();
        return;
      }
      if (queueSettingsFetchSave(queueControl)) event.preventDefault();
    });
  }

  markEnhancementBound(form, 'projectOptionMutationBound');
  return true;
}

function submitConfirmedDeletion(control, replacement) {
  const form = control.form;
  if (!form?.requestSubmit) return;
  form.querySelector?.('input[data-project-option-delete-replacement]')?.remove?.();
  let input = null;
  if (replacement) {
    input = form.ownerDocument.createElement('input');
    input.type = 'hidden';
    input.name = 'replacement';
    input.value = replacement;
    input.dataset.projectOptionDeleteReplacement = '';
    form.appendChild(input);
  }
  try {
    form.requestSubmit(control);
  } finally {
    input?.remove?.();
  }
}

function bindDeleteControl(control) {
  if (isEnhancementBound(control, 'projectOptionDeleteBound')) return false;
  markEnhancementBound(control, 'projectOptionDeleteBound');
  control.addEventListener?.('click', (event) => {
    event.preventDefault?.();
    if (pendingDeleteControls.has(control)) return;
    pendingDeleteControls.add(control);
    const mode = control.dataset.projectOptionDeleteMode;
    const request = {
      title: control.dataset.projectOptionDeleteTitle || 'Delete Project option?',
      message: control.dataset.projectOptionDeleteMessage || '',
      confirmLabel: control.dataset.projectOptionDeleteConfirmLabel || 'Delete',
      opener: control,
      destructive: mode !== 'blocked',
    };
    if (mode === 'referenced') {
      request.replacementTemplate = control.form?.querySelector?.(
        '[data-project-option-delete-replacement-template]',
      );
    }
    requestAppConfirmation(control.ownerDocument, request).then((result) => {
      if (!result || control.isConnected === false || control.disabled) return;
      if (mode === 'blocked') return;
      const replacement = mode === 'referenced' && typeof result === 'object'
        ? result.value
        : '';
      if (mode === 'referenced' && !replacement) return;
      submitConfirmedDeletion(control, replacement);
    }).finally(() => pendingDeleteControls.delete(control));
  });
  return true;
}

function bindRegionReplacementListener(document) {
  if (!document || regionListenerDocuments.has(document)) return;
  regionListenerDocuments.add(document);
  document.addEventListener('project-option-region-replaced', (event) => {
    enhanceProjectOptionMutations(event.target);
  });
}

export function enhanceProjectOptionMutations(scope = globalThis.document) {
  if (!scope || typeof scope.querySelectorAll !== 'function') return 0;
  bindRegionReplacementListener(scope.ownerDocument || (scope.nodeType === 9 ? scope : globalThis.document));
  enhanceAppConfirmationControls(scope);
  const forms = [...scope.querySelectorAll(MUTATION_FORMS)];
  if (scope.matches?.(MUTATION_FORMS)) forms.unshift(scope);
  let bound = forms.reduce((count, form) => count + Number(bindMutationForm(form)), 0);
  const deleteControls = [...scope.querySelectorAll('[data-project-option-delete]')];
  if (scope.matches?.('[data-project-option-delete]')) deleteControls.unshift(scope);
  bound += deleteControls.reduce((count, control) => count + Number(bindDeleteControl(control)), 0);
  return bound;
}
