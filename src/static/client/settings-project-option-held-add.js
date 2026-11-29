const ADD_FORM = '[data-project-option-add-form]';

// The live keyed Add form whose draft still belongs to an unresolved
// submission (busy, unresolved or otherwise retained by its session). Any
// replacement of its editor region for another reason (a color change, a
// delete, a reorder, their refusals) carries this exact element, with its
// values, host, baseline and recovery panel, into the replacement instead of
// the fresh empty Add form. Memory only: nothing of the draft is stored.
const keyedAddSessions = new WeakMap();

export function registerKeyedProjectOptionAdd(form, session) {
  keyedAddSessions.set(form, session);
}

function heldAddForm(region) {
  const form = region?.querySelector?.(ADD_FORM);
  const session = form && keyedAddSessions.get(form);
  if (!session) return null;
  try {
    return session.busy() || session.retainsDraft() ? form : null;
  } catch {
    return form;
  }
}

// Call before `current` is replaced by `next` and before `next` is enhanced,
// so the fresh Add form is never bound to the same creation session.
export function carryHeldProjectOptionAdd(current, next) {
  const held = heldAddForm(current);
  const fresh = held ? next?.querySelector?.(ADD_FORM) : null;
  if (held && fresh) fresh.replaceWith(held);
}
