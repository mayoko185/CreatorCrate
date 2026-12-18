//! The application's required migrations: every file the application ships
//! in `migrations/`, by exact filename, in the application's order.
//! Initialization succeeds only once each of them is recorded in
//! `schema_migrations` under that filename, whatever directory it was given,
//! so a directory missing a shipped file cannot produce a database that
//! reports itself initialized without that file's schema.
//!
//! This is a list of names, not a second ledger: `schema_migrations` stays
//! the only record of what was applied, and the SQL stays in the files. An
//! application migration added to `migrations/` must be appended here in the
//! same change; the `the_required_inventory_is_the_repository_migrations`
//! test fails until both agree.

use std::collections::HashSet;

use super::{InitializeError, Migration};

pub(crate) const REQUIRED: [&str; 60] = [
    "001_initial.sql",
    "002_add_completed_status.sql",
    "003_remove_project_priority.sql",
    "004_add_primary_image_provenance.sql",
    "005_add_notes_table.sql",
    "006_add_note_associations.sql",
    "007_add_asset_picker_order_index.sql",
    "008_add_note_hierarchy.sql",
    "009_add_note_book_id.sql",
    "010_add_book_contents.sql",
    "011_add_watermark_asset_provenance.sql",
    "012_add_watermark_generated_variant.sql",
    "013_add_generated_artifacts.sql",
    "014_add_managed_watermarks.sql",
    "015_add_watermark_scale_maps.sql",
    "016_add_processing_presets.sql",
    "017_add_project_watermarks.sql",
    "018_add_project_watermark_asset_provenance.sql",
    "019_add_global_watermark_sources.sql",
    "020_retire_project_watermarks.sql",
    "021_clear_processing_preset_scale_map_bindings.sql",
    "022_add_project_type.sql",
    "023_drop_generated_watermark_asset_id.sql",
    "024_add_project_page_defaults.sql",
    "025_add_book_primary_images.sql",
    "026_add_application_logs.sql",
    "027_add_social_preparation.sql",
    "028_remove_release_asset_source_role.sql",
    "029_add_managed_assets.sql",
    "030_add_book_page_preview_settings.sql",
    "031_add_note_revisions.sql",
    "032_remove_project_scheduling.sql",
    "033_remove_project_option_checks.sql",
    "034_make_project_options_deletable.sql",
    "035_add_project_page_default_scopes.sql",
    "036_add_manual_social_preparation_states.sql",
    "037_add_manual_social_post_confirmation.sql",
    "038_add_release_social_platform_selection.sql",
    "039_add_asset_source_animation.sql",
    "040_add_asset_source_generation.sql",
    "041_add_generated_image_publications.sql",
    "042_add_project_directory_ownership.sql",
    "043_add_release_notifications.sql",
    "044_add_generated_output_provenance.sql",
    "045_add_processing_recovery_evidence.sql",
    "046_add_note_deletion_snapshots.sql",
    "047_add_generated_image_input_fingerprint.sql",
    "048_add_project_related_note_order.sql",
    "049_add_creation_operations.sql",
    "050_add_note_creation_operations.sql",
    "051_add_release_creation_operations.sql",
    "052_add_book_creation_operations.sql",
    "053_add_chapter_creation_operations.sql",
    "054_add_release_signature_creation_operations.sql",
    "055_add_settings_creation_operations.sql",
    "056_add_project_asset_category_creation_operations.sql",
    "057_add_project_option_creation_operations.sql",
    "058_add_processing_preset_creation_operations.sql",
    "059_add_processing_preset_import_batches.sql",
    "060_add_social_prep_creation_operations.sql",
];

/// Refuses, before anything is applied, when a required migration is neither
/// recorded nor among the files read: applying the others would leave the
/// database short of it however the run ends. A recorded migration needs no
/// file; recorded history is never reapplied or questioned for its absence.
pub(super) fn require_available(recorded: &HashSet<String>, migrations: &[Migration]) -> Result<(), InitializeError> {
    let available: HashSet<&str> = migrations.iter().map(|m| m.filename.as_str()).collect();
    missing(|name| recorded.contains(name) || available.contains(name), false)
}

/// Refuses unless every required migration is recorded by its exact
/// filename: the condition of reporting the database initialized.
pub(super) fn require_recorded(recorded: &HashSet<String>) -> Result<(), InitializeError> {
    missing(|name| recorded.contains(name), true)
}

fn missing(present: impl Fn(&str) -> bool, after_migrating: bool) -> Result<(), InitializeError> {
    let missing: Vec<&'static str> = REQUIRED.iter().copied().filter(|name| !present(name)).collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(InitializeError::Incomplete { missing, after_migrating })
    }
}
