import { enhanceProjectOptionColorPickers } from './client/project-option-color-picker.js';
import { enhanceProjectOptionMutations } from './client/settings-project-option-mutations.js';
import { enhanceProjectOptionReorder } from './client/settings-project-option-reorder.js';
import { enhanceReleaseSignatureManagers } from './client/release-signature-manager.js';
import { enhanceReleaseSignatures } from './client/release-signatures.js';
import { enhanceReleaseScheduleDefaults } from './client/release-schedule-defaults.js';
import { enhanceReleaseEditDialog } from './client/release-edit-dialog.js';
import { enhanceReleaseArchive } from './client/release-archive.js';
import { enhanceReleaseDelete } from './client/release-delete.js';
import { enhanceReleasePublishDialog } from './client/release-publish-dialog.js';
import { enhanceProjectCreateDialog } from './client/project-create-dialog.js';
import {
  enhanceReleaseCreateDialog, enhanceReleaseCreateHandoff, enhanceReleaseCreateStandalone,
} from './client/release-create-dialog.js';
// WP9a/WP9b: the Asset Library Filters & Defaults explicit-save transport.
// It binds the combined dialog's #asset-viewer-defaults-form, which opts in
// with data-defaults-explicit-save and carries no legacy autosave marker.
import { enhanceAssetLibraryFiltersDefaults } from './client/asset-library-filters-defaults.js';
import { enhanceProjectsFiltersDefaults } from './client/projects-filters-defaults.js';
// WP12: the Releases combined Filters & Defaults dialog (#releases-defaults-form,
// data-defaults-explicit-save, no legacy autosave marker).
import { enhanceReleasesFiltersDefaults } from './client/releases-filters-defaults.js';
import { enhanceCalendarFiltersDefaults } from './client/calendar-filters-defaults.js';
import { enhanceProjectEditDialog } from './client/project-edit-dialog.js';
import { enhanceProjectArchive } from './client/project-archive.js';
import { enhanceProjectDelete } from './client/project-delete.js';
import { enhanceProjectDetailRefresh } from './client/project-detail-refresh.js';
import { enhanceProjectEditHostRefresh } from './client/project-edit-host-refresh.js';
import { enhanceReleaseDetailRefresh } from './client/release-detail-refresh.js';
import {
  enhancePreview,
  enhancePreviewMedia,
  enhanceProjectCards,
  markPreviewFailed,
  markPreviewLoaded,
} from './client/preview.js';
import {
  enhanceAssetVideoPreview,
  enhanceVideoFrames,
  enhanceVideoPlayback,
} from './client/asset-video-playback.js';
import {
  enhanceAssetAutoRenameOrdering,
  enhanceAssetRenames,
  enhanceAssetSelection,
} from './client/asset-ordering.js';
import { enhanceCategoryReorder } from './client/category-reorder.js';
import {
  directorySlugFromDisplayName,
  enhanceCategorySlugAutofill,
} from './client/category-slug-autofill.js';
import {
  enhanceBookContentReorder,
  enhanceBookHierarchyReorder,
  enhanceBookReorder,
  enhanceChapterPageReorder,
} from './client/dedicated-reorder.js';
import { enhanceCategoryDetails } from './client/category-details.js';
import { enhanceBackupVerification } from './client/settings-backup-verification.js';
import { enhanceSettingsCategoryDelete } from './client/settings-category-delete.js';
import {
  enhanceDashboardProjectTable,
  enhanceDashboardScheduling,
} from './client/dashboard.js';
import { enhanceDefaultsFetchSave } from './client/settings-defaults-fetch-save.js';
import { enhanceAssetCategoryPreferencesFetchSave } from './client/settings-asset-category-preferences-fetch-save.js';
import { enhanceNsfwFilterFetchSave } from './client/settings-nsfw-filter-fetch-save.js';
import { enhanceSocialPrepFetchSave } from './client/settings-social-prep-fetch-save.js';
import { enhanceReleaseNotificationSettings } from './client/settings-release-notifications.js';
import { enhanceOpenLocallyFetchSave } from './client/settings-open-locally-fetch-save.js';
import { enhanceSettingsFetchSave } from './client/settings-fetch-save.js';
import {
  enhancePageDefaultsFetchSave,
  enhanceProjectAssetsDefaultsFetchSave,
  enhanceProjectsDefaultsFetchSave,
  enhanceReleasesDefaultsFetchSave,
} from './client/projects-defaults-fetch-save.js';
import {
  enhanceNotesCodeBlocks,
  enhanceNotesEditor,
} from './client/notes-editor.js';
import { enhanceNotesAssetPicker } from './client/notes-asset-picker.js';
import { enhanceNoteConnections } from './client/note-connections.js';
import {
  enhanceNoteDialogUnsavedChanges,
  noteDialogIsDirty,
} from './client/note-dialog-dirty.js';
import { enhanceBookCoverUploads } from './client/book-cover-upload.js';
import { enhanceBookEditFetchSave } from './client/book-edit-fetch-save.js';
import { enhanceBookDefaultsFetchSave } from './client/book-defaults-fetch-save.js';
import { enhanceBookTransfer } from './client/book-transfer.js';
import { enhanceBookCreateDialog, enhanceBookCreateStandalone } from './client/book-create-dialog.js';
import { enhanceBookEditShelfDialog } from './client/book-edit-shelf-dialog.js';
import { enhanceSettingsCreationForms } from './client/settings-creation-forms.js';
import { enhanceChapterDialogs, enhancePageDeletionNotice } from './client/chapter-dialogs.js';
import { enhanceBookDetailDelete } from './client/dialog-record-delete.js';
import { enhancePageDeletionUndo } from './client/page-deletion-undo.js';
import { enhanceAssetEditDialog } from './client/asset-edit-dialog.js';
import { enhanceAutoRenameDialog } from './client/auto-rename-dialog.js';
import { enhanceRemoveMissingAssets } from './client/remove-missing-assets.js';
import {
  enhanceAssetViewerInfoCards,
  enhanceCalendarInfoCards,
  enhanceDashboardTitleInfoCards,
  enhanceProjectInfoCards,
} from './client/info-cards.js';
import {
  enhanceDatePickers,
  enhanceTimePickers,
} from './client/pickers.js';
import { enhanceNumberInputs } from './client/number-input.js';
import { enhanceProjectAssetsDefaultsScope } from './client/project-assets-defaults-scope.js';
import { enhanceReleaseSocialPrepAutoLaunch } from './client/release-social-prep-auto-launch.js';
import {
  AUTO_REFRESH_INTERVAL_MS,
  enhanceLogViewerAutoRefresh,
  formatLogTimestamp,
} from './client/log-viewer.js';
import {
  enhanceAssetViewerFilterDisclosures,
  enhanceDropdowns,
  enhanceProjectAssetCategoryFilter,
  syncCreatorCrateDropdownFromNative,
} from './client/dropdowns.js';

