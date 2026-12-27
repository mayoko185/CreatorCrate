import { CatalogueChangeError } from '../native/catalogue-changes.js';
import {
  getPageDefaultOptionCatalogue,
  PageDefaultValidationError,
  PAGE_DEFAULT_DEFINITIONS,
  presentSubmittedPageDefaults,
} from '../services/page-defaults-service.js';

function getPageDefaultDefinition(page) {
  const definition = typeof page === 'string' && Object.hasOwn(PAGE_DEFAULT_DEFINITIONS, page)
    ? PAGE_DEFAULT_DEFINITIONS[page]
    : null;
  if (!definition) {
    throw new Error(`Page "${page}" is not supported.`);
  }
  return definition;
}

// A multivalue field's checked options. A non-JSON form post carries one
// checked option as a plain string (several as an array), so a non-'all'
// scalar is a one-value selection; 'all' and anything absent stay empty,
// which the dropdown renders as the unrestricted state.
function toSelectedValues(value) {
  if (Array.isArray(value)) return value;
  return typeof value === 'string' && value !== '' && value !== 'all' ? [value] : [];
}

function hasOptionCatalogues(optionCatalogues) {
  return Boolean(optionCatalogues && typeof optionCatalogues === 'object'
    && Object.keys(optionCatalogues).length > 0);
}

export function buildPageDefaultsDialogModel({
  pageDefaultsService,
  page,
  labels,
  submittedValues = null,
  errors = {},
  optionCatalogues = {},
} = {}) {
  const pageDefinition = getPageDefaultDefinition(page);
  const values = submittedValues || (hasOptionCatalogues(optionCatalogues)
    ? pageDefaultsService.resolvePageDefaults(page, {}, optionCatalogues)
    : pageDefaultsService.resolvePageDefaults(page));
  const fields = Object.keys(pageDefinition).map((option) => {
    const definition = pageDefinition[option];
    const optionCatalogue = getPageDefaultOptionCatalogue(definition, optionCatalogues?.[option]);
    const value = values?.[option];
    const error = errors[option] || null;
    const multi = definition.multi === true;
    const renderedOptionCatalogue = multi
      ? optionCatalogue.filter((candidate) => candidate.value !== 'all')
      : optionCatalogue;
    // A multivalue field's empty selection means the unrestricted 'all'
    // value, so its summary reuses that option's own label ("All active").
    const allCandidate = optionCatalogue.find((candidate) => candidate.value === 'all');
    const emptySummary = multi
      ? (allCandidate?.label ?? labels.options[option]?.all ?? null)
      : null;
    const showSubmittedValue = Boolean(
      !multi && error && typeof value === 'string'
        && !optionCatalogue.some((candidate) => candidate.value === value)
    );

    return {
      id: `${page}-default-${option}`,
      name: option,
      label: labels.fields[option],
      selectedValue: value,
      ...(multi
        ? { multi: true, selectedValues: toSelectedValues(value), emptySummary }
        : {}),
      options: renderedOptionCatalogue.map((candidate) => ({
        value: candidate.value,
        label: candidate.label ?? labels.options[option]?.[candidate.value] ?? candidate.value,
      })),
      error,
      showSubmittedValue,
      submittedOptionValue: showSubmittedValue ? value : null,
      submittedDisplayValue: showSubmittedValue ? value : null,
    };
  });

  return { fields };
}

/**
 * How a change that threw is told: `failed` with `message` where nothing was
 * changed, or `unknown` where Core could not establish what it did, which is
 * never told as failed.
 */
export function describeChangeFailure(err, message) {
  return err instanceof CatalogueChangeError && err.disposition === 'uncertain'
    ? { result: 'unknown', message: err.message }
    : { result: 'failed', message };
}

// Whether a change was committed, as its acknowledgement tells it: null while
// that is unknown.
export function committedOf(result) {
  return result === 'unknown' ? null : result === 'committed';
}

// `onValidationError`, `handleSaveError` and `enhancedSuccessPayload` may be
// asynchronous. Callers need not await the answer: whatever fails goes to
// `next`, as what a synchronous handler throws does.
export function handlePageDefaultsPost(req, res, next, options) {
  return answerPageDefaultsPost(req, res, next, options).catch(next);
}

async function answerPageDefaultsPost(req, res, next, {
  pageDefaultsService,
  page,
  successMessage,
  saveErrorMessage,
  onValidationError,
  onSuccess,
  validateSubmission = null,
  // Saves the submitted values and resolves with what Core committed; by
  // default the page's Global defaults. Core checks them and refuses them all
  // for one it does not support.
  save = ({ submittedValues }) => pageDefaultsService.savePageDefaults(page, submittedValues),
  // Optional extra fields for the JSON acknowledgement, read after the save
  // committed (for example authoritative saved-state metadata). A failure
  // here never turns a committed save into a reported "no changes" error.
  enhancedSuccessPayload = null,
  // Optional request-correlated acknowledgement fields for every JSON answer
  // this handler produces ({ outcome: 'invalid' | 'failed' | 'unknown' |
  // 'committed', saved }, `saved` only once committed). Inert unless a caller
  // supplies it.
  enhancedOperationPayload = null,
  // Optional handler for an error of the save, which wrote nothing or whose
  // outcome is unknown. Returning true means the caller answered the request.
  handleSaveError = null,
} = {}) {
  const pageDefinition = getPageDefaultDefinition(page);
  const rawBody = req.body && typeof req.body === 'object' ? req.body : {};
  const submittedValues = Object.fromEntries(
    Object.keys(pageDefinition).map((option) => [
      option,
      pageDefinition[option].multi === true && rawBody[option] === undefined
        ? 'all'
        : rawBody[option],
    ])
  );
  const enhanced = String(req.get?.('Accept') || '').toLowerCase().includes('application/json');
  let submission;
  let saved;
  const operationPayload = (outcome) => {
    if (typeof enhancedOperationPayload !== 'function') return {};
    try {
      return enhancedOperationPayload({ outcome, saved }) || {};
    } catch {
      return {};
    }
  };

  try {
    submission = typeof validateSubmission === 'function'
      ? await validateSubmission({ rawBody, submittedValues })
      : undefined;
    saved = await save({ submittedValues, submission });
  } catch (err) {
    if (err instanceof PageDefaultValidationError) {
      const errors = err.errors || {};
      if (enhanced) {
        res.status(422).json({
          ...operationPayload('invalid'),
          status: 'error',
          errors,
          values: submittedValues,
        });
        return;
      }
      await onValidationError({ submittedValues, errors, submission });
      return;
    }
    if (typeof handleSaveError === 'function' && await handleSaveError({ err, enhanced, submittedValues }) === true) return;
    if (enhanced) {
      const { result, message } = describeChangeFailure(err, saveErrorMessage);
      res.status(500).json({ ...operationPayload(result), status: 'error', message });
      return;
    }
    next(err);
    return;
  }

  // A form that saved more than its page's defaults tells the rest itself.
  const savedValues = { ...presentSubmittedPageDefaults(page, submittedValues), ...saved?.values };
  if (enhanced) {
    let extra = {};
    if (typeof enhancedSuccessPayload === 'function') {
      try {
        extra = await enhancedSuccessPayload() || {};
      } catch {
        // The save committed; only the follow-up read failed. Report the
        // acknowledged values without claiming authoritative metadata.
        extra = { authorityUnavailable: true };
      }
    }
    res.json({
      ...extra,
      ...operationPayload('committed'),
      status: 'success',
      message: successMessage,
      values: savedValues,
    });
    return;
  }

  await onSuccess({ savedValues });
}
