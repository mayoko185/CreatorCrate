import { enhancePreview, enhancePreviewMedia } from './preview.js';
import {
  isEnhancementBound,
  liveRegionDocument,
  markEnhancementBound,
  setHidden,
} from './dom.js';
import {
  ASSET_SELECTION_FORM_SELECTOR,
  updateAssetSelectionState,
} from './asset-ordering.js';

const PROJECT_ASSET_CATEGORY_FILTER_SELECTOR = '[data-asset-category-filter]';
const ASSET_VIEWER_FILTER_DISCLOSURE_SELECTOR = '[data-asset-viewer-filter-disclosure]';
export const CC_DROPDOWN_SELECTOR = '[data-cc-dropdown]';
const CC_DROPDOWN_SEARCH_SELECTOR = '[data-cc-dropdown-search]';
const CC_DROPDOWN_OPTION_LIST_SELECTOR = '[data-cc-dropdown-option-list]';
const CC_DROPDOWN_NO_RESULTS_SELECTOR = '[data-cc-dropdown-no-results]';
const ASSET_VIEWER_FILTER_SINGLE_SELECT_SELECTOR = '[data-asset-viewer-filter-single-select]';
const ASSET_VIEWER_FILTER_MULTI_SELECT_SELECTOR = '[data-asset-viewer-filter-multi-select]';
const ASSET_VIEWER_FILTER_SINGLE_SELECT_SUMMARY_SELECTOR = '.asset-filter-multiselect-summary-current';
const CC_DROPDOWN_CURRENT_SUMMARY_SELECTOR = '[data-cc-dropdown-summary-current]';
const CC_DROPDOWN_NATIVE_SELECT_SELECTOR = '[data-cc-dropdown-native-select]';
const CC_DROPDOWN_SUMMARY_WIDTH_SELECTOR = '.asset-filter-multiselect-summary-width';
const SCROLLABLE_CATEGORY_DIALOG_BODY_CLASS = 'project-asset-category-management-dialog-body';
const PROJECT_EDIT_DIALOG_BODY_CLASS = 'project-edit-dialog-body';
// Filters & Defaults (WP7 hook): its body scrolls, so open panels use the fixed overlay.
const FILTERS_DEFAULTS_DIALOG_BODY_CLASS = 'filters-defaults-dialog-body';
const CC_DROPDOWN_PANEL_SELECTOR = '.asset-filter-multiselect-panel';
const CC_DROPDOWN_OVERLAY_ATTRIBUTE = 'data-cc-dropdown-overlay';
const CC_DROPDOWN_OVERLAY_STATE = '__creatorCrateDropdownOverlayState';
const CC_DROPDOWN_OPTION_SEQUENCE = '__creatorCrateDropdownOptionSequence';
const CC_DROPDOWN_VIEWPORT_GUTTER = 8;
const CC_DROPDOWN_PANEL_GAP = 4;

function isScrollableDialogBody(dialogBody) {
  return Boolean(
    dialogBody?.classList?.contains?.(SCROLLABLE_CATEGORY_DIALOG_BODY_CLASS)
      || dialogBody?.classList?.contains?.(PROJECT_EDIT_DIALOG_BODY_CLASS)
      || dialogBody?.classList?.contains?.(FILTERS_DEFAULTS_DIALOG_BODY_CLASS)
      || dialogBody?.classList?.contains?.('processing-dialog-body')
      || dialogBody?.classList?.contains?.('processing-manage-body'),
  );
}

function captureDialogBodyScroll(disclosure) {
  const dialogBody = disclosure?.closest?.('.app-dialog-body');
  if (!dialogBody) return null;
  const scrollTop = Number(dialogBody.scrollTop) || 0;
  const scrollLeft = Number(dialogBody.scrollLeft) || 0;
  return { dialogBody, scrollTop, scrollLeft };
}

function restoreDialogBodyScroll(target) {
  const state = target?.__creatorCrateDropdownScrollState;
  if (state?.dialogBody && state.dialogBody.isConnected) {
    state.dialogBody.scrollTop = state.scrollTop;
    state.dialogBody.scrollLeft = state.scrollLeft;
  }
  if (target) target.__creatorCrateDropdownScrollState = null;
}

function dropdownPanelStyleSet(panel, property, value) {
  const style = panel?.style;
  if (!style) return false;
  if (typeof style.setProperty === 'function') style.setProperty(property, value);
  else style[property === 'max-height' ? 'maxHeight' : property === 'min-width' ? 'minWidth' : property] = value;
  return true;
}

function dropdownPanelStyleRemove(panel, property) {
  const style = panel?.style;
  if (!style) return;
  if (typeof style.removeProperty === 'function') style.removeProperty(property);
  else delete style[property === 'max-height' ? 'maxHeight' : property === 'min-width' ? 'minWidth' : property];
}

function cleanupScrollableDropdownPositioning(dropdown, { restoreScroll = true } = {}) {
  const state = dropdown?.[CC_DROPDOWN_OVERLAY_STATE];
  if (state) {
    state.body?.removeEventListener?.('scroll', dropdown.__creatorCrateDropdownRecordScroll);
    state.viewport?.removeEventListener?.('resize', state.reposition);
    state.viewport?.removeEventListener?.('scroll', state.reposition, true);
    state.observer?.disconnect();
    state.layoutObserver?.disconnect();
    state.resizeObserver?.disconnect();
    if (state.layoutFrame !== null && state.layoutFrame !== undefined) {
      state.viewport?.cancelAnimationFrame?.(state.layoutFrame);
    }
    if (restoreScroll && state.body) {
      state.body.scrollTop = state.lastScrollTop ?? state.body.scrollTop;
    }
    delete dropdown[CC_DROPDOWN_OVERLAY_STATE];
    delete dropdown.__creatorCrateDropdownRecordScroll;
  }

  resetDropdownPanelOverlay(dropdown?.querySelector?.(CC_DROPDOWN_PANEL_SELECTOR));
}

function resetDropdownPanelOverlay(panel) {
  if (!panel) return;
  delete panel.__creatorCrateDropdownTriggerWidth;
  delete panel.__creatorCrateDropdownPlacement;
  panel.removeAttribute?.(CC_DROPDOWN_OVERLAY_ATTRIBUTE);
  ['position', 'left', 'top', 'width', 'min-width', 'max-height'].forEach((property) => {
    dropdownPanelStyleRemove(panel, property);
  });
}

function dropdownViewport(dropdown) {
  const document = dropdown?.ownerDocument || globalThis.document;
  const viewport = document?.defaultView || globalThis;
  // clientWidth excludes a classic vertical scrollbar (and its stable gutter); innerWidth does not.
  const width = Number(document?.documentElement?.clientWidth) || Number(viewport?.innerWidth) || 0;
  const height = Number(viewport?.innerHeight) || Number(document?.documentElement?.clientHeight) || 0;
  return { viewport, width, height };
}

/*
 * Everything a placement depends on: the trigger box, the usable viewport and
 * the panel's content height. A reposition request whose inputs match the
 * last placement changes nothing, so it does no style writes (scrolling the
 * panel itself, or a layout notification that did not move the trigger).
 */
function dropdownPlacementSignature(dropdown) {
  const rect = dropdown?.querySelector?.('summary')?.getBoundingClientRect?.();
  const panel = dropdown?.querySelector?.(CC_DROPDOWN_PANEL_SELECTOR);
  const { width, height } = dropdownViewport(dropdown);
  if (!rect) return null;
  return [rect.left, rect.top, rect.bottom, rect.width, width, height, Number(panel?.scrollHeight) || 0]
    .map((value) => Number(value)).join(',');
}

