//! Admission of imminent durable effects (RC02-D3 to RC02-D5).
//!
//! A recorded plan reserves nothing. Right before a shared filesystem call
//! is issued, its items, the smallest imminent effect or the inseparable
//! group the call executes (a capture and its replacement, or one ordered
//! movement plan with its intermediate names), are compared with the pending
//! items of every other unsettled operation of the same recorded scope and
//! either admitted, becoming pending, or refused, in one generation-guarded
//! `IMMEDIATE` transaction. Two admissions therefore never both see the
//! other's paths unprotected, and no transaction spans the filesystem call.
//! Protection then lasts as long as the existing item record keeps the item
//! pending: until its outcome shows nothing consequential is left, its
//! registration commits, or its restoration or explicit decision settles it.
//!
//! **Compatibility.** Only genuinely incompatible effects are refused, each
//! for a consequential failure it would cause:
//!
//! - Removing an entry from its path (a capture, a movement's source, a
//!   removal) is incompatible with any other pending effect on that entry or
//!   beneath it: it would carry away an unregistered output, an entry
//!   awaiting restoration or an uncertain effect's evidence.
//! - Creating an entry is incompatible with another operation's pending
//!   removal of that entry or of one of its ancestors: the creation would
//!   occupy the path that operation must restore or register, or recreate a
//!   directory it holds captured.
//! - Creating an entry is incompatible with another operation's creation of
//!   the same entry only once that creation's outcome is uncertain or keeps
//!   private data for an unresolved item. A creation in flight or applied is
//!   left to the filesystem: the no-replace primitive refuses whichever comes
//!   second, as a definite `Occupied` where the storage shows another entry
//!   took the name (`publish`), so no reservation decides which ordinary
//!   creation wins and the loser keeps no protection.
//! - An exclusive directory creation (`create_directory`, L3-D1) is
//!   incompatible with every other pending effect on its own entry or
//!   beneath it, in any state, in either admission order: what registers or
//!   compensates it is the empty directory it created, so nothing else may
//!   create, replace or remove that entry, nor create or remove anything in
//!   it (a publication would also create the missing directory itself),
//!   until its registration or compensation releases it. Toward its
//!   ancestors it is an ordinary creation.
//! - Effects on siblings, on a shared parent directory, or on the parent of
//!   another's creation are compatible. A copy's source is only read and
//!   takes part in no comparison.
//!
//! **Observation.** A decision that keeps an existing entry as it was
//! observed, without changing it (the enablement of a category whose
//! directory exists, `crate::category::creation`), records no effect of its
//! own; it is checked against the pending effects in its own transaction
//! ([`observed_conflict`]) as [`Mutation::Observe`]: incompatible with
//! another operation's pending removal of that entry or of an ancestor, and
//! with its pending exclusive creation of that entry, either of which can
//! take the observed entry away.
//!
//! **Directories.** A publication's missing directories are no item of
//! their own: they are created inside the publication's admitted call
//! (`Executing::publish_unless_stopped`), so the comparison of its path
//! already refused it while another operation holds one of them captured or
//! moved away, and its pending creation keeps them from being vacated.
//!
//! **Names.** Paths are compared on whole components within the scope's
//! storage binding, as its [`Names`] grant says; the original spelling is
//! never changed for the filesystem operations themselves.

use std::fmt;

use super::Scope;
use crate::persistence::PersistenceError;
use crate::persistence::records::{Effect, ItemState, OperationId, PendingEffect, PendingObligation, Write};

/// How the storage of a scope's binding compares names (RC02-D4a). No
/// existing binding records it, and storage can differ by share and even by
/// directory, so the composition grants it explicitly with the scope.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Names {
    /// The binding is established as case-sensitive: components compare
    /// byte for byte.
    Exact,
    /// Case-insensitive, or not established: components equal after Unicode
    /// default lowercase mapping may be one entry, and are compared as one,
    /// so an ambiguity never releases protection. An interim policy, not
    /// filesystem name equivalence: it does not reproduce any server's own
    /// comparison (normalization forms, trailing dots or spaces and short
    /// names are not modelled), and on case-sensitive storage it reports
    /// false conflicts between names differing only by case. Where the other
    /// entry is present, the filesystem's own lookup resolves aliasing.
    #[default]
    Folded,
}

