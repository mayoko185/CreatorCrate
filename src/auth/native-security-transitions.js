// Live security transitions of the Rust-led connected composition
// (NAA-ARCH-02): enablement, disablement and password change, decided and
// durably committed by the native authentication owner, then adopted by the
// web frontend's application graph.
//
// Order. A mode transition first takes the application's replacement
// maintenance (the existing processing, upload and background-work
// protections); a refusal there is a definite precommit failure and nothing
// is asked of the owner. The owner then decides and commits on its own: no
// authentication transaction is held while this process waits for anything
// else. A committed transition is authoritative from that moment. Only then
// is the graph rebuilt for the new mode, under the maintenance already held.
//
// Failure. A committed transition is never reversed to keep the previous
// graph usable. Until the graph agrees with the owner, the previous graph
// admits nothing conflicting by itself: every request it serves is checked
// by the owner in its own mode (a disabled graph's visitor derivation is
// refused once authentication is enabled; an enabled graph's sessions are
// revoked by disablement). If adoption fails, or the outcome cannot be
// established, the composition refuses new requests (`blocked`) until an
// explicit restart; accepted work and protected settlement continue. An
// uncertain commitment is never repeated. Reading the owner's standing then
// establishes the present mode only, not whether this transition committed:
// a standing in the requested mode is adopted as the observed standing, and
// a standing that still reads the previous mode leaves the transition
// unresolved (it may yet have applied), so nothing claims that the previous
// configuration remains in effect.
//
// Outcomes. Definitive: `committed` (confirmed and adopted),
// `adoption_failed` (confirmed, not adopted: restart required), `refused`
// (with the owner's refusal), `conflict` (maintenance refused, nothing
// asked), `busy` (refused before anything was sent), `not_applied`,
// `no_session`. After an uncertain or lost answer: `observed_adopted` (the
// standing reads the requested mode, now adopted; whether this request made
// the change is not established), `observed_adoption_failed` (the standing
// reads the requested mode, not adopted: restart required), `unresolved`
// (the standing still reads the previous mode; nothing adopted), and
// `unresolved_blocked` (the standing could not be read: restart required).

import { NativeAuthorityUnavailableError } from './native-authority.js';

/**
 * @param {object} deps
 * @param {ReturnType<import('./native-authority.js').createNativeAuthority>} deps.authority
 * @param {() => boolean} deps.currentMode - whether the published graph is the enabled one
 * @param {() => Promise<{ release(): void }>} deps.beginReplacement - the context's maintenance
 * @param {(enabled: boolean, owner: object) => void} deps.adopt - rebuilds and publishes the graph
 * @param {(reason: string) => void} deps.block - refuses new requests until restart
 * @param {object} [deps.applicationLogger]
 */
export function createNativeSecurityTransitions({ authority, currentMode, beginReplacement, adopt, block, applicationLogger = null }) {
  let busy = false;

  function log(level, event, context) {
    try {
      applicationLogger?.[level]?.({
        kind: 'diagnostic', subsystem: 'authentication', event, message: 'Security transition outcome recorded.', context,
      });
    } catch {
      // Diagnostics never alter a transition.
    }
  }

  // Adopts `enabled` with the maintenance `owner` held; a failure blocks.
  // `observed`: the mode is the standing read after an uncertain answer, not
  // a confirmed commitment of this transition.
  function adoptOrBlock(enabled, owner, kind, { observed = false } = {}) {
    try {
      adopt(enabled, owner);
      if (observed) log('warn', 'auth.transition.observed_adopted', { kind, enabled });
      return observed ? { outcome: 'observed_adopted', enabled } : { outcome: 'committed' };
    } catch (error) {
      block(`${kind} ${observed ? 'appears in the authentication standing' : 'committed'} but the application could not adopt it`);
      log('error', 'auth.transition.adoption_failed', { kind, observed, errorName: error?.name ?? null });
      return observed ? { outcome: 'observed_adoption_failed', enabled } : { outcome: 'adoption_failed' };
    }
  }

  // A mode transition whose own outcome the owner did not confirm. Only the
  // present standing can be read: in the requested mode it is adopted as
  // observed; otherwise the transition stays unresolved.
  async function settleUncertain(kind, owner) {
    let standing;
    try {
      standing = await authority.standing();
    } catch {
      block(`${kind} could not be confirmed and the authentication standing could not be read`);
      log('error', 'auth.transition.unconfirmed', { kind });
      return { outcome: 'unresolved_blocked' };
    }
    if (standing.enabled !== (kind === 'enable')) {
      log('warn', 'auth.transition.unresolved', { kind });
      return { outcome: 'unresolved' };
    }
    if (standing.enabled === currentMode()) return { outcome: 'observed_adopted', enabled: standing.enabled };
    return adoptOrBlock(standing.enabled, owner, kind, { observed: true });
  }

  async function modeTransition(kind, decide) {
    if (busy) return { outcome: 'conflict' };
    busy = true;
    let owner = null;
    try {
      try {
        owner = await beginReplacement();
      } catch {
        return { outcome: 'conflict' };
      }
      const decided = await decide();
      if (decided.outcome === 'committed') return adoptOrBlock(kind === 'enable', owner, kind);
      // Awaited: `finally` releases the maintenance owner adoption needs.
      if (decided.outcome === 'uncertain') return await settleUncertain(kind, owner);
      return decided;
    } catch (error) {
      if (error instanceof NativeAuthorityUnavailableError && owner !== null) {
        // Refused by the session's bound before anything was sent: nothing
        // reached the owner, so nothing changed.
        if (error.code === 'busy') return { outcome: 'busy' };
        // Otherwise the request may have reached the owner.
        return await settleUncertain(kind, owner);
      }
      throw error;
    } finally {
      busy = false;
      owner?.release();
    }
  }

  return Object.freeze({
    /** Enables authentication with a new operator credential. */
    enable({ username, password, confirmation }) {
      return modeTransition('enable', () => authority.enable({ username, password, confirmation }));
    },

    /** Disables authentication, initiated and re-verified by the session `token` names. */
    disable(token, { username, current }) {
      return modeTransition('disable', () => authority.sessionTransition(token, 'disable', { username, current }));
    },

    /**
     * Changes the operator's password, initiated by the session `token`
     * names; the owner revokes every session. The mode is unchanged, so the
     * graph needs no adoption.
     */
    async changePassword(token, { current, next, confirmation }) {
      return authority.sessionTransition(token, 'password_change', { current, new: next, confirmation });
    },
  });
}
