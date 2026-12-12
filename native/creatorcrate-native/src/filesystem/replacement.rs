//! Complete authorized replacement of a public file, and atomic replacement
//! of an overwrite-authorized private file.
//!
//! A public file is replaced by composing the accepted operations, never by
//! an overwriting rename: the authorized incumbent is captured into a
//! retention slot (`movement::capture`), then the completed candidate stage
//! is published under the freed name by the no-replace hard-link publication
//! (`Workspace::publish`). An occupant that the caller does not authorize, or
//! that is not a regular file, is refused before anything moves; one that
//! appears after the capture is refused by the publication. Each of the two
//! mutations takes its own final stop decision after its preliminary steps,
//! and its outcome is settled as reported.
//!
//! The captured incumbent is returned as a `Retained` entry. Nothing here
//! restores or disposes of it, and nothing is retried or reversed: an
//! unpublished replacement keeps both the incumbent and the candidate, and an
//! uncertain step stops the operation with everything kept. Registration,
//! later restoration or disposal and recovery belong to callers and to the
//! durable-effect stage.
//!
//! A private file whose replacement the composition explicitly authorizes,
//! such as a preview pointer, is instead replaced by one overwriting rename
//! (`Workspace::replace_private`). It is never a fallback for public
//! replacement, publication or movement.

use std::path::PathBuf;

use rustix::fs::{AtFlags, FileType, Stat};
use rustix::io::Errno;

use super::movement::{self, Capture, Checked, Retained};
use super::publish::{Publication, Published, Unpublished};
use super::read::{EntryKind, entry_kind};
use super::workspace::{
    ContainedRoot, Flow, FsError, FsErrorKind, Stage, Workspace, WorkspaceArea, classify,
    classify_after, failure, plain_name, relative_path,
};

const UNUSED: &str = "a replacement removes only its verified candidate stage, then the workspace if empty";
const CANDIDATE: &str = "it holds the replacement candidate of a captured incumbent";

/// What a replacement may do with the destination name. An authorization
/// check receives the occupant ([`Occupant`]) once the capture's own
/// preliminary steps have succeeded, immediately before its final stop
/// decision and its rename, and accepts it only if it is the incumbent the
/// caller is authorized to replace; its refusal is the capture's, with
/// nothing moved. A stop observed during or after the check wins.
pub enum Authority<'f> {
    /// Publish only to a free name; any occupant is refused.
    FreeOnly,
    /// Capture the occupant if the check authorizes it; a free name is
    /// published to directly.
    IncumbentIfPresent(&'f dyn Fn(&Occupant<'_>) -> Result<(), FsError>),
    /// The authorized incumbent must be present; a free name is refused.
    IncumbentRequired(&'f dyn Fn(&Occupant<'_>) -> Result<(), FsError>),
}

/// The occupant an authorization check decides on: its no-follow lookup,
/// taken on the same parent directory and name that the capture then moves,
/// where the check may also open it, without following a link, to read what
/// it holds.
pub struct Occupant<'o> {
    pub directory: &'o ContainedRoot,
    pub name: &'o str,
    pub found: &'o Stat,
}

/// The step of a replacement an outcome belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Capture,
    Publication,
}

/// The outcome of `replace`. `cleanup` reports private data that could not
/// be removed; it never makes a settled outcome a failure.
pub enum Replacement<'a> {
    /// Nothing was changed: a stop (`error` is `None`) or a definite refusal
    /// at `phase`. The destination is as it was. The unused candidate stage
    /// was removed if it was shown to be the workspace's own, then the
    /// workspace if that left it empty; `cleanup` reports anything kept.
    Unchanged {
        phase: Phase,
        error: Option<FsError>,
        cleanup: Vec<FsError>,
    },
    /// The candidate is public under the destination name. `incumbent` holds
    /// the captured incumbent when one was replaced; it stays retained until
    /// its explicitly authorized restoration or disposal.
    Published {
        published: Published,
        incumbent: Option<Retained<'a>>,
        cleanup: Vec<FsError>,
    },
    /// The incumbent was captured, but its replacement was stopped (`error`
    /// is `None`) or definitely refused. Both are kept: the incumbent in its
    /// slot, and the complete candidate `stage` in its `candidate` workspace,
    /// which is retained.
    CapturedUnpublished {
        error: Option<FsError>,
        incumbent: Retained<'a>,
        candidate: Workspace<'a>,
        stage: Stage,
    },
    /// The outcome of `phase` is unknown, and nothing further was attempted.
    /// `incumbent` is the capture's retained entry (unsettled when the
    /// capture itself is uncertain); `candidate` is where the candidate
    /// stage is kept.
    Uncertain {
        phase: Phase,
        error: FsError,
        incumbent: Option<Retained<'a>>,
        candidate: PathBuf,
    },
}