impl Names {
    fn same(self, a: &str, b: &str) -> bool {
        a == b || (self == Names::Folded && a.to_lowercase() == b.to_lowercase())
    }

    /// Writes the key of `path` into `key`: two paths' keys are equal exactly
    /// where [`relation`] finds them the same, so many paths can be compared
    /// with many held ones without comparing each pair.
    pub(crate) fn key_into(self, path: &str, key: &mut String) {
        key.clear();
        for component in path.split('/').filter(|component| !component.is_empty()) {
            if !key.is_empty() {
                key.push('/');
            }
            if self == Names::Exact {
                key.push_str(component);
            } else if component.is_ascii() {
                key.extend(component.chars().map(|c| c.to_ascii_lowercase()));
            } else {
                key.push_str(&component.to_lowercase());
            }
        }
    }
}

/// What an effect does to one entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mutation {
    /// Creates the entry at the path: publication, copy, replacement,
    /// movement destination, restoration.
    Create,
    /// Creates the directory at the path exclusively (L3-D1): a creation
    /// whose registration, or refusal, depends on the directory at that
    /// path being the empty one it created. Toward ancestors it is a
    /// creation; on the same entry and beneath it it is incompatible with
    /// every other pending effect, whatever that effect's state, so while it
    /// is pending no other operation creates, replaces, removes or fills
    /// that entry and its empty-only compensation can only find its own
    /// directory there.
    CreateDirectory,
    /// Removes the entry from the path: capture, movement source, removal.
    Vacate,
    /// Keeps the existing entry at the path as it was observed, changing
    /// nothing: never a recorded effect, only the footprint of a decision
    /// checked by [`observed_conflict`].
    Observe,
}

/// The entries an item's effect mutates.
pub(crate) fn footprint<'p>(
    effect: Effect,
    path: &'p str,
    source_path: Option<&'p str>,
) -> Vec<(Mutation, &'p str)> {
    match effect {
        Effect::Publish | Effect::Copy | Effect::Replace => vec![(Mutation::Create, path)],
        Effect::CreateDirectory => vec![(Mutation::CreateDirectory, path)],
        Effect::Capture | Effect::Remove => vec![(Mutation::Vacate, path)],
        Effect::Move => std::iter::once((Mutation::Create, path))
            .chain(source_path.map(|source| (Mutation::Vacate, source)))
            .collect(),
    }
}

/// Where `a` lies relative to `b`, on whole components.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Relation {
    Same,
    /// `a` is a strict ancestor of `b`.
    Ancestor,
    /// `a` lies strictly beneath `b`.
    Descendant,
    Unrelated,
}

pub(crate) fn relation(a: &str, b: &str, names: Names) -> Relation {
    let mut a = a.split('/').filter(|c| !c.is_empty());
    let mut b = b.split('/').filter(|c| !c.is_empty());
    loop {
        match (a.next(), b.next()) {
            (None, None) => return Relation::Same,
            (None, Some(_)) => return Relation::Ancestor,
            (Some(_), None) => return Relation::Descendant,
            (Some(x), Some(y)) if names.same(x, y) => {}
            _ => return Relation::Unrelated,
        }
    }
}

/// Whether a mutation excludes every effect beneath its entry: a removal
/// would carry it away, and an exclusive directory creation needs its
/// directory empty until it is registered or compensated.
fn excludes_beneath(mutation: Mutation) -> bool {
    matches!(mutation, Mutation::Vacate | Mutation::CreateDirectory)
}

fn incompatible(own: Mutation, relation: Relation, other: Mutation, state: ItemState) -> bool {
    match relation {
        Relation::Unrelated => false,
        Relation::Ancestor => excludes_beneath(own),
        Relation::Descendant => excludes_beneath(other),
        Relation::Same if own == Mutation::Observe => excludes_beneath(other),
        Relation::Same => !(own == Mutation::Create
            && other == Mutation::Create
            && matches!(state, ItemState::Planned | ItemState::Applied)),
    }
}

