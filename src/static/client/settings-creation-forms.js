/**
 * ID-07.2b — Settings → Tags "Create a tag" and Settings → Asset Categories
 * "Add" through the shared creation controller (creation-operation.js):
 * settings.tag.create and settings.asset-category-default.create.
 *
 * One ticket per intentional submission; the exact submitted values are
 * retained for a same-ticket retry; an uncertain outcome (lost response,
 * 5xx, network failure) stays on the recovery panel (Check / Retry / Cancel)
 * with the draft intact instead of being reported as a failure. A confirmed
 * creation — first delivery or a replay after a lost response — goes to the
 * page the existing native success redirects to (the same refresh and
 * notice as before). A genuine refusal (for example a name already in use)
 * is shown on its field with the draft kept.
 *
 * A form opts in with `data-settings-creation-form` plus the controller's
 * `data-creation-operation`, `data-creation-scope` and `data-creation-session`
 * attributes. Both types require a key, which only the controller sends:
 * where it cannot run (no fetch, or no session), the form sends nothing and
 * keeps the draft, since an unkeyed submission would only be answered 428.
 */
import {
  captureFormIntent,
  creationIntentsEqual,
  creationOperationRegistry,
  renderCreationRecovery,
  runCreationAction,
} from './creation-operation.js';
import { isEnhancementBound, markEnhancementBound } from './dom.js';

const FORM = '[data-settings-creation-form]';
const ERROR_ATTRIBUTE = 'data-settings-creation-error';
const STATUS = '[data-settings-creation-status]';

const UNDISPATCHED = Object.freeze({
  noTransport: 'This browser cannot send the submission from here. Nothing was sent; your draft is still here.',
  serializeFailed: 'The submission could not be prepared. Nothing was sent; your draft is still here.',
  issueFailed: 'The submission could not be started. Nothing was sent; your draft is still here.',
  issuanceUnresolved: 'An earlier submission here is not resolved yet and may still create it, so nothing new was started. Your draft is still here; review the earlier submission first.',
});