import {
  enhanceAssetGridSize,
  enhanceAssetGridStyle,
  enhanceAssetListSize,
  enhanceProjectGridSize,
} from './client/size-preferences.js';
import {
  closeAppDialogById,
  enhanceAppDialogs,
  enhanceAutoSubmit,
  enhanceProjectAssetCategoryManagement,
  openAppDialogById,
  setAppDialogBaseline,
} from './client/app-dialogs.js';
import {
  enhanceAppConfirmationControls,
  installAppConfirmationSubmitGate,
  requestAppConfirmation,
} from './client/confirm-dialog.js';
import { enhanceProjectOwnershipRecovery } from './client/project-ownership-recovery.js';
import { enhanceProcessingRecoveryDetails } from './client/processing-recovery-details.js';
import {
  enhanceUnifiedViewer,
  unifiedViewerFor,
} from './client/unified-viewer.js';
import { enhanceProjectAssetsViewer } from './client/project-assets-viewer.js';
import { enhanceAssetLibraryViewer } from './client/asset-library-viewer.js';
import { enhanceAssetDetailsViewer } from './client/asset-details-viewer.js';
import { enhanceReleaseAssetsViewer } from './client/release-assets-viewer.js';
import { enhanceReleaseDetailViewer } from './client/release-detail-viewer.js';
import { enhanceProjectDetailViewer } from './client/project-detail-viewer.js';
import { enhanceProjectRelatedNotes, projectRelatedNoteExpansion } from './client/project-related-notes.js';
import { enhanceProjectRelatedNoteEditor } from './client/project-related-note-editor.js';
import { enhanceProjectRelatedNotesOrder } from './client/project-related-notes-order.js';