/// Replaces the regular file `name` in `destination` with the completed
/// `stage` of the `candidate` workspace, as `authority` permits. A captured
/// incumbent goes to a new slot of `retention`. The candidate workspace, the
/// retention area and the destination must share a mount; otherwise the
/// capture or publication is refused as `Unsupported` and nothing is copied
/// instead. Before a capture, a candidate on another mount than the
/// destination is refused, so the incumbent stays at its name. `decide` is
/// consulted once before each mutation, and once on a refusal before any.
///
/// The candidate workspace is retained from the start, so neither the result
/// nor a drop or unwinding removes it recursively. When no incumbent was
/// captured and the candidate was not published, only a stage shown to be
/// the workspace's own is removed, then the workspace if that leaves it
/// empty; after a publication only the emptied workspace is removed.
/// Anything else in the workspace is kept.
///
/// The caller holds the resource grants for the destination for the whole
/// call.
pub fn replace<'a>(
    candidate: Workspace<'a>,
    stage: Stage,
    destination: &ContainedRoot,
    name: &str,
    authority: Authority<'_>,
    retention: &'a WorkspaceArea,
    mut decide: impl FnMut() -> Flow,
) -> Replacement<'a> {
    // Before any path can return or unwind: the candidate workspace is
    // never removed recursively here, only its verified stage and then the
    // workspace if empty, so nothing else in it is ever destroyed.
    retain_candidate(&candidate);
    let phase = first_phase(&authority);
    if let Err(error) = candidate.check_owns(&stage) {
        let error = (decide() == Flow::Continue).then_some(error);
        return Replacement::Unchanged {
            phase,
            error,
            cleanup: candidate.remove_empty().err().into_iter().collect(),
        };
    }
    // Capture is consequential, so a candidate that cannot be published to
    // the destination's mount is refused before it.
    let prepared = plain_name(name).and_then(|_| match authority {
        Authority::FreeOnly => Ok(()),
        _ => candidate.check_same_mount(destination, &format!("replace {name}")),
    });
    if let Err(error) = prepared {
        let error = (decide() == Flow::Continue).then_some(error);
        return unchanged(phase, error, candidate, stage, Vec::new());
    }
    // Everything a published replacement reports is made before the
    // capture, its first consequential effect (AR-01): where the candidate
    // is kept, the published name, and room for the two cleanup reports a
    // capture's slot and the emptied candidate can add.
    let kept_at = candidate.location().join(&stage.name);
    let published = name.to_owned();
    let mut cleanup = Vec::with_capacity(2);
    let (authorizes, required) = match authority {
        Authority::FreeOnly => {
            let names = (kept_at, published);
            return publish(candidate, stage, names, destination, name, None, cleanup, decide);
        }
        Authority::IncumbentIfPresent(check) => (check, false),
        Authority::IncumbentRequired(check) => (check, true),
    };
    candidate.retain(CANDIDATE);
    // The capture looks the name up in `destination` itself, so the check
    // sees the entry the rename then moves.
    let check = |found: &Stat| {
        authorizes(&Occupant {
            directory: destination,
            name,
            found,
        })
    };
    let captured = movement::capture_checked(
        destination,
        name,
        EntryKind::File,
        retention,
        check,
        &mut decide,
    );
    let incumbent = match captured {
        Checked::Absent { cleanup: slot, .. } if !required => {
            cleanup.extend(slot);
            let names = (kept_at, published);
            return publish(candidate, stage, names, destination, name, None, cleanup, decide);
        }
        Checked::Absent { error, cleanup: slot } => {
            cleanup.extend(slot);
            return unchanged(Phase::Capture, Some(error), candidate, stage, cleanup);
        }
        Checked::Capture(captured) => captured,
    };
    let incumbent = match incumbent {
        Capture::Captured(retained) => retained,
        Capture::Uncertain { mut error, retained } => {
            error.note(format_args!(
                "; the replacement candidate is kept at {}",
                kept_at.display()
            ));
            return Replacement::Uncertain {
                phase: Phase::Capture,
                error,
                incumbent: Some(retained),
                candidate: kept_at,
            };
        }
        Capture::Stopped { cleanup: slot } => {
            cleanup.extend(slot);
            return unchanged(Phase::Capture, None, candidate, stage, cleanup);
        }
        Capture::Refused { error, cleanup: slot } => {
            cleanup.extend(slot);
            return unchanged(Phase::Capture, Some(error), candidate, stage, cleanup);
        }
    };
    let names = (kept_at, published);
    publish(candidate, stage, names, destination, name, Some(incumbent), cleanup, decide)
}

