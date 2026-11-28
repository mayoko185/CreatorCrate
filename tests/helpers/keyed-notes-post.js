// WP04A-4 — POST /notes requires a creation key (notes.page.create). Tests whose
// subject is not the key policy itself submit the way every maintained caller
// does: obtain the operation identity for the submitted parent first, then send
// the creation with it. `keyedNotesPost(agent)` is a drop-in for
// `agent.post('/notes')`: it records the request chain and, when awaited, issues
// a ticket for the body's own Book or Chapter (POST /creation-operations, with
// the body's CSRF token) and sends it as the native `_creationOperation` field.
// A body that names no single well-formed parent (or carries no CSRF token, or
// its own `_creationOperation`) is sent as written: that is the subject of the
// transport tests that use it.
//
// WP04A-F4: for a well-formed parent, an issuance that does not yield a
// usable key is never concealed by an unkeyed POST (which would surface as an
// unrelated 428). The only fallback is the ticket the latest rendered form
// held (CREATION_UNRESOLVED); any other refusal rejects with the issuance's
// own status and code (`error.issuance`).
const PAGE_TYPE = 'notes.page.create';

export class NotesPageIssuanceRefused extends Error {
  constructor(scope, response) {
    super(`Issuance for ${scope} was refused: ${response.status} ${response.body?.code ?? ''}`.trim());
    this.name = 'NotesPageIssuanceRefused';
    this.issuance = { scope, status: response.status, code: response.body?.code ?? null, body: response.body ?? null };
  }
}

function parentScope(body) {
  const hasChapter = Object.hasOwn(body, 'chapterId');
  const hasBook = Object.hasOwn(body, 'bookId');
  if (hasChapter === hasBook) return null;
  const value = String(hasChapter ? body.chapterId : body.bookId);
  return /^[1-9][0-9]*$/.test(value) ? `${hasChapter ? 'chapter' : 'book'}:${value}` : null;
}

// WP04A-F3: New Page issuance is exclusive per owner and parent. When an
// earlier request of this agent left a ticket unused for the parent (the one
// a native re-render held: retained or freshly prepared), issuance is
// refused (409 CREATION_UNRESOLVED) and the caller sends the ticket the
// latest form held, as the re-rendered native form would.
//
// WP04A-F5: only the latest rendered native response for a parent supplies
// that fallback. A ticket is consumed by the domain POST it travels with
// (whatever its outcome: created, refused, or uncertain), so sending one
// forgets it; the response may render the next one. A ticket is never
// cached at issuance, and a consumed one is never offered again, so a later
// issuance refusal is surfaced (NotesPageIssuanceRefused) rather than
// concealed behind a mismatching or unkeyed delivery. WP04A-F6: that holds
// for a ticket the caller supplies explicitly, too.
const renderedTickets = new WeakMap();

function ticketsOf(agent) {
  let byScope = renderedTickets.get(agent);
  if (!byScope) {
    byScope = new Map();
    renderedTickets.set(agent, byScope);
  }
  return byScope;
}

export async function issueNotesPageTicket(agent, csrf, scope) {
  const response = await agent.post('/creation-operations').set('Accept', 'application/json')
    .set('X-CSRF-Token', csrf).send({ operationType: PAGE_TYPE, scope });
  if (response.status === 201) return response.body.creation.ticket;
  const byScope = ticketsOf(agent);
  if (response.status === 409 && response.body?.code === 'CREATION_UNRESOLVED' && byScope.has(scope)) return byScope.get(scope);
  throw new NotesPageIssuanceRefused(scope, response);
}

export function keyedNotesPost(agent, url = '/notes') {
  const steps = [];
  let running = null;
  const run = async () => {
    const body = Object.assign({}, ...steps.filter(([kind]) => kind === 'send').map(([, value]) => value));
    const scope = typeof body === 'object' && body ? parentScope(body) : null;
    const explicit = Object.hasOwn(body, '_creationOperation');
    const ticket = scope && typeof body._csrf === 'string' && !explicit
      ? await issueNotesPageTicket(agent, body._csrf, scope) : null;
    // WP04A-F6: the ticket about to travel is consumed by this delivery,
    // whichever way it came: issued (or the rendered fallback) by the helper,
    // or supplied by the caller as `_creationOperation` (sent as written).
    // An issued ticket replaces whatever the scope cached; a supplied one
    // consumes only a cached entry holding that same ticket, never an
    // unrelated one.
    if (scope && ticket) ticketsOf(agent).delete(scope);
    if (explicit) {
      const outgoing = new Set([body._creationOperation].flat().filter((value) => typeof value === 'string'));
      for (const [cachedScope, cached] of ticketsOf(agent)) {
        if (outgoing.has(cached)) ticketsOf(agent).delete(cachedScope);
      }
    }
    const remember = (response) => {
      const rendered = typeof response?.text === 'string' ? response.text.match(/name="_creationOperation" value="([^"]+)"/)?.[1] : null;
      if (scope && rendered) ticketsOf(agent).set(scope, rendered);
      return response;
    };
    let request = agent.post(url);
    let keyed = false;
    for (const [kind, value] of steps) {
      if (kind === 'type') request = request.type(value);
      else if (kind === 'set') request = request.set(...value);
      else if (kind === 'send') {
        request = request.send(ticket && !keyed ? { ...value, _creationOperation: ticket } : value);
        keyed = true;
      } else if (kind === 'expect') request = request.expect(...value);
    }
    return request.then(remember, (error) => { remember(error?.response); throw error; });
  };
  const builder = {
    type(value) { steps.push(['type', value]); return builder; },
    set(...value) { steps.push(['set', value]); return builder; },
    send(value) { steps.push(['send', value]); return builder; },
    field(name, value) { steps.push(['send', { [name]: value }]); return builder; },
    expect(...value) { steps.push(['expect', value]); return builder; },
    then(resolve, reject) {
      running ??= run();
      return running.then(resolve, reject);
    },
  };
  return builder;
}
