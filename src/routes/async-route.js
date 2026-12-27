/**
 * An async Express handler whose rejection reaches the error handler. Express
 * 4 forwards only what a handler throws synchronously; a rejection it is not
 * given would end the process.
 */
export function asyncRoute(handler) {
  return (req, res, next) => handler(req, res, next).catch(next);
}