function positionScrollableCategoryDropdown(dropdown, dialogBody) {
  if (!dropdown || dropdown.open !== true
    || (!dropdown.hasAttribute?.('data-cc-viewport-disclosure') && !isScrollableDialogBody(dialogBody))) return false;

  const summary = dropdown.querySelector?.('summary');
  const panel = dropdown.querySelector?.(CC_DROPDOWN_PANEL_SELECTOR);
  // A trigger resized since the last placement (e.g. across a breakpoint) needs the in-flow
  // panel width again; the previous fixed width would otherwise outlive a wider trigger.
  const placedTriggerWidth = panel?.__creatorCrateDropdownTriggerWidth;
  const remeasure = placedTriggerWidth !== undefined
    && placedTriggerWidth !== Number(summary?.getBoundingClientRect?.()?.width);
  // A placed panel keeps its fixed width, but its height cap is measured again so a trigger
  // that moved (into more or less space) gets the cap of its new position, not its old one.
  const replace = !remeasure && panel?.hasAttribute?.(CC_DROPDOWN_OVERLAY_ATTRIBUTE) === true;
  const panelScrollTop = remeasure || replace ? panel.scrollTop : 0;
  if (remeasure) resetDropdownPanelOverlay(panel);
  else if (replace) dropdownPanelStyleRemove(panel, 'max-height');
  const summaryRect = summary?.getBoundingClientRect?.();
  const panelRect = panel?.getBoundingClientRect?.();
  const { width: viewportWidth, height: viewportHeight } = dropdownViewport(dropdown);
  if (!summaryRect || !panelRect || viewportWidth <= 0 || viewportHeight <= 0) return false;

  const triggerLeft = Number(summaryRect.left);
  const triggerTop = Number(summaryRect.top);
  const triggerBottom = Number(summaryRect.bottom);
  const triggerWidth = Number(summaryRect.width) || Number(summaryRect.right) - triggerLeft;
  if (![triggerLeft, triggerTop, triggerBottom, triggerWidth].every(Number.isFinite)) return false;
  if (triggerBottom <= CC_DROPDOWN_VIEWPORT_GUTTER || triggerTop >= viewportHeight - CC_DROPDOWN_VIEWPORT_GUTTER) {
    return false;
  }

  const initialPanelWidth = Number(panelRect.width);
  const cssMaxPanelWidth = Number.parseFloat(
    dropdown.ownerDocument?.defaultView?.getComputedStyle?.(panel)?.maxWidth,
  );
  const viewportMaxPanelWidth = viewportWidth - (CC_DROPDOWN_VIEWPORT_GUTTER * 2);
  const maxPanelWidth = Math.min(
    viewportMaxPanelWidth,
    Math.max(
      triggerWidth,
      Number.isFinite(cssMaxPanelWidth) ? cssMaxPanelWidth : viewportMaxPanelWidth,
    ),
  );
  const panelWidth = Math.min(
    maxPanelWidth,
    Math.max(1, initialPanelWidth || triggerWidth),
  );
  if (!dropdownPanelStyleSet(panel, 'position', 'fixed')
    || !dropdownPanelStyleSet(panel, 'left', '0px')
    || !dropdownPanelStyleSet(panel, 'top', '0px')
    || !dropdownPanelStyleSet(panel, 'width', `${panelWidth}px`)
    || !dropdownPanelStyleSet(panel, 'min-width', '0px')) {
    return false;
  }
  panel.setAttribute?.(CC_DROPDOWN_OVERLAY_ATTRIBUTE, '');

  const positionedPanelRect = panel.getBoundingClientRect?.() || panelRect;
  const naturalPanelHeight = Number(positionedPanelRect.height) || Number(panelRect.height) || 0;
  // The gap counts against the space, so the viewport clamp below never pushes a full-height
  // panel back over its own trigger.
  const spaceBelow = Math.max(1, viewportHeight - triggerBottom - CC_DROPDOWN_PANEL_GAP - CC_DROPDOWN_VIEWPORT_GUTTER);
  const spaceAbove = Math.max(1, triggerTop - CC_DROPDOWN_PANEL_GAP - CC_DROPDOWN_VIEWPORT_GUTTER);
  const opensAbove = naturalPanelHeight > spaceBelow && spaceAbove > spaceBelow;
  const availableHeight = opensAbove ? spaceAbove : spaceBelow;
  const maxPanelHeight = Math.max(1, Math.min(naturalPanelHeight || availableHeight, availableHeight));
  dropdownPanelStyleSet(panel, 'max-height', `${maxPanelHeight}px`);
  if (panelScrollTop) panel.scrollTop = panelScrollTop;

  const finalPanelRect = panel.getBoundingClientRect?.() || positionedPanelRect;
  const renderedPanelHeight = Number(finalPanelRect.height) || maxPanelHeight;
  const left = Math.max(
    CC_DROPDOWN_VIEWPORT_GUTTER,
    Math.min(triggerLeft, viewportWidth - CC_DROPDOWN_VIEWPORT_GUTTER - panelWidth),
  );
  let top = opensAbove
    ? triggerTop - CC_DROPDOWN_PANEL_GAP - renderedPanelHeight
    : triggerBottom + CC_DROPDOWN_PANEL_GAP;
  top = Math.max(
    CC_DROPDOWN_VIEWPORT_GUTTER,
    Math.min(top, viewportHeight - CC_DROPDOWN_VIEWPORT_GUTTER - renderedPanelHeight),
  );
  dropdownPanelStyleSet(panel, 'left', `${left}px`);
  dropdownPanelStyleSet(panel, 'top', `${top}px`);
  panel.__creatorCrateDropdownTriggerWidth = triggerWidth;
  panel.__creatorCrateDropdownPlacement = dropdownPlacementSignature(dropdown);
  return true;
}

// The element whose content changes can move an open dialog dropdown's trigger: the whole
// dialog (a notice is inserted before its forms; fields are shown and hidden by attribute).
function dropdownLayoutRoot(dropdown, dialogBody) {
  if (dialogBody === dropdown?.ownerDocument?.documentElement) return dialogBody;
  return dialogBody?.closest?.('[data-app-dialog]') || dialogBody?.closest?.('dialog') || dialogBody;
}

function bindScrollableCategoryDropdownPositioning(dropdown, dialogBody) {
  const currentState = dropdown?.[CC_DROPDOWN_OVERLAY_STATE];
  if (currentState?.body === dialogBody) return;
  cleanupScrollableDropdownPositioning(dropdown);

  const { viewport } = dropdownViewport(dropdown);
  let lastScrollTop = Number(dialogBody.scrollTop) || 0;
  const reposition = () => {
    if (dropdown.open !== true || dropdown.isConnected === false) {
      cleanupScrollableDropdownPositioning(dropdown);
      return;
    }
    lastScrollTop = Number(dialogBody.scrollTop) || 0;
    const placement = dropdown.querySelector?.(CC_DROPDOWN_PANEL_SELECTOR)?.__creatorCrateDropdownPlacement;
    if (placement && placement === dropdownPlacementSignature(dropdown)) return;
    if (positionScrollableCategoryDropdown(dropdown, dialogBody)) return;
    dropdown.open = false;
    dropdown.removeAttribute?.('open');
    cleanupScrollableDropdownPositioning(dropdown);
    dropdown.querySelector?.('summary')?.focus?.({ preventScroll: true });
    restoreDialogBodyScroll(dropdown);
  };

  const recordScroll = () => {
    lastScrollTop = Number(dialogBody.scrollTop) || 0;
  };

  dialogBody.addEventListener?.('scroll', recordScroll, { passive: true });
  viewport?.addEventListener?.('resize', reposition);
  viewport?.addEventListener?.('scroll', reposition, true);
  dropdown.__creatorCrateDropdownRecordScroll = recordScroll;
  const state = {
    body: dialogBody,
    viewport,
    reposition,
    layoutFrame: null,
    get lastScrollTop() { return lastScrollTop; },
  };
  dropdown[CC_DROPDOWN_OVERLAY_STATE] = state;

  /*
   * Content changes can move the trigger without a scroll, a viewport resize or a change to
   * the trigger's own size (a Retry notice inserted above it, a field above it shown or
   * hidden). Those notifications coalesce into one placement per frame, through the same
   * reposition (and its placement guard), and stop with the state's cleanup.
   */
  const scheduleLayoutReposition = () => {
    if (dropdown[CC_DROPDOWN_OVERLAY_STATE] !== state || state.layoutFrame !== null) return;
    if (typeof viewport?.requestAnimationFrame !== 'function') {
      reposition();
      return;
    }
    state.layoutFrame = viewport.requestAnimationFrame(() => {
      state.layoutFrame = null;
      if (dropdown[CC_DROPDOWN_OVERLAY_STATE] === state) reposition();
    });
  };
  const viewportDisclosure = dropdown.hasAttribute?.('data-cc-viewport-disclosure');
  if (viewportDisclosure && viewport?.MutationObserver) {
    const observer = new viewport.MutationObserver(() => {
      if (!dropdown.isConnected) {
        dropdown.open = false;
        cleanupScrollableDropdownPositioning(dropdown);
        return;
      }
      scheduleLayoutReposition();
    });
    observer.observe(dropdown.ownerDocument.documentElement, { childList: true, subtree: true });
    state.observer = observer;
  }
  const layoutRoot = dropdownLayoutRoot(dropdown, dialogBody);
  const panel = dropdown.querySelector?.(CC_DROPDOWN_PANEL_SELECTOR);
  if (!viewportDisclosure && layoutRoot && viewport?.MutationObserver) {
    const layoutObserver = new viewport.MutationObserver((records) => {
      // The panel's own placement styles are this code's writes, not a layout change.
      if (records.every((record) => record.type === 'attributes' && record.target === panel)) return;
      scheduleLayoutReposition();
    });
    layoutObserver.observe(layoutRoot, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: ['hidden', 'class', 'style', 'open'],
    });
    state.layoutObserver = layoutObserver;
  }
  if (viewport?.ResizeObserver) {
    const resizeObserver = new viewport.ResizeObserver(scheduleLayoutReposition);
    const summary = dropdown.querySelector?.('summary');
    if (summary) resizeObserver.observe(summary);
    if (!viewportDisclosure && layoutRoot) resizeObserver.observe(layoutRoot);
    state.resizeObserver = resizeObserver;
  }
}

