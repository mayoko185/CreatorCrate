// Notes Editor WP02: Markdown source preservation.
//
// Three values, kept apart:
// - The authoritative source: the Page's Markdown exactly as persisted, with its
//   own CRLF, CR or LF line endings. It reaches the client only through the
//   dialog's saved baseline (`script[type="application/json"]
//   [data-note-dialog-baseline]`, routes/notes.js buildNoteDialogBaselineJson),
//   whose JSON escapes keep every character; the textarea beside it cannot, as
//   HTML parsing and its value setter turn CR LF and CR into LF.
// - The editor baseline: that source with LF line endings, which is what a
//   source editor that normalizes line endings (CodeMirror) shows for it.
// - The current body: what the editor holds now.
//
// A body equal to its editor baseline is unchanged, however it got there (no
// edit, or edits undone), and its form then sends no `content` at all, so the
// server keeps the authoritative source untouched (POST /notes/:id). A changed
// body is sent exactly as the editor holds it, with LF line endings.

const NOTE_DIALOG_BASELINE_SELECTOR = '[data-note-dialog-baseline]';
const LINE_BREAK = /\r\n?/g;

/** The Markdown with every CR LF and lone CR as LF; nothing else changes. */
export function normalizeMarkdownLineEndings(markdown) {
  return String(markdown ?? '').replace(LINE_BREAK, '\n');
}

/**
 * Whether a body read from a line-ending-normalizing editor is the
 * authoritative source unchanged: equal to it, or to its LF form.
 */
export function markdownBodyUnchanged(body, authoritative) {
  if (typeof body !== 'string' || typeof authoritative !== 'string') return false;
  return body === authoritative || body === normalizeMarkdownLineEndings(authoritative);
}

/**
 * The authoritative source of a Notes form: its saved baseline's `content`,
 * read at the moment it is asked for (a confirmed save or a later read
 * replaces it), or null when the form has no readable one.
 */
export function readAuthoritativeMarkdown(form) {
  try {
    const value = JSON.parse(form?.querySelector?.(NOTE_DIALOG_BASELINE_SELECTOR)?.textContent || 'null');
    return value && typeof value === 'object' && typeof value.content === 'string' ? value.content : null;
  } catch {
    return null;
  }
}

/**
 * What a textarea rendered from this source holds once parsed: the HTML parser
 * drops one newline straight after `<textarea>`, and line endings are LF.
 */
export function textareaRenderOf(authoritative) {
  const normalized = normalizeMarkdownLineEndings(authoritative);
  return normalized.startsWith('\n') ? normalized.slice(1) : normalized;
}