import {
  beginAssetViewerDefaultsLiveRefresh,
  beginBookDetailDefaultsLiveRefresh,
  beginProjectAssetsDefaultsLiveRefresh,
  beginCalendarDefaultsLiveRefresh,
  beginProjectsDefaultsLiveRefresh,
  beginReleasesDefaultsLiveRefresh,
  createLiveRegionEngine,
  enhanceCalendarLiveFiltering,
  enhanceAssetLibraryLiveFiltering,
  enhanceProjectAssetsLiveFiltering,
  enhanceReleaseAssetsLiveFiltering,
  enhanceProjectsLiveFiltering,
  enhanceReleasesLiveFiltering,
  refreshAssetViewerLiveRegion,
  refreshCalendarLiveRegion,
  refreshBookDetailLiveRegion,
  refreshNotesBooksLiveRegion,
  refreshProjectAssetsDefaultsLiveRegion,
  refreshProjectsLiveRegion,
  refreshReleasesLiveRegion,
  refreshProjectAssetsAfterMutation,
  refreshProjectAssetsLiveRegion,
} from './client/live-regions.js';
export {
  enhanceAssetAutoRenameOrdering,
  enhanceAssetEditDialog,
  enhanceAutoRenameDialog,
  enhanceRemoveMissingAssets,
  enhanceAssetRenames,
  enhanceAssetSelection,
  enhanceNotesCodeBlocks,
  enhanceNotesEditor,
  enhanceNotesAssetPicker,
  enhanceNoteDialogUnsavedChanges,
  noteDialogIsDirty,
  enhanceAssetViewerInfoCards,
  enhanceCalendarInfoCards,
  enhanceDashboardTitleInfoCards,
  enhanceProjectInfoCards,
  enhanceDatePickers,
  enhanceTimePickers,
  enhanceCategoryReorder,
  directorySlugFromDisplayName,
  enhanceCategorySlugAutofill,
  enhanceBookContentReorder,
  enhanceBookEditFetchSave,
  enhanceBookHierarchyReorder,
  enhanceBookReorder,
  enhanceBookDefaultsFetchSave,
  enhanceBookTransfer,
  enhanceChapterPageReorder,
  enhanceDashboardProjectTable,
  enhanceDashboardScheduling,
  enhanceCategoryDetails,
  enhanceProjectOptionMutations,
  enhanceProjectOptionReorder,
  enhanceReleaseSignatureManagers,
  enhanceReleaseSignatures,
  enhanceReleaseScheduleDefaults,
  enhanceProjectOptionColorPickers,
  enhanceDefaultsFetchSave,
  enhanceAssetCategoryPreferencesFetchSave,
  enhanceNsfwFilterFetchSave,
  enhanceSocialPrepFetchSave,
  enhanceReleaseNotificationSettings,
  enhanceOpenLocallyFetchSave,
  enhanceSettingsFetchSave,
  enhanceProjectAssetsDefaultsFetchSave,
  enhanceProjectsDefaultsFetchSave,
  enhancePageDefaultsFetchSave,
  enhanceReleasesDefaultsFetchSave,
  enhanceAppConfirmationControls as enhanceConfirmations,
  enhanceNumberInputs,
  enhanceProjectAssetsDefaultsScope,
  enhanceReleaseSocialPrepAutoLaunch,
  AUTO_REFRESH_INTERVAL_MS,
  enhanceLogViewerAutoRefresh,
  formatLogTimestamp,
  enhanceAssetGridSize,
  enhanceAssetGridStyle,
  enhanceAssetListSize,
  enhanceProjectGridSize,
  closeAppDialogById,
  enhanceAppConfirmationControls,
  enhanceAppDialogs,
  enhanceAutoSubmit,
  enhanceProjectAssetCategoryManagement,
  openAppDialogById,
  setAppDialogBaseline,
  requestAppConfirmation,
  enhanceUnifiedViewer,
  unifiedViewerFor,
  enhanceProjectAssetsViewer,
  enhanceAssetLibraryViewer,
  enhanceAssetDetailsViewer,
  enhanceReleaseAssetsViewer,
  enhanceReleaseDetailViewer,
  enhanceProjectDetailViewer,
  enhanceProjectRelatedNotes,
  projectRelatedNoteExpansion,
  enhanceProjectRelatedNoteEditor,
  syncCreatorCrateDropdownFromNative,
  enhanceAssetViewerFilterDisclosures,
  enhanceDropdowns,
  enhanceProjectAssetCategoryFilter,
  enhancePreview,
  enhancePreviewMedia,
  enhanceProjectCards,
  enhanceAssetVideoPreview,
  enhanceVideoFrames,
  enhanceVideoPlayback,
  markPreviewFailed,
  markPreviewLoaded,
};

