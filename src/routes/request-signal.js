/** A signal that aborts once the browser is gone before `res` was sent whole. */
export function requestSignal(res) {
  const abandoned = new AbortController();
  res.once('close', () => { if (!res.writableFinished) abandoned.abort(); });
  return abandoned.signal;
}