function ensurePanel(form) {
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

function ensureStatus(form) {
  const existing = form.querySelector(STATUS);
  if (existing) return existing;
  const status = form.ownerDocument.createElement('p');
  status.setAttribute('data-settings-creation-status', '');
  status.setAttribute('role', 'status');
  status.setAttribute('aria-live', 'polite');
  status.className = 'field-error-message';
  status.hidden = true;
  form.append(status);
  return status;
}

function setStatus(form, text) {
  const status = ensureStatus(form);
  status.textContent = text || '';
  status.hidden = !text;
}

// Field messages the scripted answer carries, on the same markup the
// server-rendered refusal uses (.field-error, aria-invalid, message span).
function clearFieldErrors(form) {
  form.querySelectorAll(`[${ERROR_ATTRIBUTE}]`).forEach((node) => node.remove());
  form.querySelectorAll('.field-error').forEach((field) => field.classList.remove('field-error'));
  form.querySelectorAll('[aria-invalid="true"]').forEach((control) => {
    control.removeAttribute('aria-invalid');
    const describedBy = (control.getAttribute('aria-describedby') || '').split(/\s+/)
      .filter((id) => id && !id.endsWith('-error'));
    if (describedBy.length > 0) control.setAttribute('aria-describedby', describedBy.join(' '));
    else control.removeAttribute('aria-describedby');
  });
  // Any other field message already on the page.
  form.querySelectorAll('.field-error-message').forEach((node) => {
    if (!node.matches(STATUS)) node.remove();
  });
  const summary = form.closest('.settings-section')?.querySelector('.error-summary');
  summary?.remove();
}

function showFieldErrors(form, errors) {
  clearFieldErrors(form);
  const general = [];
  Object.entries(errors || {}).forEach(([name, message]) => {
    if (typeof message !== 'string' || message.length === 0) return;
    const controls = [...form.elements]
      .filter((control) => control.name === name && control.type !== 'hidden');
    const control = controls[0];
    const field = control?.closest('.field');
    if (!control || !field) {
      general.push(message);
      return;
    }
    field.classList.add('field-error');
    const id = `${control.id || name}-error`;
    const span = form.ownerDocument.createElement('span');
    span.className = 'field-error-message';
    span.id = id;
    span.setAttribute(ERROR_ATTRIBUTE, '');
    span.textContent = message;
    field.append(span);
    control.setAttribute('aria-invalid', 'true');
    const describedBy = new Set((control.getAttribute('aria-describedby') || '').split(/\s+/).filter(Boolean));
    describedBy.add(id);
    control.setAttribute('aria-describedby', [...describedBy].join(' '));
  });
  setStatus(form, general.join(' '));
}

function refuseUnkeyedSubmit(form) {
  form.addEventListener('submit', (event) => {
    event.preventDefault();
    setStatus(form, UNDISPATCHED.noTransport);
  });
}

function bindForm(form) {
  if (isEnhancementBound(form, 'settingsCreation')) return;
  markEnhancementBound(form, 'settingsCreation');
  const operationType = form.getAttribute('data-creation-operation');
  const scope = form.getAttribute('data-creation-scope');
  const sessionKey = form.getAttribute('data-creation-session');
  const windowObject = form.ownerDocument.defaultView || globalThis;
  if (!operationType || !scope || !sessionKey || typeof windowObject.fetch !== 'function') {
    refuseUnkeyedSubmit(form);
    return;
  }
  let session;
  try {
    session = creationOperationRegistry(windowObject).session(sessionKey, { operationType, scope });
  } catch {
    refuseUnkeyedSubmit(form);
    return;
  }
  const panel = ensurePanel(form);
  const successUrl = form.getAttribute('data-settings-creation-success') || form.getAttribute('action');
  const serialize = () => captureFormIntent(form, { FormData: windowObject.FormData, encoding: 'urlencoded' });
  // The form as the page rendered it, so a recovered operation whose
  // original values are gone can tell newer edits from an untouched form.
  let baseline = null;
  try { baseline = serialize(); } catch { baseline = null; }
  const draftDirty = () => {
    try { return !creationIntentsEqual(baseline, serialize()); } catch { return true; }
  };
  let retired = false;
  const go = (url) => {
    retired = true;
    windowObject.location.assign(url || successUrl);
  };
  const host = {
    serialize,
    requiresDiscovery: form.hasAttribute('data-creation-discover'),
    draftDirty,
    csrfToken: () => form.querySelector('[name="_csrf"]')?.value || '',
    // Called only while the form still holds exactly the submitted values:
    // the page refreshes the way the native success always did.
    onCreated: (payload) => {
      go(typeof payload?.redirect === 'string' ? payload.redirect : successUrl);
      return { refreshed: true };
    },
    formRetired: () => retired,
    // A newer draft is never thrown away by a refresh: the list is updated
    // by reloading the page only once nothing unsaved would be lost.
    refresh: () => {
      if (draftDirty()) return { refreshed: false };
      go(successUrl);
      return { refreshed: true };
    },
    reviewChanges: null,
    allowCreateAnother: false,
    resetDraft: () => {
      form.reset();
      clearFieldErrors(form);
      setStatus(form, '');
    },
    onRejected: (outcome, payload) => {
      const errors = outcome?.fields || payload?.errors || null;
      if (errors && Object.keys(errors).length > 0) showFieldErrors(form, errors);
      else {
        clearFieldErrors(form);
        setStatus(form, outcome?.message || payload?.message || '');
      }
    },
    onUnresolved: () => setStatus(form, ''),
    onUndispatched: (reason) => setStatus(form, UNDISPATCHED[reason] || UNDISPATCHED.issueFailed),
    render: (view) => renderCreationRecovery(panel, view, (id) => runCreationAction(session, id)),
  };
  session.attach(host);
  const rerender = () => { if (session.current) host.render(session.view()); };
  form.addEventListener('input', rerender);
  form.addEventListener('change', rerender);
  if (host.requiresDiscovery) session.discover().catch(() => {});

  let submitting = false;
  form.addEventListener('submit', async (event) => {
    event.preventDefault();
    if (submitting) return;
    submitting = true;
    form.setAttribute('aria-busy', 'true');
    setStatus(form, '');
    try {
      // session.submit() captures the intent synchronously, before any await.
      await session.submit();
    } catch {
      setStatus(form, UNDISPATCHED.issueFailed);
    } finally {
      submitting = false;
      form.removeAttribute('aria-busy');
      form.dispatchEvent(new windowObject.Event('settings-creation-settled'));
    }
  });
}

export function enhanceSettingsCreationForms(scope = globalThis.document) {
  const forms = [...(scope?.querySelectorAll?.(FORM) || [])];
  if (scope?.matches?.(FORM)) forms.unshift(scope);
  forms.forEach(bindForm);
}