function closeScrollableCategoryDropdown(dropdown, restoreFocus = false) {
  dropdown.open = false;
  dropdown.removeAttribute?.('open');
  cleanupScrollableDropdownPositioning(dropdown);
  if (restoreFocus) dropdown.querySelector?.('summary')?.focus?.({ preventScroll: true });
  restoreDialogBodyScroll(dropdown);
}

export function cleanupScrollableCategoryDialogDropdowns(dialog) {
  const dialogBody = Array.from(dialog?.querySelectorAll?.('.app-dialog-body') || [])
    .find((candidate) => isScrollableDialogBody(candidate));
  if (!dialogBody) return;
  Array.from(dialogBody.querySelectorAll?.(CC_DROPDOWN_SELECTOR) || []).forEach((dropdown) => {
    if (dropdown.open === true) {
      dropdown.open = false;
      dropdown.removeAttribute?.('open');
    }
    cleanupScrollableDropdownPositioning(dropdown);
  });
  dialogBody.classList?.remove?.('cc-dropdown-dialog-open');
  dialogBody.closest?.('.app-dialog-card')?.classList?.remove?.('cc-dropdown-dialog-open');
}

export function updateAssetViewerFilterDisclosureState(disclosure) {
  disclosure?.querySelector?.('summary')?.setAttribute?.('aria-expanded', String(disclosure.open === true));
  if (disclosure?.hasAttribute?.('data-cc-viewport-disclosure')) {
    if (disclosure.open) {
      const body = disclosure.ownerDocument.documentElement;
      bindScrollableCategoryDropdownPositioning(disclosure, body);
      if (!positionScrollableCategoryDropdown(disclosure, body)) closeScrollableCategoryDropdown(disclosure, true);
    } else {
      const wasPositioned = Boolean(disclosure[CC_DROPDOWN_OVERLAY_STATE]);
      cleanupScrollableDropdownPositioning(disclosure, { restoreScroll: false });
      if (wasPositioned && disclosure.isConnected && (disclosure.ownerDocument.activeElement === disclosure.ownerDocument.body
        || (disclosure.contains(disclosure.ownerDocument.activeElement)
          && disclosure.ownerDocument.activeElement !== disclosure.querySelector('summary')))) {
        disclosure.querySelector('summary')?.focus({ preventScroll: true });
      }
    }
    return;
  }
  const dialogBody = disclosure?.closest?.('.app-dialog-body');
  if (!dialogBody) return;

  const dialog = dialogBody.closest?.('[data-app-dialog]');
  const panel = disclosure?.querySelector?.(CC_DROPDOWN_PANEL_SELECTOR);
  if (isScrollableDialogBody(dialogBody)) {
    dialogBody.classList?.remove?.('cc-dropdown-dialog-open');
    dialogBody.closest?.('.app-dialog-card')?.classList?.remove?.('cc-dropdown-dialog-open');
    if (!panel) return;
    if (disclosure.open === true) {
      disclosure.__creatorCrateDropdownScrollState = captureDialogBodyScroll(disclosure);
      bindScrollableCategoryDropdownPositioning(disclosure, dialogBody);
      if (!positionScrollableCategoryDropdown(disclosure, dialogBody)) {
        closeScrollableCategoryDropdown(disclosure);
        return;
      }
    } else {
      cleanupScrollableDropdownPositioning(disclosure, { restoreScroll: false });
      restoreDialogBodyScroll(disclosure);
    }
    return;
  }

  const hasOpenDropdown = Boolean(dialog?.querySelector?.(`${CC_DROPDOWN_SELECTOR}[open]`));
  dialogBody.classList?.toggle?.('cc-dropdown-dialog-open', hasOpenDropdown);
  dialogBody.closest?.('.app-dialog-card')?.classList?.toggle?.('cc-dropdown-dialog-open', hasOpenDropdown);
}

function isAssetViewerFilterSingleSelect(disclosure) {
  return Object.hasOwn(disclosure?.dataset || {}, 'assetViewerFilterSingleSelect');
}

function isAssetViewerFilterMultiSelect(disclosure) {
  return Object.hasOwn(disclosure?.dataset || {}, 'assetViewerFilterMultiSelect');
}

function assetViewerFilterSingleSelectLabel(input) {
  const labelText = String(input?.closest?.('label')?.textContent || '').trim().replace(/\s+/g, ' ');
  return labelText || String(input?.value ?? '').trim();
}

function assetViewerFilterMultiSelectLabel(input) {
  return String(input?.closest?.('label')?.textContent || '').trim().replace(/\s+/g, ' ');
}

function updateAssetViewerFilterSingleSelectSummary(disclosure) {
  if (!isAssetViewerFilterSingleSelect(disclosure)) return;

  const selectedInput = disclosure.querySelector?.('input[type="radio"]:checked');
  const selectedLabel = assetViewerFilterSingleSelectLabel(selectedInput);
  if (!selectedInput || selectedLabel === '') return;

  const currentSummary = disclosure.querySelector?.(ASSET_VIEWER_FILTER_SINGLE_SELECT_SUMMARY_SELECTOR);
  if (currentSummary) currentSummary.textContent = selectedLabel;

  const summary = disclosure.querySelector?.('summary');
  const ariaLabel = summary?.getAttribute?.('aria-label');
  if (typeof ariaLabel !== 'string' || ariaLabel === '') return;

  const separator = ariaLabel.indexOf(':');
  summary.setAttribute(
    'aria-label',
    separator >= 0 ? `${ariaLabel.slice(0, separator + 1)} ${selectedLabel}` : selectedLabel,
  );
}

function updateAssetViewerFilterMultiSelectSummary(disclosure) {
  if (!isAssetViewerFilterMultiSelect(disclosure)) return;

  const inputs = Array.from(disclosure.querySelectorAll?.('input[type="checkbox"]') || []);
  const selectedInputs = inputs.filter((input) => input.checked);
  const summary = disclosure.querySelector?.('summary');
  const currentSummary = disclosure.querySelector?.(ASSET_VIEWER_FILTER_SINGLE_SELECT_SUMMARY_SELECTOR);
  if (!summary || !currentSummary) return;

  let summaryText;
  if (selectedInputs.length === 0) {
    summaryText = 'No tags selected';
  } else if (selectedInputs.length === 1) {
    summaryText = assetViewerFilterMultiSelectLabel(selectedInputs[0]) || '1 tag selected';
  } else {
    summaryText = `${selectedInputs.length} tags selected`;
  }

  currentSummary.textContent = summaryText;

  const ariaLabel = summary.getAttribute?.('aria-label');
  if (typeof ariaLabel === 'string' && ariaLabel !== '') {
    const separator = ariaLabel.indexOf(':');
    summary.setAttribute(
      'aria-label',
      separator >= 0 ? `${ariaLabel.slice(0, separator + 1)} ${summaryText}` : summaryText,
    );
  }
}