/// The pending effect of another operation that an admission refused for.
#[derive(Debug, PartialEq, Eq)]
pub struct Conflict {
    /// This operation's affected path.
    pub path: String,
    pub operation_id: OperationId,
    pub ordinal: u32,
    /// The other item's path that holds it.
    pub held: String,
}

impl fmt::Display for Conflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "not admitted: {} is incompatible with the unsettled effect of operation {} item {} on {}",
            self.path,
            self.operation_id.as_str(),
            self.ordinal,
            self.held
        )
    }
}

/// The first pending effect of another operation under `scope` that is
/// incompatible with an effect of `own` mutating `footprint`, read in the
/// caller's transaction so that the decision and the write it authorizes
/// see the same records.
pub(crate) fn conflict(
    w: &Write<'_>,
    scope: &Scope,
    own: &OperationId,
    footprint: &[(Mutation, &str)],
) -> Result<Option<Conflict>, PersistenceError> {
    let others = w.pending_effects(scope.project_id, &scope.root_label, own)?;
    Ok(first_conflict(footprint, &others, scope.names))
}

/// The first pending effect, of any unsettled operation under `scope`, that
/// is incompatible with keeping the existing entry at `path` as it was
/// observed ([`Mutation::Observe`]), read in the caller's transaction so that
/// the decision that relies on the observation commits only where no such
/// effect is pending. Rows are read one at a time and the reading stops at
/// the first such effect, holding nothing per row.
pub(crate) fn observed_conflict(w: &Write<'_>, scope: &Scope, path: &str) -> Result<Option<PendingObligation>, PersistenceError> {
    let names = scope.names;
    w.first_pending_effect(scope.project_id, &scope.root_label, &mut |effect, held_path, source| {
        footprint(effect, held_path, source).into_iter().any(|(theirs, held)| {
            incompatible(Mutation::Observe, relation(path, held, names), theirs, ItemState::Planned)
        })
    })
}