/// Retains a workspace handed over as a replacement candidate, so neither a
/// drop nor unwinding removes it recursively. A caller that may refuse the
/// candidate before `replace` or `refuse` runs retains it first, so the
/// workspace it hands back is as safe to drop as one `replace` settled.
pub(crate) fn retain_candidate(candidate: &Workspace<'_>) {
    candidate.retain(UNUSED);
}

fn first_phase(authority: &Authority<'_>) -> Phase {
    match authority {
        Authority::FreeOnly => Phase::Publication,
        _ => Phase::Capture,
    }
}

/// Settles a replacement that a caller refused definitely before `replace`
/// could run, such as when the destination's parent cannot be opened, as
/// `replace` settles its own definite refusals before any mutation: the
/// candidate stage is removed only if it is the workspace's own, then the
/// workspace only if that leaves it empty. Nothing else in the workspace,
/// such as another stage, is removed, including when the retained
/// workspace is dropped.
pub(crate) fn refuse<'a>(
    candidate: Workspace<'a>,
    stage: Stage,
    authority: &Authority<'_>,
    error: FsError,
) -> Replacement<'a> {
    retain_candidate(&candidate);
    let phase = first_phase(authority);
    if candidate.check_owns(&stage).is_err() {
        return Replacement::Unchanged {
            phase,
            error: Some(error),
            cleanup: candidate.remove_empty().err().into_iter().collect(),
        };
    }
    unchanged(phase, Some(error), candidate, stage, Vec::new())
}

/// Publishes the candidate `stage` under `name`, validated by the caller.
/// `names` are where the stage is kept and the name a success reports, both
/// made before the capture, so a published replacement allocates nothing
/// between the capture and its result.
fn publish<'a>(
    candidate: Workspace<'a>,
    stage: Stage,
    (kept_at, published): (PathBuf, String),
    destination: &ContainedRoot,
    name: &str,
    incumbent: Option<Retained<'a>>,
    mut cleanup: Vec<FsError>,
    decide: impl FnOnce() -> Flow,
) -> Replacement<'a> {
    let (error, stage) = match candidate.publish_checked(stage, destination, name, published, decide) {
        Ok(Publication::Published(published)) => {
            cleanup.extend(candidate.remove_empty().err());
            return Replacement::Published {
                published,
                incumbent,
                cleanup,
            };
        }
        Ok(Publication::Stopped(stage)) => (None, stage),
        Err(Unpublished {
            error,
            stage: Some(stage),
        }) => (Some(error), stage),
        // The candidate workspace is retained and the error names it.
        Err(Unpublished { error, stage: None }) => {
            return Replacement::Uncertain {
                phase: Phase::Publication,
                error,
                incumbent,
                candidate: kept_at,
            };
        }
    };
    match incumbent {
        Some(incumbent) => Replacement::CapturedUnpublished {
            error,
            incumbent,
            candidate,
            stage,
        },
        None => unchanged(Phase::Publication, error, candidate, stage, cleanup),
    }
}

/// Discards the owned candidate stage of a replacement that changed nothing,
/// then the workspace only if that leaves it empty. Nothing else in the
/// workspace is removed; if the stage is not, the retained workspace is kept
/// whole, including when it is dropped.
fn unchanged<'a>(
    phase: Phase,
    error: Option<FsError>,
    candidate: Workspace<'a>,
    stage: Stage,
    mut cleanup: Vec<FsError>,
) -> Replacement<'a> {
    // Reached after a link that was refused or stopped: what it reports is
    // written as after an effect.
    let removed = candidate
        .dir()
        .remove_file(&stage.name)
        .map_err(|e| {
            let at = candidate.shown(Some(&stage.name));
            let mut error = classify_after(format_args!("remove candidate stage {at}"), e);
            error.note(format_args!("; the workspace is kept with its contents"));
            error
        })
        .and_then(|()| candidate.remove_empty());
    cleanup.extend(removed.err());
    Replacement::Unchanged {
        phase,
        error,
        cleanup,
    }
}