function creatorCrateDropdownMode(dropdown) {
  return dropdown?.dataset?.ccDropdownMode
    || dropdown?.getAttribute?.('data-cc-dropdown-mode')
    || null;
}

function creatorCrateDropdownIsSearchable(dropdown) {
  return dropdown?.dataset?.ccDropdownSearchable !== undefined
    || dropdown?.hasAttribute?.('data-cc-dropdown-searchable')
    || dropdown?.getAttribute?.('data-cc-dropdown-type') === 'searchable-single';
}

function creatorCrateDropdownSearchInput(dropdown) {
  return dropdown?.querySelector?.(CC_DROPDOWN_SEARCH_SELECTOR) || null;
}

function creatorCrateDropdownSearchOptionRows(dropdown) {
  const optionList = dropdown?.querySelector?.(CC_DROPDOWN_OPTION_LIST_SELECTOR);
  return Array.from(optionList?.querySelectorAll?.('.asset-filter-multiselect-option') || []);
}

function creatorCrateDropdownSearchOptionInput(option) {
  return option?.querySelector?.('input[type="radio"]')
    || option?.querySelector?.('input[type="checkbox"]') || null;
}

function updateCreatorCrateDropdownSearch(dropdown) {
  if (!creatorCrateDropdownIsSearchable(dropdown)) return;

  const search = creatorCrateDropdownSearchInput(dropdown);
  const noResults = dropdown?.querySelector?.(CC_DROPDOWN_NO_RESULTS_SELECTOR);
  const query = String(search?.value ?? '').trim().toLowerCase();
  let matchingOptionCount = 0;

  creatorCrateDropdownSearchOptionRows(dropdown).forEach((option) => {
    const input = creatorCrateDropdownSearchOptionInput(option);
    const value = String(input?.value ?? '');
    const label = assetViewerFilterSingleSelectLabel(input).toLowerCase();
    const matches = value === '' || query === '' || label.includes(query);
    setHidden(option, !matches);
    if (value !== '' && matches) matchingOptionCount += 1;
  });

  setHidden(noResults, query === '' || matchingOptionCount > 0);
}

function creatorCrateDropdownNativeSelect(dropdown) {
  return dropdown?.querySelector?.(CC_DROPDOWN_NATIVE_SELECT_SELECTOR)
    || dropdown?.parentElement?.querySelector?.(CC_DROPDOWN_NATIVE_SELECT_SELECTOR)
    || dropdown?.parentNode?.querySelector?.(CC_DROPDOWN_NATIVE_SELECT_SELECTOR)
    || null;
}

export function creatorCrateDropdownForNativeSelect(nativeSelect) {
  return nativeSelect?.parentElement?.querySelector?.(CC_DROPDOWN_SELECTOR)
    || nativeSelect?.parentNode?.querySelector?.(CC_DROPDOWN_SELECTOR)
    || nativeSelect?.closest?.('fieldset')?.querySelector?.(CC_DROPDOWN_SELECTOR)
    || null;
}

export function creatorCrateDropdownSummaryForNativeSelect(nativeSelect) {
  return creatorCrateDropdownForNativeSelect(nativeSelect)?.querySelector?.('summary') || null;
}

function creatorCrateDropdownInputs(dropdown, mode) {
  const type = mode === 'single' ? 'radio' : 'checkbox';
  return Array.from(dropdown?.querySelectorAll?.(`input[type="${type}"]`) || []);
}

// Opt-in "Select all" (filter multi-selects only): the leading checkbox stands for the
// unrestricted filter, so it is checked exactly when no individual value is. It is a state,
// not an enumeration of today's options, so values added later stay included.
const CC_DROPDOWN_SELECT_ALL_ATTRIBUTE = 'data-cc-dropdown-select-all';

function creatorCrateDropdownSelectAllValue(dropdown) {
  if (creatorCrateDropdownMode(dropdown) !== 'multiple') return null;
  const value = dropdown?.dataset?.ccDropdownSelectAll
    ?? dropdown?.getAttribute?.(CC_DROPDOWN_SELECT_ALL_ATTRIBUTE)
    ?? null;
  return value === null ? null : String(value);
}

function isCreatorCrateDropdownSelectAllInput(input) {
  return input?.dataset?.ccDropdownSelectAll !== undefined
    || input?.hasAttribute?.(CC_DROPDOWN_SELECT_ALL_ATTRIBUTE) === true;
}

function creatorCrateDropdownSelectAllInput(dropdown) {
  if (creatorCrateDropdownSelectAllValue(dropdown) === null) return null;
  return creatorCrateDropdownInputs(dropdown, 'multiple').find(isCreatorCrateDropdownSelectAllInput) || null;
}

function creatorCrateDropdownIndividualInputs(dropdown, mode) {
  return creatorCrateDropdownInputs(dropdown, mode)
    .filter((input) => !isCreatorCrateDropdownSelectAllInput(input));
}

// Carried values (multi-selects with Select all only): a pending request can restrict a
// filter to a value with no rendered option (Releases / Calendar history destinations).
// Its owner keeps that value in a hidden form input marked with this attribute and the
// dropdown's field name. The dropdown counts carried values that would submit (see
// creatorCrateDropdownCarrierSubmits) as selected, so it never
// shows All (nor a checked Select all) while one is active, and a user edit of the
// dropdown removes them: Select all clears the whole dimension in one action, and a
// chosen value replaces the carried intent. Their labels are never rendered.
export const CC_DROPDOWN_CARRIED_VALUE_ATTRIBUTE = 'data-cc-dropdown-carried-value';

// P3: a carrier counts only when native form submission would include it in `form`:
// not disabled itself, not inside a disabled <fieldset> (outside that fieldset's
// first <legend>, per HTML), and owned by `form` (a form="" attribute can move it;
// see creatorCrateFormOwner).
function creatorCrateDropdownCarrierIsDisabled(input) {
  if (input?.disabled || input?.hasAttribute?.('disabled')) return true;
  let child = input;
  let ancestor = input?.parentElement ?? input?.parentNode ?? null;
  while (ancestor && ancestor.nodeType !== 9) {
    if (String(ancestor.tagName || '').toUpperCase() === 'FIELDSET'
      && (ancestor.disabled || ancestor.hasAttribute?.('disabled'))) {
      const firstLegend = Array.from(ancestor.children || [])
        .find((element) => String(element?.tagName || '').toUpperCase() === 'LEGEND');
      if (!firstLegend || firstLegend !== child) return true;
    }
    child = ancestor;
    ancestor = ancestor.parentElement ?? ancestor.parentNode ?? null;
  }
  return false;
}

// P3-C1 follow-up: a control belongs to its HTML form owner, not to the form that
// happens to contain it. A real control reports that owner as `control.form`
// (null when form="" names no form). A minimal DOM without that property is
// resolved the same way: a form="" attribute names the owner by id (null when it
// names no form), otherwise the nearest ancestor form owns it.
export function creatorCrateFormOwner(control) {
  if (!control) return null;
  if (control.form !== undefined) return control.form;
  const formId = control.getAttribute?.('form');
  if (formId !== null && formId !== undefined) {
    const document = control.ownerDocument;
    const target = document?.getElementById?.(formId) ?? null;
    return String(target?.tagName || '').toUpperCase() === 'FORM' ? target : null;
  }
  let ancestor = control.parentElement ?? control.parentNode ?? null;
  while (ancestor && ancestor.nodeType !== 9) {
    if (String(ancestor.tagName || '').toUpperCase() === 'FORM') return ancestor;
    ancestor = ancestor.parentElement ?? ancestor.parentNode ?? null;
  }
  return null;
}

// Every control matching `selector` whose form owner is `form`, wherever it sits:
// descendants owned by another form (form="other") are excluded, and controls
// outside `form` that name it with form="" are included.
export function creatorCrateFormOwnedControls(form, selector) {
  if (!form) return [];
  const candidates = new Set(Array.from(form.querySelectorAll?.(selector) || []));
  const document = form.ownerDocument;
  if (document && document !== form) {
    Array.from(document.querySelectorAll?.(selector) || []).forEach((control) => candidates.add(control));
  }
  return Array.from(candidates).filter((control) => creatorCrateFormOwner(control) === form);
}