export {
  beginAssetViewerDefaultsLiveRefresh,
  beginBookDetailDefaultsLiveRefresh,
  beginProjectAssetsDefaultsLiveRefresh,
  beginCalendarDefaultsLiveRefresh,
  beginProjectsDefaultsLiveRefresh,
  beginReleasesDefaultsLiveRefresh,
  createLiveRegionEngine,
  enhanceCalendarLiveFiltering,
  enhanceAssetLibraryLiveFiltering,
  enhanceProjectAssetsLiveFiltering,
  enhanceReleaseAssetsLiveFiltering,
  enhanceProjectsLiveFiltering,
  enhanceReleasesLiveFiltering,
  refreshAssetViewerLiveRegion,
  refreshCalendarLiveRegion,
  refreshBookDetailLiveRegion,
  refreshNotesBooksLiveRegion,
  refreshProjectAssetsDefaultsLiveRegion,
  refreshProjectsLiveRegion,
  refreshReleasesLiveRegion,
  refreshProjectAssetsAfterMutation,
  refreshProjectAssetsLiveRegion,
};


if (typeof document !== 'undefined') {
  const run = () => {
    installAppConfirmationSubmitGate(document);
    enhancePreviewMedia(document);
    enhanceVideoPlayback(document);
    enhanceNumberInputs(document);
    enhanceNotesCodeBlocks(document);
    enhanceProjectCards(document);
    enhanceAutoSubmit(document);
    enhanceProjectOptionMutations(document);
    enhanceProjectOptionReorder(document);
    enhanceReleaseSignatureManagers(document);
    enhanceProjectOptionColorPickers(document);
    enhanceDefaultsFetchSave(document);
    enhanceAssetCategoryPreferencesFetchSave(document);
    enhanceNsfwFilterFetchSave(document);
    enhanceSocialPrepFetchSave(document);
    enhanceReleaseNotificationSettings(document);
    enhanceOpenLocallyFetchSave(document);
    enhanceCategoryReorder(document);
    enhanceCategorySlugAutofill(document);
    enhanceBookReorder(document);
    enhanceBookEditFetchSave(document);
    enhanceBookDefaultsFetchSave(document);
    enhanceBookTransfer(document);
    enhanceChapterPageReorder(document);
    enhanceBookContentReorder(document);
    enhanceNotesEditor(document);
    enhanceNoteConnections(document);
    enhanceAssetAutoRenameOrdering(document);
    enhanceCategoryDetails(document);
    enhanceAssetSelection(document);
    enhanceAssetRenames(document);
    enhanceAssetGridSize(document);
    enhanceAssetListSize(document);
    enhanceProjectGridSize(document);
    enhanceProjectAssetCategoryFilter(document);
    enhanceDropdowns(document);
    enhanceAssetGridStyle(document);
    enhanceReleaseSignatures(document);
    enhanceProjectsDefaultsFetchSave(document);
    enhanceReleasesDefaultsFetchSave(document);
    // WP14b: the Calendar per-control autosave binding (#calendar-defaults-form,
    // which posted to /settings/defaults on change) is retired; the combined
    // Filters & Defaults dialog saves only through the explicit transport
    // (enhanceCalendarFiltersDefaults below).
    // WP9b: the Asset Viewer per-control autosave binding is retired; the
    // combined Filters & Defaults dialog saves only through the explicit
    // transport (enhanceAssetLibraryFiltersDefaults below).
    enhanceProjectAssetsDefaultsScope(document);
    enhanceReleaseSocialPrepAutoLaunch(document);
    enhanceProjectAssetsDefaultsFetchSave(document);
    enhanceAppDialogs(document);
    enhanceAssetEditDialog(document);
    enhanceAutoRenameDialog(document);
    enhanceRemoveMissingAssets(document);
    enhanceReleaseScheduleDefaults(document);
    enhanceReleaseCreateDialog(document);
    enhanceReleaseCreateStandalone(document);
    enhanceReleaseCreateHandoff(document);
    enhanceReleaseEditDialog(document);
    enhanceReleaseArchive(document);
    enhanceReleaseDelete(document);
    enhanceReleasePublishDialog(document);
    enhanceProjectCreateDialog(document);
    enhanceBookCreateDialog(document);
    enhanceBookCreateStandalone(document);
    enhanceBookEditShelfDialog(document);
    enhanceSettingsCreationForms(document);
    enhanceChapterDialogs(document);
    enhancePageDeletionNotice(document);
    enhancePageDeletionUndo(document);
    enhanceBookDetailDelete(document);
    enhanceProjectEditDialog(document);
    enhanceProjectArchive(document);
    enhanceProjectDelete(document);
    enhanceProjectDetailRefresh(document);
    enhanceProjectRelatedNotes(document);
    enhanceProjectEditHostRefresh(document);
    enhanceReleaseDetailRefresh(document);
    enhanceNoteDialogUnsavedChanges(document);
    enhanceProjectRelatedNoteEditor(document);
    enhanceProjectRelatedNotesOrder(document);
    enhanceBookHierarchyReorder(document);
    enhanceLogViewerAutoRefresh(document);
    enhanceAssetViewerFilterDisclosures(document);
    enhanceAppConfirmationControls(document);
    enhanceSettingsCategoryDelete(document);
    enhanceBackupVerification(document);
    enhanceProjectOwnershipRecovery(document);
    enhanceProcessingRecoveryDetails(document);
    enhanceBookCoverUploads(document);
    enhanceProjectAssetCategoryManagement(document);
    enhanceProjectsLiveFiltering(document);
    // WP10b: the Projects combined Filters & Defaults dialog saves only through
    // the explicit transport; the legacy per-control autosave form is retired.
    enhanceProjectsFiltersDefaults(document);
    enhanceReleasesLiveFiltering(document);
    // WP12: the Releases combined Filters & Defaults dialog saves only through
    // the explicit transport; the legacy per-control autosave form is retired.
    enhanceReleasesFiltersDefaults(document);
    enhanceCalendarLiveFiltering(document);
    // WP14b: the Calendar combined Filters & Defaults dialog saves only through
    // the explicit transport; the legacy per-control autosave form is retired.
    enhanceCalendarFiltersDefaults(document);
    enhanceReleaseAssetsLiveFiltering(document);
    enhanceProjectAssetsLiveFiltering(document);
    enhanceAssetLibraryLiveFiltering(document);
    enhanceAssetLibraryFiltersDefaults(document);
    enhanceAssetViewerInfoCards(document);
    enhanceCalendarInfoCards(document);
    enhanceDashboardTitleInfoCards(document);
    enhanceDashboardProjectTable(document);
    enhanceDashboardScheduling(document);
    enhanceProjectInfoCards(document);
    enhanceDatePickers(document);
    enhanceTimePickers(document);
    // Image thumbnails and Slideshow open the unified viewer: each host binds
    // only where its own sequence is rendered.
    enhanceProjectAssetsViewer(document);
    enhanceAssetLibraryViewer(document);
    enhanceAssetDetailsViewer(document);
    enhanceReleaseAssetsViewer(document);
    enhanceReleaseDetailViewer(document);
    enhanceProjectDetailViewer(document);
    enhanceVideoFrames(document);
    enhanceAssetVideoPreview(document, openAppDialogById);
    enhanceUnifiedViewer(document);
  };

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', run, { once: true });
  } else {
    run();
  }
}