/// A root the composition binds only over controlled private storage whose
/// files it explicitly authorizes to be overwritten, such as the preview
/// cache's pointers, and only where that named storage provides atomic
/// replacement. The grant is the composition's: it is not inferred from a
/// path, probed or verified per operation. It is never bound over public
/// storage, and holding one is the only authority `replace_private` accepts.
pub struct PrivateRoot {
    root: ContainedRoot,
}

impl PrivateRoot {
    pub fn overwrite_authorized(root: ContainedRoot) -> PrivateRoot {
        PrivateRoot { root }
    }
}

impl Workspace<'_> {
    /// Replaces the private file at relative `path` beneath `target`, or
    /// creates it if absent, with the completed `stage` by one overwriting
    /// rename; the previous file is not kept. Through the rename the path
    /// names either the previous file or the complete new one only on
    /// storage that the composition's grant of `PrivateRoot` vouches for;
    /// nothing here guarantees it otherwise. The workspace must be on the
    /// target's mount.
    ///
    /// The parent is opened without following links and an existing target
    /// must be a regular file; then `decide` is consulted once, and a stop
    /// or a refusal by these steps hands the stage back. Only a successful
    /// rename is `Published`: once it is issued, every failure is
    /// `Uncertain`, and the workspace is retained, as after an uncertain
    /// publication; the stage may already have been renamed into place.
    pub fn replace_private(
        &self,
        stage: Stage,
        target: &PrivateRoot,
        path: &str,
        decide: impl FnOnce() -> Flow,
    ) -> Result<Publication, Unpublished> {
        let what = format!("replace private file {path}");
        let prepared = self
            .check_owns(&stage)
            .and_then(|()| relative_path(path))
            .and_then(|_| movement::parent(&target.root, path, &what))
            .and_then(|(parent, name)| {
                replaceable(&parent, name, &what)?;
                Ok((parent, name))
            });
        if decide() == Flow::Stop {
            return Ok(Publication::Stopped(stage));
        }
        let (parent, name) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                return Err(Unpublished {
                    error,
                    stage: Some(stage),
                });
            }
        };
        let renamed = rustix::fs::renameat(self.dir(), stage.name.as_str(), &parent.dir, name);
        if let Err(errno) = renamed {
            // No returned failure establishes that the previous file is
            // intact: Linux CIFS can unlink an existing target and retry a
            // failed overwriting rename. Nothing is retried or compensated.
            let mut error = failure(
                FsErrorKind::Uncertain,
                &what,
                "the overwriting rename was issued, so whether the target holds the previous file, the new one or neither is unknown",
                errno.into(),
            );
            self.keep_unsettled(&stage, path, &mut error);
            return Err(Unpublished { error, stage: None });
        }
        Ok(Publication::Published(Published {
            name: path.to_owned(),
            len: stage.len,
            residue: None,
        }))
    }
}