function creatorCrateDropdownCarrierSubmits(input, form) {
  if (creatorCrateDropdownCarrierIsDisabled(input)) return false;
  return creatorCrateFormOwner(input) === form;
}

// The dropdown's form is its own controls' form owner (a dropdown can be rendered
// outside the form it filters); the nearest ancestor form is the fallback.
function creatorCrateDropdownForm(dropdown, inputs) {
  const owned = inputs.map((input) => creatorCrateFormOwner(input)).find(Boolean);
  return owned || dropdown?.closest?.('form') || null;
}

function creatorCrateDropdownCarriedInputs(dropdown) {
  if (creatorCrateDropdownSelectAllValue(dropdown) === null) return [];
  const inputs = creatorCrateDropdownInputs(dropdown, 'multiple');
  const name = inputs
    .map((input) => input.getAttribute?.('name') ?? input.name ?? '')
    .find((value) => value !== '');
  const form = creatorCrateDropdownForm(dropdown, inputs);
  if (!name || !form) return [];
  return creatorCrateFormOwnedControls(form, `input[${CC_DROPDOWN_CARRIED_VALUE_ATTRIBUTE}]`)
    .filter((input) => (input.getAttribute?.('name') ?? input.name) === name
      && String(input.value ?? '') !== ''
      && creatorCrateDropdownCarrierSubmits(input, form));
}

function removeCreatorCrateDropdownCarriedInputs(dropdown) {
  creatorCrateDropdownCarriedInputs(dropdown).forEach((input) => input.remove?.());
}

// Reconciles the Select all row with the individual rows. `changed` is the row the user
// just toggled (if any): choosing Select all clears individual values, choosing a value
// leaves All, and clearing the last value (or unchecking Select all) returns to All.
// A user edit also drops carried values; without one they keep Select all unchecked.
function reconcileCreatorCrateDropdownSelectAll(dropdown, changed = null) {
  const selectAll = creatorCrateDropdownSelectAllInput(dropdown);
  if (!selectAll) return;
  const individual = creatorCrateDropdownIndividualInputs(dropdown, 'multiple');
  if (changed) removeCreatorCrateDropdownCarriedInputs(dropdown);
  if (changed === selectAll && selectAll.checked) {
    individual.forEach((input) => { input.checked = false; });
    return;
  }
  selectAll.checked = !individual.some((input) => input.checked)
    && creatorCrateDropdownCarriedInputs(dropdown).length === 0;
}

function preventCreatorCrateDropdownSelectAllDeselect(dropdown, event) {
  const target = event?.target;
  if (!isCreatorCrateDropdownSelectAllInput(target) || target.checked) return;
  if (creatorCrateDropdownSelectAllInput(dropdown) !== target) return;
  // Unrestricted stays unrestricted until a value is chosen; cancelling the click
  // restores the box without a change event, so filters are not refreshed for nothing.
  if (!creatorCrateDropdownIndividualInputs(dropdown, 'multiple').some((input) => input.checked)
    && creatorCrateDropdownCarriedInputs(dropdown).length === 0) {
    event.preventDefault?.();
  }
}

function creatorCrateDropdownNativeOptions(nativeSelect) {
  return Array.from(nativeSelect?.options || nativeSelect?.querySelectorAll?.('option') || []);
}

function creatorCrateDropdownNativeValue(option) {
  return String(option?.value ?? option?.getAttribute?.('value') ?? '');
}

function creatorCrateDropdownIsDisabled(dropdown) {
  const nativeSelect = creatorCrateDropdownNativeSelect(dropdown);
  return Boolean(nativeSelect?.disabled || nativeSelect?.hasAttribute?.('disabled')
    || dropdown?.hasAttribute?.('data-cc-dropdown-config-disabled'));
}

function clearCreatorCrateElementChildren(element) {
  if (!element) return;
  if (typeof element.replaceChildren === 'function') {
    element.replaceChildren();
    return;
  }
  while (element.firstChild && typeof element.removeChild === 'function') {
    element.removeChild(element.firstChild);
  }
}

function syncCreatorCrateDropdownSummaryWidthFromNative(dropdown, nativeOptions) {
  const widthSizer = dropdown.querySelector?.(CC_DROPDOWN_SUMMARY_WIDTH_SELECTOR);
  const document = dropdown.ownerDocument || globalThis.document;
  if (!widthSizer || !document?.createElement) return;

  clearCreatorCrateElementChildren(widthSizer);
  nativeOptions.forEach((option) => {
    const span = document.createElement('span');
    span.textContent = option.textContent || creatorCrateDropdownNativeValue(option);
    widthSizer.appendChild?.(span);
  });
}

// Explicit presentation data only: never HTML and never part of the option name.
export function readCreatorCrateDropdownThumbnail(option) {
  const state = option?.getAttribute?.('data-cc-dropdown-thumbnail-state');
  if (state == null) return null;
  return {
    state,
    sourceMetadataValid: option.getAttribute('data-cc-dropdown-thumbnail-valid') === 'true',
    urls: { thumbnail: option.getAttribute('data-cc-dropdown-thumbnail-url') || '' },
    nsfwBlur: option.getAttribute('data-cc-dropdown-thumbnail-blur') === 'true',
  };
}

export function writeCreatorCrateDropdownThumbnail(option, thumbnail) {
  if (!thumbnail) return;
  option.setAttribute('data-cc-dropdown-thumbnail-state', thumbnail.state || '');
  option.setAttribute('data-cc-dropdown-thumbnail-valid', String(thumbnail.sourceMetadataValid === true));
  option.setAttribute('data-cc-dropdown-thumbnail-url', thumbnail.urls?.thumbnail || '');
  option.setAttribute('data-cc-dropdown-thumbnail-blur', String(thumbnail.nsfwBlur === true));
}

export function syncCreatorCrateDropdownOptionThumbnail(label, thumbnail) {
  if (!label) return;
  const previous = label.querySelector?.('.cc-dropdown-option-thumbnail');
  if (!thumbnail && !previous) return;
  const signature = JSON.stringify(thumbnail);
  if (previous?.getAttribute('data-cc-dropdown-thumbnail-signature') === signature) return;
  previous?.remove();
  label.classList?.toggle('cc-dropdown-option--thumbnail', Boolean(thumbnail));
  if (!thumbnail) return;
  const document = label.ownerDocument;
  const root = document.createElement('span');
  root.className = 'cc-dropdown-option-thumbnail';
  root.setAttribute('aria-hidden', 'true');
  root.setAttribute('data-preview-enhancement', '');
  root.setAttribute('data-cc-dropdown-thumbnail-signature', signature);
  const usable = thumbnail.state === 'previewable' && thumbnail.sourceMetadataValid === true
    && thumbnail.urls?.thumbnail;
  if (usable) {
    const image = document.createElement('img');
    image.className = 'cc-dropdown-option-thumbnail-image'
      + (thumbnail.nsfwBlur === true ? ' asset-image--nsfw-blurred' : '');
    image.alt = '';
    image.loading = 'lazy';
    image.setAttribute('data-preview-image', '');
    image.src = thumbnail.urls.thumbnail;
    root.appendChild(image);
  }
  const fallback = document.createElement('span');
  fallback.className = 'cc-dropdown-option-thumbnail-fallback';
  fallback.setAttribute('data-preview-fallback', '');
  fallback.hidden = Boolean(usable);
  root.appendChild(fallback);
  label.insertBefore(root, label.querySelector('input')?.nextSibling || null);
  enhancePreview(root);
}

// Rows keep their ids while the options around them come and go, so a new row's id is
// never derived from its position: a label whose `for` names an id that another row
// already has selects that other row's value.
function creatorCrateDropdownOptionIds(dropdown, inputs) {
  const prefix = `${dropdown.id || 'cc-dropdown'}-native-option-`;
  const taken = new Set(inputs.map((input) => input.getAttribute?.('id')));
  return () => {
    let id;
    do {
      const sequence = dropdown[CC_DROPDOWN_OPTION_SEQUENCE] ?? 0;
      dropdown[CC_DROPDOWN_OPTION_SEQUENCE] = sequence + 1;
      id = `${prefix}${sequence}`;
    } while (taken.has(id));
    return id;
  };
}

