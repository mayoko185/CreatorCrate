// The application context's admitted HTTP work (L4-R4 HTTP admission). A
// request admitted here holds the application's work lifetime until both its
// response has closed and every promise its handlers returned, or that route
// code retained for it, has settled. HTTP delivery ending, whether the
// response finished or the client disconnected, therefore never ends the work
// of a handler still awaiting something, such as a primary-image selection
// that probes a Krita source before its transaction.
//
// Retirement closes admission first. Work admitted before then continues and
// is awaited, never cancelled, abandoned or reported settled here. Nothing
// here bounds that wait: the enclosing lifecycle's deadline (RET-01 under the
// native host, which kills a frontend that has not ended by its drain)
// governs it. Bookkeeping is one counter and the waiters of one retirement.

const ADMITTED = Symbol('creatorcrate.admittedRequestWork');
const TRACKED = Symbol('creatorcrate.admittedHandler');

function isThenable(value) {
  return value !== null
    && (typeof value === 'object' || typeof value === 'function')
    && typeof value.then === 'function';
}

export function createAdmittedRequestWork() {
  let outstanding = 0;
  let closed = false;
  let waiters = [];

  function hold() {
    outstanding += 1;
    let held = true;
    return () => {
      if (!held) return;
      held = false;
      outstanding -= 1;
      if (outstanding === 0 && waiters.length > 0) {
        const settled = waiters;
        waiters = [];
        for (const resolve of settled) resolve();
      }
    };
  }

  return Object.freeze({
    /**
     * Admits `req`, holding the work lifetime until `res` closes; false once
     * admission is closed, when nothing is held.
     */
    admit(req, res) {
      if (closed) return false;
      req[ADMITTED] = hold;
      res.once('close', hold());
      return true;
    },
    /** Refuses every later admission; admitted work is unaffected. */
    close() {
      closed = true;
    },
    get closed() {
      return closed;
    },
    get outstanding() {
      return outstanding;
    },
    /** Resolves once no admitted work remains. */
    waitForIdle() {
      if (outstanding === 0) return Promise.resolve();
      return new Promise((resolve) => { waiters.push(resolve); });
    },
  });
}

/**
 * Keeps `work` (a promise of `req`'s handling that its handler does not
 * return, such as a detached page render) within `req`'s admitted work until
 * it settles, and returns it unchanged. A rejection nobody handles stays
 * unhandled, as it would have been.
 */
export function retainAdmittedWork(req, work) {
  const hold = req?.[ADMITTED];
  if (!hold || !isThenable(work)) return work;
  const release = hold();
  Promise.resolve(work).then(release, (error) => {
    release();
    throw error;
  });
  return work;
}

function trackLayer(layer) {
  if (layer.route) {
    for (const routeLayer of layer.route.stack) trackLayer(routeLayer);
    return;
  }
  const handle = layer.handle;
  if (typeof handle !== 'function' || handle[TRACKED]) return;
  if (Array.isArray(handle.stack)) {
    for (const routerLayer of handle.stack) trackLayer(routerLayer);
    return;
  }
  // Express tells error handlers from request handlers by arity alone.
  const tracked = handle.length === 4
    ? function trackedErrorHandler(err, req, res, next) {
      return retainAdmittedWork(req, handle.call(this, err, req, res, next));
    }
    : function trackedHandler(req, res, next) {
      return retainAdmittedWork(req, handle.call(this, req, res, next));
    };
  tracked[TRACKED] = true;
  layer.handle = tracked;
}

/**
 * Retains every promise a middleware, route or error handler of the Express
 * 4 application `app` returns within its request's admitted work. Express 4
 * ignores those promises, so without this an async handler's continuation
 * outlives the HTTP delivery that admitted it unaccounted. It walks the
 * application's own router (`app._router`) and the routers and routes
 * mounted on it, once, after the graph is built.
 */
export function trackAdmittedHandlers(app) {
  const router = app?._router;
  if (!router || !Array.isArray(router.stack)) return app;
  for (const layer of router.stack) trackLayer(layer);
  return app;
}