/// Requires `name` in `parent` to be absent or a regular file, without
/// following a symbolic link.
fn replaceable(parent: &ContainedRoot, name: &str, what: &str) -> Result<(), FsError> {
    let found = match rustix::fs::statat(&parent.dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(found) => found,
        Err(Errno::NOENT) => return Ok(()),
        Err(errno) => {
            return Err(classify(format_args!("{what}: look up the target"), errno.into()));
        }
    };
    match entry_kind(FileType::from_raw_mode(found.st_mode)) {
        EntryKind::File => Ok(()),
        EntryKind::Symlink => Err(FsError::new(
            FsErrorKind::Link,
            format!("{what}: the target is a symbolic link"),
        )),
        _ => Err(FsError::new(
            FsErrorKind::WrongType,
            format!("{what}: the target is not a regular file"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filesystem::workspace::tests::Scratch;
    use crate::staging::tests::pattern;
    use cap_std::fs::Dir;
    use std::io::Read as _;

    fn go() -> Flow {
        Flow::Continue
    }

    /// Candidate workspaces in `work/`, retention slots in `retention/` and
    /// the public destination `out/`, all on one filesystem.
    struct Roots {
        scratch: Scratch,
        work: WorkspaceArea,
        retention: WorkspaceArea,
        out: ContainedRoot,
    }

    impl Roots {
        fn new() -> Roots {
            let scratch = Scratch::new();
            let area = |name: &str, prefix: &'static str| {
                let path = scratch.subdir(name);
                let dir = Dir::open_ambient_dir(&path, cap_std::ambient_authority()).unwrap();
                WorkspaceArea::new(dir, path, prefix, u64::MAX)
            };
            let work = area("work", "test-candidate");
            let retention = area("retention", "test-retain");
            let out = ContainedRoot::open_ambient(&scratch.subdir("out")).unwrap();
            Roots {
                scratch,
                work,
                retention,
                out,
            }
        }

        /// A new candidate workspace holding the completed stage `s`.
        fn candidate(&self, bytes: &[u8]) -> (Workspace<'_>, Stage) {
            let workspace = self.work.create().unwrap();
            let mut writer = workspace.create_stage("s", u64::MAX).unwrap();
            writer.write(bytes).unwrap();
            let stage = writer.finish().unwrap();
            (workspace, stage)
        }

        fn out(&self, name: &str) -> PathBuf {
            self.scratch.path.join("out").join(name)
        }

        fn read_out(&self, name: &str) -> Vec<u8> {
            std::fs::read(self.out(name)).unwrap()
        }

        fn no_residue(&self) -> bool {
            self.work.residue().is_none() && self.retention.residue().is_none()
        }
    }

    #[test]
    fn free_names_are_published_and_an_authorized_incumbent_is_replaced_and_retained() {
        let r = Roots::new();
        let (candidate, stage) = r.candidate(b"first");
        let authority = Authority::FreeOnly;
        let outcome = replace(candidate, stage, &r.out, "a.bin", authority, &r.retention, go);
        let Replacement::Published {
            published,
            incumbent: None,
            cleanup,
        } = outcome
        else {
            panic!("publication to a free name did not complete")
        };
        assert!(published.residue.is_none() && cleanup.is_empty(), "{cleanup:?}");
        assert_eq!(r.read_out("a.bin"), b"first");

        let any = |_: &Occupant<'_>| Ok::<_, FsError>(());
        let (candidate, stage) = r.candidate(b"second");
        let authority = Authority::IncumbentIfPresent(&any);
        let outcome = replace(candidate, stage, &r.out, "b.bin", authority, &r.retention, go);
        let Replacement::Published {
            incumbent: None,
            cleanup,
            ..
        } = outcome
        else {
            panic!("a free name was not published to directly")
        };
        assert!(cleanup.is_empty(), "{cleanup:?}");
        assert_eq!(r.read_out("b.bin"), b"second");
        assert!(r.scratch.names("work").is_empty() && r.scratch.names("retention").is_empty());

        // The caller's operation-time check accepts only the incumbent it
        // knows; this one reads what the occupant holds where the capture
        // finds it.
        let original = pattern(1 << 20);
        std::fs::write(r.out("asset.bin"), &original).unwrap();
        let known = |occupant: &Occupant<'_>| {
            let mut held = Vec::new();
            occupant
                .directory
                .open_regular_file_nofollow(occupant.name)?
                .read_to_end(&mut held)
                .unwrap();
            assert_eq!(occupant.found.st_size as usize, held.len());
            if held == original {
                Ok(())
            } else {
                Err(FsError::new(FsErrorKind::Changed, "not the known incumbent"))
            }
        };
        let (candidate, stage) = r.candidate(b"replacement");
        let authority = Authority::IncumbentRequired(&known);
        let outcome = replace(candidate, stage, &r.out, "asset.bin", authority, &r.retention, go);
        let Replacement::Published {
            published,
            incumbent: Some(incumbent),
            cleanup,
        } = outcome
        else {
            panic!("the authorized incumbent was not replaced")
        };
        assert!(published.residue.is_none() && cleanup.is_empty(), "{cleanup:?}");
        assert_eq!(r.read_out("asset.bin"), b"replacement");
        assert!(incumbent.settled());
        assert_eq!(incumbent.source(), "asset.bin");
        assert!(std::fs::read(incumbent.location()).unwrap() == original);

        // The candidate workspace is gone; the retained incumbent survives a
        // drop, as on an abandoned or unwinding operation.
        let kept = incumbent.location();
        drop(incumbent);
        assert!(std::fs::read(kept).unwrap() == original);
        assert!(r.scratch.names("work").is_empty());
        assert_eq!(r.scratch.names("retention").len(), 1);
        assert!(r.no_residue());
    }

    #[test]
    fn foreign_occupants_and_missing_required_incumbents_are_refused_unchanged() {
        let r = Roots::new();
        std::fs::write(r.out("taken"), b"foreign").unwrap();
        std::fs::create_dir(r.out("dir")).unwrap();
        let any = |_: &Occupant<'_>| Ok::<_, FsError>(());
        let none = |occupant: &Occupant<'_>| {
            Err(FsError::new(
                FsErrorKind::Occupied,
                format!("{} is not the authorized incumbent", occupant.name),
            ))
        };
        let cases = [
            (Authority::FreeOnly, "taken", Phase::Publication, FsErrorKind::Occupied),
            (Authority::IncumbentIfPresent(&none), "taken", Phase::Capture, FsErrorKind::Occupied),
            (Authority::IncumbentIfPresent(&any), "dir", Phase::Capture, FsErrorKind::WrongType),
            (Authority::IncumbentRequired(&any), "absent", Phase::Capture, FsErrorKind::Missing),
        ];
        for (authority, name, expected_phase, expected) in cases {
            let (candidate, stage) = r.candidate(b"candidate");
            let outcome = replace(candidate, stage, &r.out, name, authority, &r.retention, go);
            let Replacement::Unchanged {
                phase,
                error: Some(error),
                cleanup,
            } = outcome
            else {
                panic!("{name}: not refused unchanged")
            };
            assert_eq!((phase, error.kind), (expected_phase, expected), "{name}: {error}");
            assert!(cleanup.is_empty(), "{name}: {cleanup:?}");
        }
        assert_eq!(r.read_out("taken"), b"foreign");
        assert!(r.out("dir").is_dir() && !r.out("absent").exists());
        assert!(r.scratch.names("work").is_empty() && r.scratch.names("retention").is_empty());
        assert!(r.no_residue());

        // A retention area that cannot allocate says nothing about the
        // incumbent, so an optional incumbent's free name is not published.
        let gone = r.scratch.subdir("gone");
        let dir = Dir::open_ambient_dir(&gone, cap_std::ambient_authority()).unwrap();
        let unusable = WorkspaceArea::new(dir, gone.clone(), "test-gone", u64::MAX);
        std::fs::remove_dir(&gone).unwrap();
        let (candidate, stage) = r.candidate(b"candidate");
        let authority = Authority::IncumbentIfPresent(&any);
        let outcome = replace(candidate, stage, &r.out, "free", authority, &unusable, go);
        let Replacement::Unchanged {
            phase: Phase::Capture,
            error: Some(error),
            cleanup,
        } = outcome
        else {
            panic!("a missing retention area permitted publication")
        };
        assert_eq!(error.kind, FsErrorKind::Missing, "{error}");
        assert!(cleanup.is_empty(), "{cleanup:?}");
        assert!(!r.out("free").exists() && r.scratch.names("work").is_empty());

        // A candidate on another mount than the destination, even one of the
        // same filesystem, is refused before the incumbent is captured.
        std::fs::write(r.out("incumbent"), b"incumbent").unwrap();
        if let Some(other) = std::env::var_os("CREATORCRATE_TEST_SECOND_FS") {
            let path = PathBuf::from(other).join(format!("wp34b-f1-{}", std::process::id()));
            std::fs::create_dir(&path).unwrap();
            let dir = Dir::open_ambient_dir(&path, cap_std::ambient_authority()).unwrap();
            let elsewhere = WorkspaceArea::new(dir, path.clone(), "test-elsewhere", u64::MAX);
            let candidate = elsewhere.create().unwrap();
            let mut writer = candidate.create_stage("s", u64::MAX).unwrap();
            writer.write(b"elsewhere").unwrap();
            let stage = writer.finish().unwrap();
            let authority = Authority::IncumbentRequired(&any);
            let outcome = replace(candidate, stage, &r.out, "incumbent", authority, &r.retention, go);
            let Replacement::Unchanged {
                phase: Phase::Capture,
                error: Some(error),
                cleanup,
            } = outcome
            else {
                panic!("a candidate on another mount was not refused before the capture")
            };
            eprintln!("cross-mount candidate: {error}");
            assert_eq!(error.kind, FsErrorKind::Unsupported, "{error}");
            assert!(cleanup.is_empty(), "{cleanup:?}");
            assert!(std::fs::read_dir(&path).unwrap().next().is_none());
            std::fs::remove_dir(&path).unwrap();
        } else {
            eprintln!("cross-mount case skipped: CREATORCRATE_TEST_SECOND_FS is not set");
        }
        assert_eq!(r.read_out("incumbent"), b"incumbent");
        assert!(r.scratch.names("retention").is_empty());

        // A stage of another workspace is never removed through this one, and
        // this one's unrelated entries are kept: only an empty workspace is
        // removed, and the area keeps allocating. The other workspace's own
        // ordinary cleanup is unaffected.
        let (other, stage) = r.candidate(b"other");
        let unrelated = r.work.create().unwrap();
        let (unrelated_at, other_at) = (unrelated.location(), other.location());
        std::fs::write(unrelated_at.join("valuable"), b"valuable").unwrap();
        let outcome = replace(unrelated, stage, &r.out, "free", Authority::FreeOnly, &r.retention, go);
        let Replacement::Unchanged {
            error: Some(error),
            cleanup,
            ..
        } = outcome
        else {
            panic!("a stage of another workspace was not refused")
        };
        assert_eq!(error.kind, FsErrorKind::InvalidPath, "{error}");
        assert_eq!(cleanup.iter().map(|e| e.kind).collect::<Vec<_>>(), [FsErrorKind::Changed]);
        assert_eq!(std::fs::read(unrelated_at.join("valuable")).unwrap(), b"valuable");
        assert_eq!(std::fs::read(other_at.join("s")).unwrap(), b"other");
        drop(other);
        assert!(!other_at.exists() && !r.out("free").exists());

        // A candidate stage that cannot be removed, here turned into a
        // directory during the decision, leaves the workspace with everything
        // in it; nothing falls back to recursive removal on drop.
        let (candidate, stage) = r.candidate(b"candidate");
        let at = candidate.location();
        std::fs::write(at.join("valuable"), b"valuable").unwrap();
        let outcome = replace(candidate, stage, &r.out, "free", Authority::FreeOnly, &r.retention, || {
            std::fs::remove_file(at.join("s")).unwrap();
            std::fs::create_dir(at.join("s")).unwrap();
            std::fs::write(at.join("s/inner"), b"inner").unwrap();
            Flow::Stop
        });
        let Replacement::Unchanged {
            phase: Phase::Publication,
            error: None,
            cleanup,
        } = outcome
        else {
            panic!("a stopped publication was not unchanged")
        };
        assert_eq!(cleanup.len(), 1, "{cleanup:?}");
        assert_eq!(std::fs::read(at.join("valuable")).unwrap(), b"valuable");
        assert_eq!(std::fs::read(at.join("s/inner")).unwrap(), b"inner");
        assert!(!r.out("free").exists() && r.no_residue());
    }

    #[test]
    fn a_stopped_or_uncertain_publication_after_capture_keeps_incumbent_and_candidate() {
        let r = Roots::new();
        let any = |_: &Occupant<'_>| Ok::<_, FsError>(());
        std::fs::write(r.out("asset.bin"), b"original").unwrap();
        let (candidate, stage) = r.candidate(b"candidate");
        let mut calls = 0;
        let outcome = replace(
            candidate,
            stage,
            &r.out,
            "asset.bin",
            Authority::IncumbentRequired(&any),
            &r.retention,
            || {
                calls += 1;
                if calls == 1 {
                    Flow::Continue
                } else {
                    Flow::Stop
                }
            },
        );
        let Replacement::CapturedUnpublished {
            error: None,
            incumbent,
            candidate,
            stage,
        } = outcome
        else {
            panic!("a publication stopped after the capture did not keep both")
        };
        assert!(!r.out("asset.bin").exists());
        let (incumbent_at, candidate_at) = (incumbent.location(), candidate.location());
        // Neither is restored, disposed of or removed, by the operation or by
        // a drop of everything it hands back.
        drop((incumbent, candidate, stage));
        assert_eq!(std::fs::read(incumbent_at).unwrap(), b"original");
        assert_eq!(std::fs::read(candidate_at.join("s")).unwrap(), b"candidate");

        // A name another entry takes after the publication's lookup refuses
        // its link definitely: the incumbent stays captured and the
        // candidate is handed back, as after a stop.
        std::fs::write(r.out("taken.bin"), b"original 3").unwrap();
        let (candidate, stage) = r.candidate(b"candidate 3");
        let mut calls = 0;
        let outcome = replace(
            candidate,
            stage,
            &r.out,
            "taken.bin",
            Authority::IncumbentRequired(&any),
            &r.retention,
            || {
                calls += 1;
                if calls == 2 {
                    std::fs::write(r.out("taken.bin"), b"late occupant").unwrap();
                }
                Flow::Continue
            },
        );
        let Replacement::CapturedUnpublished {
            error: Some(error),
            incumbent,
            candidate,
            stage,
        } = outcome
        else {
            panic!("a publication refused after the capture did not keep both")
        };
        assert_eq!(error.kind, FsErrorKind::Occupied, "{error}");
        assert_eq!(std::fs::read(incumbent.location()).unwrap(), b"original 3");
        assert_eq!(std::fs::read(candidate.location().join(stage.name())).unwrap(), b"candidate 3");
        assert_eq!(r.read_out("taken.bin"), b"late occupant");
        drop((incumbent, candidate, stage));

        // The name taken by the candidate's own stage, as after a replayed
        // link whose first attempt succeeded, leaves the link uncertain:
        // nothing further is attempted and both are kept.
        std::fs::write(r.out("other.bin"), b"original 2").unwrap();
        let (candidate, stage) = r.candidate(b"candidate 2");
        let staged = candidate.location().join(stage.name());
        let mut calls = 0;
        let outcome = replace(
            candidate,
            stage,
            &r.out,
            "other.bin",
            Authority::IncumbentRequired(&any),
            &r.retention,
            || {
                calls += 1;
                if calls == 2 {
                    std::fs::hard_link(&staged, r.out("other.bin")).unwrap();
                }
                Flow::Continue
            },
        );
        let Replacement::Uncertain {
            phase: Phase::Publication,
            error,
            incumbent: Some(incumbent),
            candidate,
        } = outcome
        else {
            panic!("the publication was not uncertain")
        };
        assert_eq!(error.kind, FsErrorKind::Uncertain, "{error}");
        assert_eq!(std::fs::read(candidate).unwrap(), b"candidate 2");
        assert_eq!(std::fs::read(incumbent.location()).unwrap(), b"original 2");
        assert_eq!(r.read_out("other.bin"), b"candidate 2");
        assert!(r.no_residue());
    }

    #[test]
    fn a_private_file_is_replaced_by_one_overwriting_rename() {
        let r = Roots::new();
        let private = r.scratch.subdir("private");
        let root = ContainedRoot::open_ambient(&private).unwrap();
        let target = PrivateRoot::overwrite_authorized(root);
        let workspace = r.work.create().unwrap();
        let stage = |bytes: &[u8]| {
            let mut writer = workspace.create_stage("s", u64::MAX).unwrap();
            writer.write(bytes).unwrap();
            writer.finish().unwrap()
        };
        let pointer = private.join("current.json");
        // An absent target is created; an existing one is replaced.
        for content in [b"v1", b"v2"] {
            let outcome = workspace.replace_private(stage(content), &target, "current.json", go);
            let Ok(Publication::Published(published)) = outcome else {
                panic!("the private file was not replaced")
            };
            assert_eq!(published.len, 2);
            assert_eq!(std::fs::read(&pointer).unwrap(), content);
        }
        assert_eq!(r.scratch.names("private"), ["current.json"]);
        assert!(r.scratch.names(&format!("work/{}", workspace.name())).is_empty());

        // A stop, or a target that is not a regular file, hands the stage
        // back with the target unchanged.
        let outcome = workspace.replace_private(stage(b"v3"), &target, "current.json", || {
            Flow::Stop
        });
        let Ok(Publication::Stopped(staged)) = outcome else {
            panic!("a stopped private replacement was not stopped")
        };
        std::fs::create_dir(private.join("dir")).unwrap();
        let refused = workspace.replace_private(staged, &target, "dir", go).unwrap_err();
        assert_eq!(refused.error.kind, FsErrorKind::WrongType, "{}", refused.error);
        assert_eq!(std::fs::read(&pointer).unwrap(), b"v2");

        // Once the rename is issued, any failure, here over a target replaced
        // by a directory during the decision, is uncertain with its OS error:
        // the stage is kept with the retained workspace, nothing is retried.
        let staged = refused.stage.unwrap();
        let issued = workspace.replace_private(staged, &target, "current.json", || {
            std::fs::remove_file(&pointer).unwrap();
            std::fs::create_dir(&pointer).unwrap();
            std::fs::write(pointer.join("inner"), b"inner").unwrap();
            Flow::Continue
        });
        let Err(Unpublished { error, stage: None }) = issued else {
            panic!("an issued private rename failure was not uncertain")
        };
        assert_eq!(error.kind, FsErrorKind::Uncertain, "{error}");
        let errno = error.io_error().unwrap().raw_os_error();
        assert_eq!(errno, Some(Errno::ISDIR.raw_os_error()), "{error}");
        let kept = workspace.location().join("s");
        assert_eq!(std::fs::read(&kept).unwrap(), b"v3");
        assert_eq!(std::fs::read(pointer.join("inner")).unwrap(), b"inner");
        let removal = workspace.remove().unwrap_err();
        assert_eq!(removal.kind, FsErrorKind::Uncertain, "{removal}");
        assert_eq!(std::fs::read(&kept).unwrap(), b"v3");
        assert!(r.no_residue());
    }
}