// An option's name is the first text of its label outside the decorative thumbnail.
function creatorCrateDropdownOptionNameNode(element) {
  for (const child of Array.from(element?.childNodes || [])) {
    if (child.nodeType === 3 && String(child.nodeValue).trim() !== '') return child;
    if (child.nodeType !== 1 || child.classList?.contains?.('cc-dropdown-option-thumbnail')) continue;
    const name = creatorCrateDropdownOptionNameNode(child);
    if (name) return name;
  }
  return null;
}

// Only the name is rewritten: a suffix or an image that shares the label belongs to its renderer.
function syncCreatorCrateDropdownOptionName(label, name) {
  const node = creatorCrateDropdownOptionNameNode(label);
  if (!node || node.nodeValue.trim() === name.trim()) return;
  node.nodeValue = `${name}${/\s*$/.exec(node.nodeValue)[0]}`;
}

// Moves only rows that are out of place, so the others keep focus and scroll position.
function orderCreatorCrateDropdownRows(container, rows) {
  const current = Array.from(container.children || []).filter((child) => rows.includes(child));
  rows.forEach((row, index) => {
    if (current[index] === row) return;
    const previous = current.indexOf(row);
    if (previous >= 0) current.splice(previous, 1);
    if (current[index]) container.insertBefore?.(row, current[index]);
    else container.appendChild?.(row);
    current.splice(index, 0, row);
  });
}

function syncCreatorCrateDropdownOptionsFromNative(dropdown) {
  const nativeSelect = creatorCrateDropdownNativeSelect(dropdown);
  const mode = creatorCrateDropdownMode(dropdown);
  if (!nativeSelect || !mode) return;

  const nativeOptions = creatorCrateDropdownNativeOptions(nativeSelect);
  syncCreatorCrateDropdownSummaryWidthFromNative(dropdown, nativeOptions);
  const nativeValues = new Set(nativeOptions.map(creatorCrateDropdownNativeValue));
  creatorCrateDropdownInputs(dropdown, mode)
    .filter((input) => !isCreatorCrateDropdownSelectAllInput(input))
    .filter((input) => !nativeValues.has(String(input.value ?? '')))
    .forEach((input) => input.closest?.('.asset-filter-multiselect-option')?.remove?.());

  const inputs = creatorCrateDropdownInputs(dropdown, mode);
  const existingInputs = new Map();
  inputs.forEach((input) => {
    const value = String(input.value ?? '');
    if (!existingInputs.has(value)) existingInputs.set(value, input);
  });
  const nextOptionId = creatorCrateDropdownOptionIds(dropdown, inputs);
  const synchronizedValues = new Set();
  const rows = [];
  const panel = dropdown.querySelector?.(CC_DROPDOWN_OPTION_LIST_SELECTOR)
    || dropdown.querySelector?.('.asset-filter-multiselect-panel');
  const document = dropdown.ownerDocument || globalThis.document;
  if (!panel || !document?.createElement) return;

  const searchable = creatorCrateDropdownIsSearchable(dropdown);
  const optionList = searchable
    ? panel.querySelector?.(CC_DROPDOWN_OPTION_LIST_SELECTOR)
    : panel;
  const targetContainer = optionList || panel;

  nativeOptions.forEach((option) => {
    const value = creatorCrateDropdownNativeValue(option);
    if (synchronizedValues.has(value)) return;
    synchronizedValues.add(value);
    const name = option.textContent || value;
    const existing = existingInputs.get(value);
    if (existing) {
      const label = existing.closest?.('label');
      syncCreatorCrateDropdownOptionThumbnail(label, readCreatorCrateDropdownThumbnail(option));
      // Select all leads the list under its own name, even when a native option has its value.
      if (isCreatorCrateDropdownSelectAllInput(existing)) return;
      syncCreatorCrateDropdownOptionName(label, name);
      const row = existing.closest?.('.asset-filter-multiselect-option');
      if (row) rows.push(row);
      return;
    }

    const wrapper = document.createElement('div');
    wrapper.setAttribute?.('class', 'asset-filter-multiselect-option');
    if (searchable) wrapper.setAttribute?.('class', 'asset-filter-multiselect-option asset-project-filter-option');
    const label = document.createElement('label');
    const input = document.createElement('input');
    const span = document.createElement('span');
    const optionId = nextOptionId();
    label.setAttribute?.('for', optionId);
    input.setAttribute?.('id', optionId);
    input.setAttribute?.('type', mode === 'single' ? 'radio' : 'checkbox');
    input.setAttribute?.('value', value);
    if (option.disabled) input.setAttribute?.('data-cc-dropdown-option-disabled', 'true');
    if (option.getAttribute?.('data-dialog-submitted-value') !== null) {
      input.setAttribute?.('data-dialog-submitted-value', '');
    }
    span.textContent = name;
    label.appendChild?.(input);
    label.appendChild?.(span);
    syncCreatorCrateDropdownOptionThumbnail(label, readCreatorCrateDropdownThumbnail(option));
    wrapper.appendChild?.(label);
    rows.push(wrapper);
  });
  orderCreatorCrateDropdownRows(targetContainer, rows);
}

function syncCreatorCrateDropdownInputsFromNative(dropdown) {
  const nativeSelect = creatorCrateDropdownNativeSelect(dropdown);
  const mode = creatorCrateDropdownMode(dropdown);
  if (!nativeSelect || !mode) return;

  const selectedValues = mode === 'multiple'
    ? new Set(creatorCrateDropdownNativeOptions(nativeSelect)
      .filter((option) => option.selected)
      .map((option) => String(option.value)))
    : new Set([String(nativeSelect.value ?? '')]);
  if (creatorCrateDropdownSelectAllInput(dropdown)) {
    creatorCrateDropdownIndividualInputs(dropdown, mode).forEach((input) => {
      input.checked = selectedValues.has(String(input.value ?? ''));
    });
    reconcileCreatorCrateDropdownSelectAll(dropdown);
    return;
  }
  creatorCrateDropdownInputs(dropdown, mode).forEach((input) => {
    input.checked = selectedValues.has(String(input.value ?? ''));
  });
}

export function syncCreatorCrateDropdownDisabledState(dropdown) {
  const mode = creatorCrateDropdownMode(dropdown);
  if (!mode) return;
  const disabled = creatorCrateDropdownIsDisabled(dropdown);
  creatorCrateDropdownInputs(dropdown, mode).forEach((input) => {
    const optionDisabled = input.getAttribute?.('data-cc-dropdown-option-disabled') === 'true';
    input.disabled = disabled || optionDisabled;
  });
  const searchInput = creatorCrateDropdownSearchInput(dropdown);
  if (searchInput) {
    searchInput.disabled = disabled;
    if (disabled) searchInput.setAttribute?.('disabled', '');
    else searchInput.removeAttribute?.('disabled');
  }
  const summary = dropdown.querySelector?.('summary');
  if (summary) {
    summary.disabled = disabled;
    summary.tabIndex = disabled ? -1 : 0;
    if (disabled) summary.setAttribute?.('aria-disabled', 'true');
    else summary.removeAttribute?.('aria-disabled');
  }
  if (disabled) dropdown.setAttribute?.('data-cc-dropdown-disabled', '');
  else dropdown.removeAttribute?.('data-cc-dropdown-disabled');
}

function syncCreatorCrateDropdownNativeFromInputs(dropdown) {
  const nativeSelect = creatorCrateDropdownNativeSelect(dropdown);
  const mode = creatorCrateDropdownMode(dropdown);
  if (!nativeSelect || !mode) return;

  const inputs = creatorCrateDropdownInputs(dropdown, mode);
  if (mode === 'single') {
    nativeSelect.value = inputs.find((input) => input.checked)?.value ?? '';
    return;
  }

  const selectAll = creatorCrateDropdownSelectAllInput(dropdown);
  // Unrestricted selects only the native neutral option, when the catalogue has one;
  // otherwise it leaves the native select empty, the existing unrestricted value.
  const selectedValues = selectAll?.checked
    ? new Set([creatorCrateDropdownSelectAllValue(dropdown)])
    : new Set(inputs
      .filter((input) => input.checked && input !== selectAll)
      .map((input) => String(input.value ?? '')));
  creatorCrateDropdownNativeOptions(nativeSelect).forEach((option) => {
    option.selected = selectedValues.has(String(option.value ?? ''));
  });
}