pub(crate) fn first_conflict(
    footprint: &[(Mutation, &str)],
    others: &[PendingEffect],
    names: Names,
) -> Option<Conflict> {
    for other in others {
        let held = self::footprint(other.effect, &other.path, other.source_path.as_deref());
        for &(own, path) in footprint {
            for &(theirs, held_path) in &held {
                let related = relation(path, held_path, names);
                if incompatible(own, related, theirs, other.state) {
                    return Some(Conflict {
                        path: path.to_owned(),
                        operation_id: other.operation_id.clone(),
                        ordinal: other.ordinal,
                        held: held_path.to_owned(),
                    });
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn other(effect: Effect, path: &str, source: Option<&str>, state: ItemState) -> PendingEffect {
        PendingEffect {
            operation_id: OperationId::parse(&format!("{:032x}", 9)).unwrap(),
            ordinal: 0,
            effect,
            path: path.to_owned(),
            source_path: source.map(str::to_owned),
            state,
        }
    }

    #[test]
    fn components_are_compared_whole_and_as_the_binding_grants() {
        use Relation::*;
        assert_eq!(relation("art/a", "art/ab", Names::Folded), Unrelated);
        assert_eq!(relation("art/ab", "art/a", Names::Exact), Unrelated);
        assert_eq!(relation("art", "art/a", Names::Exact), Ancestor);
        assert_eq!(relation("art/a/b.png", "art/a", Names::Exact), Descendant);
        assert_eq!(relation("Exports/Cover.png", "exports/cover.png", Names::Exact), Unrelated);
        assert_eq!(relation("Exports/Cover.png", "exports/cover.png", Names::Folded), Same);
        assert_eq!(relation("ÉTÉ/x", "été/x", Names::Folded), Same);
        assert_eq!(relation("EXPORTS", "exports/cover.png", Names::Folded), Ancestor);
        assert_eq!(Names::default(), Names::Folded);
    }

    #[test]
    fn only_genuinely_incompatible_effects_conflict() {
        use ItemState::{Applied, NotApplied, Planned, Uncertain};
        let create = [(Mutation::Create, "out/a.png")];
        let vacate = [(Mutation::Vacate, "out/a.png")];
        let names = Names::Exact;
        let conflicts = |own: &[(Mutation, &str)], held: PendingEffect| {
            first_conflict(own, &[held], names).is_some()
        };
        // Ordinary creations of one name are left to the no-replace primitive
        // while the other is in flight or applied, but not once it is
        // uncertain or keeps data for an unresolved item.
        assert!(!conflicts(&create, other(Effect::Publish, "out/a.png", None, Planned)));
        assert!(!conflicts(&create, other(Effect::Publish, "out/a.png", None, Applied)));
        assert!(conflicts(&create, other(Effect::Publish, "out/a.png", None, Uncertain)));
        assert!(conflicts(&create, other(Effect::Replace, "out/a.png", None, NotApplied)));
        // A creation where another holds the entry captured, or moved away.
        assert!(conflicts(&create, other(Effect::Capture, "out/a.png", None, Applied)));
        assert!(conflicts(&create, other(Effect::Move, "x/b.png", Some("out/a.png"), Applied)));
        // ... or holds an ancestor captured; a shared parent is no conflict.
        assert!(conflicts(&create, other(Effect::Capture, "out", None, Applied)));
        assert!(!conflicts(&create, other(Effect::Publish, "out", None, Applied)));
        assert!(!conflicts(&create, other(Effect::Publish, "out/b.png", None, Uncertain)));
        // Removing an entry another operation still needs, or its ancestor.
        assert!(conflicts(&vacate, other(Effect::Publish, "out/a.png", None, Applied)));
        assert!(conflicts(&vacate, other(Effect::Publish, "out/a.png", None, Planned)));
        assert!(conflicts(
            &[(Mutation::Vacate, "out")],
            other(Effect::Publish, "out/a.png", None, Applied)
        ));
        assert!(!conflicts(&vacate, other(Effect::Publish, "out/ab.png", None, Applied)));
        // A copy's source is only read.
        assert!(!conflicts(&vacate, other(Effect::Copy, "c/a.png", Some("out/a.png"), Planned)));
        assert!(!conflicts(&create, other(Effect::Copy, "c/a.png", Some("out/a.png"), Planned)));
        // Spelling matters only as the binding grants.
        let alias = other(Effect::Capture, "Out/A.png", None, Applied);
        assert!(first_conflict(&create, &[alias], Names::Folded).is_some());
        let alias = other(Effect::Capture, "Out/A.png", None, Applied);
        assert!(first_conflict(&create, &[alias], Names::Exact).is_none());
    }

    #[test]
    fn an_exclusive_directory_creation_holds_its_entry_alone() {
        use ItemState::{Applied, NotApplied, Planned, Uncertain};
        let directory = [(Mutation::CreateDirectory, "wm")];
        for state in [Planned, Applied, Uncertain, NotApplied] {
            for effect in [Effect::Publish, Effect::CreateDirectory, Effect::Capture, Effect::Replace] {
                let held = other(effect, "wm", None, state);
                assert!(first_conflict(&directory, &[held], Names::Exact).is_some(), "{effect:?} {state:?}");
            }
            // Every other creation of the entry is refused while it is pending.
            let pending = other(Effect::CreateDirectory, "wm", None, state);
            assert!(first_conflict(&[(Mutation::Create, "wm")], &[pending], Names::Exact).is_some());
        }
        // Folded names compare as one entry; exact ones as the binding says.
        assert!(first_conflict(&directory, &[other(Effect::CreateDirectory, "WM", None, Planned)], Names::Folded).is_some());
        assert!(first_conflict(&directory, &[other(Effect::CreateDirectory, "WM", None, Planned)], Names::Exact).is_none());
        // Nothing may be created, replaced, moved in or out, or captured
        // beneath it while it is pending, whichever was admitted first: the
        // descendant refused while the directory creation is pending, and the
        // directory creation refused while the descendant effect is.
        let beneath = [
            (Effect::Publish, "wm/a.png", None),
            (Effect::Copy, "wm/a.png", Some("art/a.png")),
            (Effect::Replace, "wm/a.png", None),
            (Effect::Move, "wm/a.png", Some("art/a.png")),
            (Effect::Move, "art/a.png", Some("wm/a.png")),
            (Effect::Capture, "wm/a", None),
            (Effect::Remove, "wm/a/b.png", None),
            (Effect::CreateDirectory, "WM/x", None),
        ];
        for state in [Planned, Applied, Uncertain, NotApplied] {
            for (effect, path, source) in beneath {
                let held = other(effect, path, source, state);
                assert!(first_conflict(&directory, &[held], Names::Folded).is_some(), "{effect:?} {path} {state:?}");
                let own = footprint(effect, path, source);
                let pending = other(Effect::CreateDirectory, "wm", None, state);
                assert!(first_conflict(&own, &[pending], Names::Folded).is_some(), "{effect:?} {path} {state:?}");
            }
        }
        // Vacating it or its ancestor is incompatible, as is creating it
        // while an ancestor is vacated; creating its ancestor is not.
        assert!(first_conflict(&[(Mutation::Vacate, "wm")], &[other(Effect::CreateDirectory, "wm", None, Applied)], Names::Exact).is_some());
        assert!(first_conflict(&[(Mutation::CreateDirectory, "a/wm")], &[other(Effect::Capture, "a", None, Applied)], Names::Exact).is_some());
        assert!(first_conflict(&[(Mutation::CreateDirectory, "a/wm")], &[other(Effect::Publish, "a", None, Applied)], Names::Exact).is_none());
        assert!(first_conflict(&[(Mutation::Create, "a")], &[other(Effect::CreateDirectory, "a/wm", None, Applied)], Names::Exact).is_none());
        // Siblings and names that only share a prefix are independent, and
        // exact names compare as the binding says.
        assert!(first_conflict(&directory, &[other(Effect::CreateDirectory, "art", None, Applied)], Names::Exact).is_none());
        assert!(first_conflict(&directory, &[other(Effect::Publish, "wm2/a.png", None, Applied)], Names::Folded).is_none());
        assert!(first_conflict(&[(Mutation::Create, "art/a.png")], &[other(Effect::CreateDirectory, "wm", None, Applied)], Names::Folded).is_none());
        assert!(first_conflict(&directory, &[other(Effect::Publish, "WM/a.png", None, Applied)], Names::Exact).is_none());
    }

    #[test]
    fn an_observed_entry_conflicts_only_with_what_can_take_it_away() {
        use ItemState::{Applied, Planned};
        let observed = |held: PendingEffect, names| {
            let footprint = footprint(held.effect, &held.path, held.source_path.as_deref());
            footprint.into_iter().any(|(theirs, path)| {
                incompatible(Mutation::Observe, relation("wm", path, names), theirs, held.state)
            })
        };
        // Its removal, its ancestor's removal, a movement away and another's
        // exclusive creation of the entry take the observed entry away.
        assert!(observed(other(Effect::Capture, "wm", None, Applied), Names::Exact));
        assert!(observed(other(Effect::Remove, "", None, Planned), Names::Exact));
        assert!(observed(other(Effect::Move, "art", Some("wm"), Planned), Names::Exact));
        assert!(observed(other(Effect::CreateDirectory, "WM", None, Planned), Names::Folded));
        // Ordinary creations of the entry, effects beneath it, siblings and
        // a copy's source leave it in place.
        assert!(!observed(other(Effect::Publish, "wm", None, Planned), Names::Exact));
        assert!(!observed(other(Effect::Publish, "wm/a.png", None, Applied), Names::Exact));
        assert!(!observed(other(Effect::Capture, "wm/a.png", None, Applied), Names::Exact));
        assert!(!observed(other(Effect::CreateDirectory, "art", None, Applied), Names::Exact));
        assert!(!observed(other(Effect::Copy, "art/a", Some("wm"), Planned), Names::Exact));
        assert!(!observed(other(Effect::CreateDirectory, "WM", None, Planned), Names::Exact));
    }
}