function creatorCrateDropdownDispatchesNativeChange(dropdown) {
  return dropdown?.dataset?.ccDropdownDispatchNativeChange !== undefined
    || dropdown?.hasAttribute?.('data-cc-dropdown-dispatch-native-change');
}

function dispatchCreatorCrateDropdownNativeChange(nativeSelect) {
  if (!nativeSelect?.dispatchEvent) return;
  const document = nativeSelect.ownerDocument;
  const EventConstructor = document?.defaultView?.Event || globalThis.Event;
  if (typeof EventConstructor !== 'function') return;
  nativeSelect.dispatchEvent(new EventConstructor('change', { bubbles: true }));
}

export function syncCreatorCrateDropdownFromNative(nativeSelect) {
  const dropdown = creatorCrateDropdownForNativeSelect(nativeSelect);
  if (!dropdown) return;
  syncCreatorCrateDropdownOptionsFromNative(dropdown);
  syncCreatorCrateDropdownInputsFromNative(dropdown);
  syncCreatorCrateDropdownDisabledState(dropdown);
  updateCreatorCrateDropdownSummary(dropdown);
  updateCreatorCrateDropdownSearch(dropdown);
}

function updateCreatorCrateDropdownSummary(dropdown) {
  const mode = creatorCrateDropdownMode(dropdown);
  const currentSummary = dropdown?.querySelector?.(CC_DROPDOWN_CURRENT_SUMMARY_SELECTOR)
    || dropdown?.querySelector?.(ASSET_VIEWER_FILTER_SINGLE_SELECT_SUMMARY_SELECTOR);
  const summary = dropdown?.querySelector?.('summary');
  if (!mode || !currentSummary || !summary) return;

  let summaryText;
  if (mode === 'single') {
    const selectedInput = dropdown.querySelector?.('input[type="radio"]:checked');
    summaryText = assetViewerFilterSingleSelectLabel(selectedInput);
    if (!selectedInput || summaryText === '') return;
  } else if (mode === 'multiple') {
    const selectedInputs = creatorCrateDropdownIndividualInputs(dropdown, mode).filter((input) => input.checked);
    const renderedValues = new Set(selectedInputs.map((input) => String(input.value ?? '')));
    const carriedValues = new Set(creatorCrateDropdownCarriedInputs(dropdown)
      .map((input) => String(input.value ?? ''))
      .filter((value) => !renderedValues.has(value)));
    const selectedCount = selectedInputs.length + carriedValues.size;
    const selectAllEnabled = creatorCrateDropdownSelectAllValue(dropdown) !== null;
    const emptySummary = (dropdown.dataset?.ccDropdownEmptySummary
      ?? dropdown.getAttribute?.('data-cc-dropdown-empty-summary')
      ?? (selectAllEnabled ? '' : 'None selected')) || (selectAllEnabled ? 'All' : '');
    const countLabel = dropdown.dataset?.ccDropdownCountLabel
      ?? dropdown.getAttribute?.('data-cc-dropdown-count-label')
      ?? 'items';
    // A carried value has no rendered label: it is only ever counted.
    if (selectedCount === 0) {
      summaryText = emptySummary;
    } else if (selectedCount === 1) {
      summaryText = (selectedInputs.length === 1 ? assetViewerFilterMultiSelectLabel(selectedInputs[0]) : '')
        || `1 ${countLabel.replace(/s$/, '')} selected`;
    } else {
      summaryText = `${selectedCount} ${countLabel} selected`;
    }
  } else {
    return;
  }

  currentSummary.textContent = summaryText;
  summary.setAttribute?.('title', summaryText);
  const ariaLabel = summary.getAttribute?.('aria-label');
  if (typeof ariaLabel !== 'string' || ariaLabel === '') return;

  const separator = ariaLabel.indexOf(':');
  summary.setAttribute(
    'aria-label',
    separator >= 0 ? `${ariaLabel.slice(0, separator + 1)} ${summaryText}` : summaryText,
  );
}

export function initializeCreatorCrateDropdown(dropdown) {
  enhancePreviewMedia(dropdown);
  const nativeSelect = creatorCrateDropdownNativeSelect(dropdown);
  if (nativeSelect) {
    dropdown.removeAttribute?.('hidden');
    nativeSelect.hidden = true;
    nativeSelect.setAttribute?.('hidden', '');
    syncCreatorCrateDropdownOptionsFromNative(dropdown);
    syncCreatorCrateDropdownInputsFromNative(dropdown);
  } else {
    reconcileCreatorCrateDropdownSelectAll(dropdown);
  }
  syncCreatorCrateDropdownDisabledState(dropdown);
  updateAssetViewerFilterDisclosureState(dropdown);
  updateCreatorCrateDropdownSummary(dropdown);
  updateCreatorCrateDropdownSearch(dropdown);
}

function handleCreatorCrateDropdownChange(dropdown, event) {
  const mode = creatorCrateDropdownMode(dropdown);
  const nativeSelect = creatorCrateDropdownNativeSelect(dropdown);
  if (!mode) return;

  if (event.target === nativeSelect) {
    syncCreatorCrateDropdownFromNative(nativeSelect);
    return;
  }

  if (mode === 'single' && event.target?.type === 'radio') {
    creatorCrateDropdownInputs(dropdown, mode).forEach((input) => {
      input.checked = input === event.target;
    });
    syncCreatorCrateDropdownNativeFromInputs(dropdown);
    if (creatorCrateDropdownDispatchesNativeChange(dropdown)) {
      dispatchCreatorCrateDropdownNativeChange(nativeSelect);
    }
    const form = nativeSelect?.form || dropdown.closest?.('form');
    if (form?.matches?.(ASSET_SELECTION_FORM_SELECTOR)) {
      updateAssetSelectionState(form, liveRegionDocument(dropdown) || form);
    }
    updateCreatorCrateDropdownSummary(dropdown);
    dropdown.open = false;
    dropdown.removeAttribute?.('open');
    syncCreatorCrateDropdownDisabledState(dropdown);
    updateAssetViewerFilterDisclosureState(dropdown);
    dropdown.querySelector?.('summary')?.focus?.({ preventScroll: true });
    restoreDialogBodyScroll(dropdown);
  } else if (mode === 'multiple' && event.target?.type === 'checkbox') {
    // Runs in the capture phase, so form-level filter listeners see the reconciled state
    // from this one change event; the rows cleared here change without events.
    reconcileCreatorCrateDropdownSelectAll(dropdown, event.target);
    syncCreatorCrateDropdownNativeFromInputs(dropdown);
    if (creatorCrateDropdownDispatchesNativeChange(dropdown)) {
      dispatchCreatorCrateDropdownNativeChange(nativeSelect);
    }
    syncCreatorCrateDropdownDisabledState(dropdown);
    updateCreatorCrateDropdownSummary(dropdown);
  }
}

function getAssetDisclosures(scope, selector) {
  return Array.from(scope?.querySelectorAll?.(selector) || []);
}

function findAssetDisclosure(disclosures, selector, target) {
  const disclosure = target?.closest?.(selector);
  return disclosures.includes(disclosure) ? disclosure : null;
}

function closeAssetDisclosures(disclosures, except = null) {
  disclosures.forEach((disclosure) => {
    if (disclosure === except || disclosure.open !== true) return;
    disclosure.open = false;
    disclosure.removeAttribute?.('open');
    updateAssetViewerFilterDisclosureState(disclosure);
  });
}

function enhanceAssetDisclosures(scope, {
  selector,
  boundKey,
  initialize,
  onChange,
  onClick,
} = {}) {
  if (!scope || typeof scope.querySelectorAll !== 'function') return 0;

  const disclosures = getAssetDisclosures(scope, selector);
  disclosures.forEach((disclosure) => initialize?.(disclosure));
  if (disclosures.length === 0) return 0;

  if (!isEnhancementBound(scope, boundKey)) {
    markEnhancementBound(scope, boundKey);

    scope.addEventListener?.('click', (event) => {
      const currentDisclosures = getAssetDisclosures(scope, selector);
      const current = findAssetDisclosure(currentDisclosures, selector, event.target);
      if (current && creatorCrateDropdownIsDisabled(current)) {
        event.preventDefault?.();
        current.open = false;
        current.removeAttribute?.('open');
        updateAssetViewerFilterDisclosureState(current);
        return;
      }
      if (current) onClick?.(current, event);
      closeAssetDisclosures(currentDisclosures, current);
    });

    scope.addEventListener?.('change', (event) => {
      const currentDisclosures = getAssetDisclosures(scope, selector);
      const disclosure = findAssetDisclosure(currentDisclosures, selector, event.target);
      if (!disclosure) return;
      onChange?.(disclosure, event);
    }, true);

    scope.addEventListener?.('input', (event) => {
      const currentDisclosures = getAssetDisclosures(scope, selector);
      const disclosure = findAssetDisclosure(currentDisclosures, selector, event.target);
      if (!disclosure || !creatorCrateDropdownIsSearchable(disclosure)) return;
      if (event.target !== creatorCrateDropdownSearchInput(disclosure)) return;
      updateCreatorCrateDropdownSearch(disclosure);
    });

    scope.addEventListener?.('keydown', (event) => {
      const currentDisclosures = getAssetDisclosures(scope, selector);
      const targetDisclosure = findAssetDisclosure(currentDisclosures, selector, event.target);
      if (event.key === 'Enter'
        && !event.isComposing
        && targetDisclosure
        && creatorCrateDropdownIsSearchable(targetDisclosure)
        && event.target === creatorCrateDropdownSearchInput(targetDisclosure)) {
        event.preventDefault?.();
        return;
      }
      if (event.key !== 'Escape') return;

      const active = targetDisclosure?.open === true
        ? targetDisclosure
        : currentDisclosures.find((disclosure) => disclosure.open === true);
      if (!active) return;

      event.preventDefault?.();
      event.stopPropagation?.();
      active.open = false;
      active.removeAttribute?.('open');
      updateAssetViewerFilterDisclosureState(active);
      active.querySelector?.('summary')?.focus?.({ preventScroll: true });
      restoreDialogBodyScroll(active);
    }, true);

    scope.addEventListener?.('toggle', (event) => {
      const currentDisclosures = getAssetDisclosures(scope, selector);
      const disclosure = currentDisclosures.includes(event.target) ? event.target : null;
      if (!disclosure) return;

      updateAssetViewerFilterDisclosureState(disclosure);
      if (disclosure.open === true) {
        if (creatorCrateDropdownIsDisabled(disclosure)) {
          disclosure.open = false;
          disclosure.removeAttribute?.('open');
          updateAssetViewerFilterDisclosureState(disclosure);
          return;
        }
        disclosure.__creatorCrateDropdownScrollState = captureDialogBodyScroll(disclosure);
        closeAssetDisclosures(currentDisclosures, disclosure);
      } else {
        restoreDialogBodyScroll(disclosure);
      }
    }, true);
  }

  return disclosures.length;
}

export function enhanceAssetViewerFilterDisclosures(scope = globalThis.document) {
  return enhanceAssetDisclosures(scope, {
    selector: ASSET_VIEWER_FILTER_DISCLOSURE_SELECTOR,
    boundKey: 'assetViewerFilterDisclosuresBound',
    initialize: (disclosure) => {
      updateAssetViewerFilterDisclosureState(disclosure);
      updateAssetViewerFilterSingleSelectSummary(disclosure);
      updateAssetViewerFilterMultiSelectSummary(disclosure);
    },
    onChange: (disclosure, event) => {
      if (event.target?.type === 'radio') {
        updateAssetViewerFilterSingleSelectSummary(disclosure);
      } else if (event.target?.type === 'checkbox') {
        updateAssetViewerFilterMultiSelectSummary(disclosure);
      }
    },
  });
}

export function enhanceDropdowns(scope = globalThis.document) {
  return enhanceAssetDisclosures(scope, {
    selector: CC_DROPDOWN_SELECTOR,
    boundKey: 'creatorCrateDropdownsBound',
    initialize: initializeCreatorCrateDropdown,
    onChange: handleCreatorCrateDropdownChange,
    onClick: preventCreatorCrateDropdownSelectAllDeselect,
  });
}

// Inline controls opt into the same disclosure lifecycle and viewport calculations.
export function enhanceViewportDisclosures(scope = globalThis.document) {
  return enhanceAssetDisclosures(scope, {
    selector: '[data-cc-viewport-disclosure]',
    boundKey: 'viewportDisclosuresBound',
    initialize: updateAssetViewerFilterDisclosureState,
  });
}

function getProjectAssetCategoryFilterInput(option) {
  return option?.querySelector?.('input[name="category"]') || null;
}

function updateProjectAssetCategoryFilter(filter, options, presenceControl, syncPresence = false) {
  let selectedOption = options.find((option) => getProjectAssetCategoryFilterInput(option)?.checked);
  let selectedInput = getProjectAssetCategoryFilterInput(selectedOption);
  const selectedPresence = selectedInput?.getAttribute?.('data-asset-category-presence') || 'all';

  const presenceControls = Array.isArray(presenceControl) ? presenceControl : [presenceControl];
  const selectedPresenceControl = presenceControls.find((control) => (
    control?.type === 'radio' ? control.checked : control?.value
  ));
  let effectivePresence = selectedPresenceControl?.type === 'radio'
    ? selectedPresenceControl.getAttribute?.('value') || selectedPresenceControl.value
    : selectedPresenceControl?.value;

  if (syncPresence && selectedPresence) {
    presenceControls.forEach((control) => {
      if (control?.type === 'radio') {
        control.checked = String(control.value || control.getAttribute?.('value') || '') === selectedPresence;
      } else {
        control.value = selectedPresence;
      }
    });
    effectivePresence = selectedPresence;
  } else if (effectivePresence === 'missing' && selectedPresence !== 'missing') {
    const missingInput = options
      .map(getProjectAssetCategoryFilterInput)
      .find((input) => input?.value === 'all'
        && input?.getAttribute?.('data-asset-category-presence') === 'missing');
    if (missingInput) missingInput.checked = true;
  } else if (effectivePresence !== 'missing' && selectedPresence === 'missing') {
    const allInput = options
      .map(getProjectAssetCategoryFilterInput)
      .find((input) => input?.value === 'all'
        && input?.getAttribute?.('data-asset-category-presence') === 'all');
    if (allInput) allInput.checked = true;
  }

  const dropdown = filter?.matches?.(CC_DROPDOWN_SELECTOR)
    ? filter
    : filter?.querySelector?.(CC_DROPDOWN_SELECTOR);
  updateCreatorCrateDropdownSummary(dropdown);
}

export function enhanceProjectAssetCategoryFilter(scope = globalThis.document) {
  if (!scope || typeof scope.querySelectorAll !== 'function') return 0;

  const filters = scope.querySelectorAll(PROJECT_ASSET_CATEGORY_FILTER_SELECTOR);
  filters.forEach((filter) => {
    const options = Array.from(filter.querySelectorAll?.('.asset-filter-multiselect-option') || [])
      .filter((option) => getProjectAssetCategoryFilterInput(option));
    const form = filter.closest?.('form');
    const presenceControl = typeof form?.querySelectorAll === 'function'
      ? [
        ...Array.from(form.querySelectorAll('select[name="presence"]')),
        ...Array.from(form.querySelectorAll('input[name="presence"]')),
      ]
      : [form?.querySelector?.('select[name="presence"]') || form?.querySelector?.('input[name="presence"]')]
        .filter(Boolean);

    if (!isEnhancementBound(filter, 'projectAssetCategoryFilterBound')) {
      markEnhancementBound(filter, 'projectAssetCategoryFilterBound');
      options.forEach((option) => {
        getProjectAssetCategoryFilterInput(option)?.addEventListener?.('change', () => {
          updateProjectAssetCategoryFilter(filter, options, presenceControl, true);
        });
      });
      presenceControl.forEach((control) => control.addEventListener?.('change', () => {
        updateProjectAssetCategoryFilter(filter, options, presenceControl);
      }));
    }

    updateProjectAssetCategoryFilter(filter, options, presenceControl);
  });

  return filters.length;
}
