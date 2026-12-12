//! Completed-file publication and complete file Copy.
//!
//! A completed, closed stage is published by hard-linking it under a public
//! name in a contained destination directory. A name already taken is
//! refused as `Occupied` before any attempt. `linkat` itself never replaces
//! an existing name, so an occupant that appears after that lookup is left
//! as it was too. A network client may report its own replayed, successful
//! link the same way, so that refusal is `Occupied` only where the storage
//! shows the occupant is another entry and the stage still has its one name
//! (`taken_by_another`), and `Uncertain` otherwise. The
//! public file is the stage itself: it exists only complete, never grows
//! under its public name, and no bytes are copied into it. The private name
//! is then removed, leaving one ordinary single-link file.
//!
//! The stage's workspace must be on the destination's filesystem. Where a
//! hard link cannot be made there, publication fails as `Unsupported`; it
//! never falls back to another mechanism.
//!
//! On the reference SMB topology a just-published name can refuse opens
//! briefly; the shared reader's bounded open retry absorbs that, so
//! publication itself neither waits nor reads its result back.
//!
//! Choosing a free name, registering the result and recovery of uncertain
//! outcomes belong to callers and to the durable-effect stage.

use std::fmt::{self, Display};
use std::io;

use cap_std::fs::Dir;
use rustix::fs::{AtFlags, StatxFlags};
use rustix::io::Errno;

use super::workspace::{
    CHUNK_BYTES, ContainedRoot, Flow, FsError, FsErrorKind, Stage, Workspace, WorkspaceArea,
    classify, classify_after, failure_after, plain_name,
};

/// The name of a copy's stage in its workspace.
pub(crate) const COPY_STAGE: &str = "copy";

/// A stage published under a public name.
#[derive(Debug)]
pub struct Published {
    pub name: String,
    pub len: u64,
    /// Private data that could not be removed afterwards. The publication
    /// itself succeeded and must not be reported or retried as a failure.
    pub residue: Option<FsError>,
}

/// A publication that did not happen, or whose outcome is unknown.
#[derive(Debug)]
pub struct Unpublished {
    pub error: FsError,
    /// The stage, still private and complete, when nothing was published:
    /// a caller may publish it under another name. `None` when the outcome
    /// is `Uncertain`; the workspace then keeps the stage (see `retain`).
    pub stage: Option<Stage>,
}

/// A copy that published nothing, or whose publication's outcome is unknown.
#[derive(Debug)]
pub struct Uncopied {
    pub error: FsError,
    /// Only when the publication is `Uncertain`: where its complete stage
    /// was, in the copy's workspace, which is retained.
    pub kept: Option<KeptStage>,
}

/// Where the stage of an uncertain publication was before the attempt: the
/// stage `stage`, of `len` bytes, in the retained workspace `workspace` of
/// the area. A locator only: it does not establish that the stage is still
/// there, and it authorizes nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptStage {
    pub workspace: String,
    pub stage: String,
    pub len: u64,
}

/// A publication that ran or was stopped before its link attempt.
#[derive(Debug)]
pub enum Publication {
    Published(Published),
    /// A stop was decided before the attempt: the stage, still private and
    /// complete, is handed back.
    Stopped(Stage),
}

/// Classifies a failed `linkat`. Only errors that a filesystem reports
/// instead of creating the name establish that no link was made; anything
/// else, notably a network failure after the request may have reached the
/// server, is `Uncertain`. `EPERM` is the Linux report of a filesystem that
/// does not support hard links; the stage is owned by this process, so the
/// protected-hardlinks restriction does not apply.
///
/// `EEXIST` alone is uncertain because the name was free at the preliminary
/// lookup: either a competing creator took it since, or a network client
/// replayed a link whose first attempt succeeded and lost its reply (Linux
/// CIFS replays after a reconnect); `settle_link` tells the two apart where
/// the storage shows which. `EOPNOTSUPP` is uncertain because Linux CIFS reports
/// `EIO` and `EINVAL` from the server's hard-link request as `EOPNOTSUPP`.
///
/// The link may follow a consequential effect of its group, a replacement's
/// capture of the incumbent, so the failure is written as after an effect
/// ([`FsError::after_effect`]).
fn link_failure(errno: Errno, what: impl Display) -> FsError {
    let error = io::Error::from(errno);
    let (kind, meaning) = match errno {
        Errno::XDEV | Errno::PERM | Errno::NOSYS => {
            (FsErrorKind::Unsupported, "a hard link cannot be made here")
        }
        Errno::NOENT
        | Errno::ACCESS
        | Errno::NOTDIR
        | Errno::ROFS
        | Errno::NOSPC
        | Errno::DQUOT
        | Errno::MLINK
        | Errno::NAMETOOLONG
        | Errno::LOOP => return classify_after(what, error),
        _ => (FsErrorKind::Uncertain, "the outcome is unknown"),
    };
    failure_after(kind, what, meaning, error)
}

/// What a failed link reports it attempted: formatted only for a failure.
#[derive(Clone, Copy)]
struct Linking<'a> {
    stage: &'a str,
    name: &'a str,
}

impl Display for Linking<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "publish stage {} as {}", self.stage, self.name)
    }
}

impl Workspace<'_> {
    /// Publishes the completed `stage` of this workspace as `name` in
    /// `destination`, never replacing anything already there.
    ///
    /// On a definite failure the stage is handed back unchanged. On an
    /// uncertain one the workspace is retained, so ordinary cleanup cannot
    /// destroy what may be the only copy, and nothing is retried.
    pub fn publish(
        &self,
        stage: Stage,
        destination: &ContainedRoot,
        name: &str,
    ) -> Result<Published, Unpublished> {
        match self.publish_unless_stopped(stage, destination, name, || Flow::Continue)? {
            Publication::Published(published) => Ok(published),
            Publication::Stopped(_) => unreachable!("publish never stops"),
        }
    }

    /// `publish`, with a final stop decision taken after the preliminary
    /// lookup, which may block on a network filesystem, and immediately
    /// before the link attempt. A stop hands the stage back unpublished; once
    /// the attempt is made, its outcome is settled as it is.
    pub(crate) fn publish_unless_stopped(
        &self,
        stage: Stage,
        destination: &ContainedRoot,
        name: &str,
        decide: impl FnOnce() -> Flow,
    ) -> Result<Publication, Unpublished> {
        let checked = self.check_owns(&stage).and_then(|()| plain_name(name));
        if let Err(error) = checked {
            let error = (decide() == Flow::Continue).then_some(error);
            return match error {
                None => Ok(Publication::Stopped(stage)),
                Some(error) => Err(Unpublished {
                    error,
                    stage: Some(stage),
                }),
            };
        }
        // The published name a success reports, made before the attempt so
        // that settling a link that was made allocates nothing for it.
        let published = name.to_owned();
        self.publish_checked(stage, destination, name, published, decide)
    }

    /// `publish_unless_stopped` of a `stage` this workspace owns under the
    /// plain `name`, with `published`, the name a success reports, already
    /// made. A replacement calls it after its capture of the incumbent, its
    /// group's first consequential effect, having made everything this
    /// allocates on success before that capture; a failure after it is
    /// written as after an effect ([`FsError::after_effect`]).
    pub(super) fn publish_checked(
        &self,
        stage: Stage,
        destination: &ContainedRoot,
        name: &str,
        published: String,
        decide: impl FnOnce() -> Flow,
    ) -> Result<Publication, Unpublished> {
        let checked = vacant(destination, name, format_args!("publish as {name}"));
        if decide() == Flow::Stop {
            return Ok(Publication::Stopped(stage));
        }
        if let Err(error) = checked {
            return Err(Unpublished {
                error,
                stage: Some(stage),
            });
        }
        let linked = rustix::fs::linkat(
            self.dir(),
            stage.name.as_str(),
            &destination.dir,
            name,
            AtFlags::empty(),
        );
        #[cfg(test)]
        crate::allocations::issued(name);
        self.settle_link(stage, destination, name, published, linked)
            .map(Publication::Published)
    }

    fn settle_link(
        &self,
        stage: Stage,
        destination: &ContainedRoot,
        name: &str,
        published: String,
        linked: Result<(), Errno>,
    ) -> Result<Published, Unpublished> {
        if let Err(errno) = linked {
            let what = Linking {
                stage: &stage.name,
                name,
            };
            if errno == Errno::EXIST && self.taken_by_another(&stage, destination, name) {
                let error = failure_after(
                    FsErrorKind::Occupied,
                    what,
                    "another entry took the name after the lookup; this stage was not linked",
                    io::Error::from(errno),
                );
                return Err(Unpublished {
                    error,
                    stage: Some(stage),
                });
            }
            let mut error = link_failure(errno, what);
            if error.kind != FsErrorKind::Uncertain {
                return Err(Unpublished {
                    error,
                    stage: Some(stage),
                });
            }
            self.keep_unsettled(&stage, name, &mut error);
            return Err(Unpublished { error, stage: None });
        }
        let residue = self.dir().remove_file(&stage.name).err().map(|e| {
            classify_after(
                format_args!("remove the private name of published stage {}", stage.name),
                e,
            )
        });
        Ok(Published {
            name: published,
            len: stage.len,
            residue,
        })
    }

    /// Whether a link refused with `EEXIST` definitely made nothing: `name`
    /// in `destination` is an entry other than the stage, and the stage
    /// still has exactly one name, its private one, so no link to it exists
    /// anywhere. Each fact alone rules out this publication's own replayed
    /// link where the storage reports it faithfully; both are required so
    /// that one unreliable report, such as client-generated inode numbers or
    /// a cached link count, cannot turn a link that was made into a refusal.
    /// Anything not observed, such as a lookup that fails or finds no
    /// occupant, leaves the outcome uncertain. Two metadata lookups on this
    /// path only; nothing is read back.
    fn taken_by_another(&self, stage: &Stage, destination: &ContainedRoot, name: &str) -> bool {
        let flags = AtFlags::SYMLINK_NOFOLLOW;
        let (Ok(staged), Ok(occupant)) = (
            rustix::fs::statat(self.dir(), stage.name.as_str(), flags),
            rustix::fs::statat(&destination.dir, name, flags),
        ) else {
            return false;
        };
        staged.st_nlink == 1
            && (occupant.st_dev, occupant.st_ino) != (staged.st_dev, staged.st_ino)
    }
}

impl Workspace<'_> {
    /// Refuses, as `Unsupported`, publication of this workspace's stages into
    /// `destination` when the two are on different mounts, so a caller can
    /// settle that before changes only the publication would justify. Linux
    /// refuses a hard link or rename across mounts even of one filesystem, so
    /// the mount IDs of the held directories are compared, not device
    /// numbers. Matching mounts do not establish that publication succeeds.
    pub(super) fn check_same_mount(
        &self,
        destination: &ContainedRoot,
        what: &str,
    ) -> Result<(), FsError> {
        if mount_id(self.dir(), what)? == mount_id(&destination.dir, what)? {
            return Ok(());
        }
        Err(FsError::new(
            FsErrorKind::Unsupported,
            format!(
                "{what}: the candidate workspace {} and the destination are on different mounts; nothing is copied instead",
                self.location().display()
            ),
        ))
    }
}

fn mount_id(dir: &Dir, what: &str) -> Result<u64, FsError> {
    let found = rustix::fs::statx(dir, "", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID)
        .map_err(|e| classify(format_args!("{what}: look up the mount"), e.into()))?;
    if found.stx_mask & StatxFlags::MNT_ID.bits() == 0 {
        return Err(FsError::new(
            FsErrorKind::Unsupported,
            format!("{what}: the kernel does not report mount IDs"),
        ));
    }
    Ok(found.stx_mnt_id)
}

impl Workspace<'_> {
    /// Retains the workspace after a mutation of `stage` with an unknown
    /// outcome, so ordinary cleanup cannot destroy what may be the only copy.
    /// `error` names the retained workspace, the stage's former path and the
    /// attempted `target`, but asserts neither location's occupancy: an
    /// uncertain rename may have moved the stage before its reply was lost.
    pub(super) fn keep_unsettled(&self, stage: &Stage, target: &str, error: &mut FsError) {
        self.retain("it holds data of a publication whose outcome is unknown");
        error.note(format_args!(
            "; the workspace {} is retained; the stage was at {} and the attempt targeted {target}; whether either currently holds the data is not established",
            self.shown(None),
            self.shown(Some(&stage.name))
        ));
    }
}

/// Refuses a `name` already taken in `destination`, so an ordinary collision
/// of operation `what` is settled before any attempt. This lookup is not what
/// protects the name: a creator may take it afterwards, and only the
/// operation's own no-replace primitive then refuses to replace it. A
/// replacement's publication looks its freed name up after capturing the
/// incumbent, so `what` is formatted only for a refusal, which is written as
/// after an effect ([`FsError::after_effect`]).
pub(super) fn vacant(destination: &ContainedRoot, name: &str, what: impl Display) -> Result<(), FsError> {
    match rustix::fs::statat(&destination.dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => Err(failure_after(
            FsErrorKind::Occupied,
            what,
            "the name is already taken",
            io::Error::from(Errno::EXIST),
        )),
        Err(Errno::NOENT) => Ok(()),
        Err(errno) => Err(classify_after(format_args!("{what}: look up {name}"), errno.into())),
    }
}

/// Copies the regular file `source_path` beneath `source` to a new file
/// `name` in `destination`, through a private stage in a fresh workspace of
/// `area`, which must be on the destination's filesystem.
///
/// The source is only read, through the shared no-follow reader, with one
/// chunk buffer. After each chunk, and once more after the stage is complete
/// and the destination has been looked up, immediately before the link
/// attempt, `progress` receives the bytes copied so far and may stop the
/// copy; the result is then `None` and nothing is published. The final call
/// is the only one an empty source makes. Once the link attempt is made it
/// settles without consulting `progress`. The copy is
/// published only if exactly the source's length when it was opened was
/// staged and completed. An existing destination is never replaced
/// (`Occupied`).
///
/// The workspace is removed in every outcome except an uncertain publication,
/// which keeps it (`Uncertain`) and reports where the stage was (`kept`). A
/// removal failure after a successful publication is reported as the
/// publication's `residue`.
pub fn copy_file(
    source: &ContainedRoot,
    source_path: &str,
    area: &WorkspaceArea,
    destination: &ContainedRoot,
    name: &str,
    mut progress: impl FnMut(u64) -> Flow,
) -> Result<Option<Published>, Uncopied> {
    plain_name(name)?;
    let mut input = source.open_regular_file_nofollow(source_path)?;
    let len = input.len();
    let workspace = area.create()?;
    let mut buffer = vec![0u8; CHUNK_BYTES];
    let staged = workspace.copy_into_stage(&mut input, len, COPY_STAGE, &mut buffer, &mut progress);
    drop(input);
    let (published, kept) = match staged {
        Ok(Some(stage)) => {
            let len = stage.len();
            let kept = KeptStage {
                workspace: workspace.name().to_owned(),
                stage: stage.name.clone(),
                len,
            };
            let published =
                workspace.publish_unless_stopped(stage, destination, name, || progress(len));
            (published, kept)
        }
        Ok(None) => return Ok(workspace.remove().map(|()| None)?),
        Err(error) => return Err(with_cleanup(error, workspace.remove()).into()),
    };
    match published {
        Ok(Publication::Stopped(stage)) => {
            drop(stage);
            Ok(workspace.remove().map(|()| None)?)
        }
        Ok(Publication::Published(mut published)) => {
            published.residue = workspace.remove().err();
            Ok(Some(published))
        }
        // The retained workspace stays in place by design; the error
        // already names it.
        Err(Unpublished { error, stage: None }) => {
            let _kept = workspace.remove();
            Err(Uncopied {
                error,
                kept: Some(kept),
            })
        }
        Err(Unpublished { error, stage }) => {
            drop(stage);
            Err(with_cleanup(error, workspace.remove()).into())
        }
    }
}

impl From<FsError> for Uncopied {
    fn from(error: FsError) -> Uncopied {
        Uncopied { error, kept: None }
    }
}

fn with_cleanup(mut error: FsError, cleanup: Result<(), FsError>) -> FsError {
    if let Err(cleanup) = cleanup {
        error.append(&format!("; cleanup failed: {cleanup}"));
    }
    error
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filesystem::workspace::tests::Scratch;
    use crate::staging::tests::pattern;
    use std::io::{Read, Write};
    use std::os::unix::fs::MetadataExt as _;
    use std::sync::{Arc, Barrier};
    use std::thread;
    use std::time::Instant;

    struct Roots {
        scratch: Scratch,
        area: WorkspaceArea,
        out: ContainedRoot,
    }

    impl Roots {
        fn new() -> Roots {
            let scratch = Scratch::new();
            let work = scratch.subdir("work");
            scratch.subdir("out");
            scratch.subdir("in");
            let dir = ContainedRoot::open_ambient(&work).unwrap().into_dir();
            let area = WorkspaceArea::new(dir, work, "test-pub", u64::MAX);
            let out = ContainedRoot::open_ambient(&scratch.path.join("out")).unwrap();
            Roots { scratch, area, out }
        }

        fn stage(&self, workspace: &Workspace, name: &str, bytes: &[u8]) -> Stage {
            let mut writer = workspace.create_stage(name, u64::MAX).unwrap();
            for chunk in bytes.chunks(CHUNK_BYTES) {
                writer.write(chunk).unwrap();
            }
            writer.finish().unwrap()
        }

        fn read_out(&self, name: &str) -> Vec<u8> {
            std::fs::read(self.scratch.path.join("out").join(name)).unwrap()
        }

        /// Everything left in the workspace area.
        fn work(&self) -> Vec<String> {
            self.scratch.names("work")
        }
    }

    /// Opens a published name through the shared reader, as later readers
    /// do, and reports how long it took to become readable.
    fn read_published(root: &ContainedRoot, name: &str) -> (Vec<u8>, u128) {
        let started = Instant::now();
        let mut file = root.open_regular_file_nofollow(name).unwrap();
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).unwrap();
        (bytes, started.elapsed().as_millis())
    }

    #[test]
    fn a_completed_stage_is_published_complete_and_leaves_no_private_residue() {
        let roots = Roots::new();
        let content = pattern(3 * CHUNK_BYTES + 4321);
        let workspace = roots.area.create().unwrap();
        let mut writer = workspace.create_stage("out", u64::MAX).unwrap();
        for chunk in content.chunks(CHUNK_BYTES) {
            writer.write(chunk).unwrap();
            // While the stage grows, the public name does not exist.
            assert!(roots.scratch.names("out").is_empty());
        }
        let stage = writer.finish().unwrap();
        assert!(roots.scratch.names("out").is_empty());

        let published = workspace.publish(stage, &roots.out, "result.bin").unwrap();
        assert_eq!(
            (published.name.as_str(), published.len),
            ("result.bin", content.len() as u64)
        );
        assert!(published.residue.is_none(), "{:?}", published.residue);
        let (read, millis) = read_published(&roots.out, "result.bin");
        eprintln!("published name readable through the shared reader after {millis} ms");
        assert!(read == content, "published content differs");
        // The private name is gone: one ordinary single-link public file.
        assert!(roots.scratch.names(&format!("work/{}", workspace.name())).is_empty());
        let meta = std::fs::metadata(roots.scratch.path.join("out/result.bin")).unwrap();
        assert_eq!(meta.nlink(), 1);
        workspace.remove().unwrap();
        assert!(roots.work().is_empty());
        assert!(roots.area.residue().is_none());
    }

    #[test]
    fn publication_never_replaces_an_occupant_and_hands_the_stage_back() {
        let roots = Roots::new();
        let out = roots.scratch.path.join("out");
        std::fs::write(out.join("taken"), b"foreign").unwrap();
        std::fs::create_dir(out.join("dir")).unwrap();
        std::fs::write(out.join("dir/inner"), b"inner").unwrap();
        let mut occupied = vec!["taken", "dir"];
        // SMB shares on the reference topology refuse symbolic links.
        if std::os::unix::fs::symlink("taken", out.join("link")).is_ok() {
            occupied.push("link");
        }
        let workspace = roots.area.create().unwrap();
        let mut stage = roots.stage(&workspace, "s", b"staged");
        for name in occupied {
            // Only the preliminary lookup reports `Occupied`; a refused link
            // would be `Uncertain`, so no publication was attempted.
            let refused = workspace.publish(stage, &roots.out, name).unwrap_err();
            assert_eq!(refused.error.kind, FsErrorKind::Occupied, "{name}: {}", refused.error);
            stage = refused.stage.expect("a refused stage is handed back");
        }
        for bad in ["a/b", "..", ""] {
            let refused = workspace.publish(stage, &roots.out, bad).unwrap_err();
            assert_eq!(refused.error.kind, FsErrorKind::InvalidPath, "{bad:?}");
            stage = refused.stage.unwrap();
        }
        assert_eq!(roots.read_out("taken"), b"foreign");
        assert_eq!(roots.read_out("dir/inner"), b"inner");

        // The handed-back stage is intact and publishes under a free name.
        let published = workspace.publish(stage, &roots.out, "free").unwrap();
        assert_eq!(published.len, 6);
        assert_eq!(read_published(&roots.out, "free").0, b"staged");
        // A stage of another workspace is refused.
        let other = roots.area.create().unwrap();
        let foreign = roots.stage(&other, "s", b"x");
        let refused = workspace.publish(foreign, &roots.out, "x").unwrap_err();
        assert_eq!(refused.error.kind, FsErrorKind::InvalidPath);
        drop(refused);
        other.remove().unwrap();
        workspace.remove().unwrap();
        assert!(roots.work().is_empty());
    }

    /// A competing creator and a publication race for one name. Exactly one
    /// wins; the loser changes nothing. A creator that takes the name after
    /// the preliminary lookup refuses the link, which is a definite
    /// `Occupied` that hands the stage back, like the lookup's own refusal.
    #[test]
    fn a_competing_creator_and_a_publication_never_overwrite_each_other() {
        let roots = Roots::new();
        let out = roots.scratch.path.join("out");
        let (mut published, mut foreign, mut after) = (0, 0, 0);
        for round in 0..20 {
            let name = format!("race-{round}");
            let workspace = roots.area.create().unwrap();
            let stage = roots.stage(&workspace, "s", b"published bytes");
            let barrier = Arc::new(Barrier::new(2));
            let creator = {
                let (barrier, path) = (Arc::clone(&barrier), out.join(&name));
                thread::spawn(move || {
                    barrier.wait();
                    // Alternate rounds give the publication a head start, so
                    // both orders occur.
                    if round % 2 == 1 {
                        thread::sleep(std::time::Duration::from_millis(5));
                    }
                    std::fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(path)
                        .and_then(|mut file| file.write_all(b"foreign creator"))
                })
            };
            barrier.wait();
            let outcome = workspace.publish(stage, &roots.out, &name);
            let created = creator.join().unwrap();
            let expected: &[u8] = match (&outcome, &created) {
                (Ok(_), Err(e)) if e.kind() == io::ErrorKind::AlreadyExists => {
                    published += 1;
                    b"published bytes"
                }
                (Err(refused), Ok(())) if refused.error.kind == FsErrorKind::Occupied => {
                    assert!(refused.stage.is_some());
                    if refused.error.to_string().contains("after the lookup") {
                        after += 1;
                    } else {
                        foreign += 1;
                    }
                    b"foreign creator"
                }
                other => panic!("round {round}: {other:?}"),
            };
            assert_eq!(read_published(&roots.out, &name).0, expected, "round {round}");
            drop(outcome);
            workspace.remove().unwrap();
        }
        eprintln!(
            "race: publication won {published}, competing creator won {foreign} before and {after} after the lookup"
        );
        assert!(roots.work().is_empty());
    }

    /// Exercises the classification only; it does not reproduce a lost SMB
    /// reply or a CIFS error translation.
    #[test]
    fn link_failures_are_classified_and_uncertain_ones_keep_the_stage() {
        let roots = Roots::new();
        for (errno, kind) in [
            (Errno::XDEV, FsErrorKind::Unsupported),
            (Errno::PERM, FsErrorKind::Unsupported),
            (Errno::NOENT, FsErrorKind::Missing),
            (Errno::ACCESS, FsErrorKind::Denied),
            (Errno::NOSPC, FsErrorKind::Io),
        ] {
            let error = link_failure(errno, "publish");
            assert_eq!(error.kind, kind, "{errno:?}: {error}");
        }
        // EIO or a lost connection may follow a link the server made.
        for errno in [Errno::HOSTDOWN, Errno::TIMEDOUT, Errno::INTR] {
            assert_eq!(link_failure(errno, "publish").kind, FsErrorKind::Uncertain);
        }
        // After a vacant lookup, EEXIST may be this publication's own
        // replayed link, here with no occupant observed, and CIFS reports
        // some server failures as EOPNOTSUPP.
        for errno in [Errno::EXIST, Errno::OPNOTSUPP, Errno::IO] {
            let workspace = roots.area.create().unwrap();
            let stage = roots.stage(&workspace, "s", b"keep me");
            let refused = workspace.settle_link(stage, &roots.out, "x", "x".to_owned(), Err(errno)).unwrap_err();
            assert_eq!(refused.error.kind, FsErrorKind::Uncertain, "{}", refused.error);
            assert!(refused.stage.is_none());
            let kept_at = workspace.location().join("s").display().to_string();
            assert!(refused.error.to_string().contains(&kept_at), "{}", refused.error);
            let source = refused.error.io_error().unwrap().raw_os_error();
            assert_eq!(source, Some(errno.raw_os_error()));

            // Ordinary cleanup, by removal or drop, keeps the data without
            // fencing the area.
            let name = workspace.name().to_owned();
            if errno == Errno::EXIST {
                drop(workspace);
            } else {
                let kept = workspace.remove().unwrap_err();
                assert_eq!(kept.kind, FsErrorKind::Uncertain, "{kept}");
            }
            assert_kept_and_area_open(&roots, &name, b"keep me");
        }
        assert_eq!(roots.work().len(), 3);
        assert!(roots.scratch.names("out").is_empty());
    }

    /// A link refused with EEXIST is a definite `Occupied` only when another
    /// entry holds the name and the stage still has only its private name;
    /// this publication's own replayed link stays `Uncertain`.
    #[test]
    fn a_refused_link_is_occupied_only_when_another_entry_holds_the_name() {
        let roots = Roots::new();
        let out = roots.scratch.path.join("out");
        std::fs::write(out.join("taken"), b"winner").unwrap();
        std::fs::create_dir(out.join("dir")).unwrap();
        let workspace = roots.area.create().unwrap();
        let mut stage = roots.stage(&workspace, "s", b"loser");
        for name in ["taken", "dir"] {
            let refused = workspace
                .settle_link(stage, &roots.out, name, name.to_owned(), Err(Errno::EXIST))
                .unwrap_err();
            assert_eq!(refused.error.kind, FsErrorKind::Occupied, "{name}: {}", refused.error);
            stage = refused.stage.expect("a definitely unlinked stage is handed back");
        }
        assert_eq!(roots.read_out("taken"), b"winner");
        let published = workspace.publish(stage, &roots.out, "elsewhere").unwrap();
        assert_eq!(roots.read_out("elsewhere"), b"loser");
        assert!(published.residue.is_none());
        workspace.remove().unwrap();

        // The name holds this very stage, as after a replayed link whose
        // first attempt succeeded: the outcome is not definite.
        let workspace = roots.area.create().unwrap();
        let stage = roots.stage(&workspace, "s", b"mine");
        let staged = roots.scratch.path.join("work").join(workspace.name()).join("s");
        std::fs::hard_link(&staged, out.join("mine")).unwrap();
        let refused = workspace
            .settle_link(stage, &roots.out, "mine", "mine".to_owned(), Err(Errno::EXIST))
            .unwrap_err();
        assert_eq!(refused.error.kind, FsErrorKind::Uncertain, "{}", refused.error);
        assert!(refused.stage.is_none());
        let name = workspace.name().to_owned();
        drop(workspace);
        assert_kept_and_area_open(&roots, &name, b"mine");
        assert_eq!(roots.read_out("mine"), b"mine");
    }

    /// The retained stage is still in its workspace, the area records no
    /// cleanup failure, and an unrelated workspace can be allocated.
    fn assert_kept_and_area_open(roots: &Roots, workspace: &str, content: &[u8]) {
        let stage = roots.scratch.path.join("work").join(workspace).join("s");
        assert_eq!(std::fs::read(stage).unwrap(), content);
        assert!(roots.area.residue().is_none());
        let before = roots.work();
        assert!(before.iter().any(|name| name == workspace));
        roots.area.create().unwrap().remove().unwrap();
        assert_eq!(roots.work(), before);
    }

    /// A workspace on one filesystem and a destination on another, when the
    /// environment names a directory on a second filesystem.
    #[test]
    fn publication_across_filesystems_is_unsupported_without_fallback() {
        let Some(other) = std::env::var_os("CREATORCRATE_TEST_SECOND_FS") else {
            eprintln!("skipped: CREATORCRATE_TEST_SECOND_FS is not set");
            return;
        };
        let roots = Roots::new();
        let elsewhere = ContainedRoot::open_ambient(std::path::Path::new(&other)).unwrap();
        let workspace = roots.area.create().unwrap();
        let stage = roots.stage(&workspace, "s", b"bytes");
        let name = format!("wp32-cross-{}", std::process::id());
        let refused = workspace.publish(stage, &elsewhere, &name).unwrap_err();
        assert_eq!(refused.error.kind, FsErrorKind::Unsupported, "{}", refused.error);
        eprintln!("cross-filesystem publication: {}", refused.error);
        assert!(refused.stage.is_some());
        assert!(!std::path::Path::new(&other).join(&name).exists());
        drop(refused);
        workspace.remove().unwrap();
    }

    fn input_root(roots: &Roots) -> ContainedRoot {
        ContainedRoot::open_ambient(&roots.scratch.path.join("in")).unwrap()
    }

    #[test]
    fn copy_preserves_the_source_publishes_its_content_and_cleans_up() {
        let roots = Roots::new();
        let content = pattern(2 * CHUNK_BYTES + 99);
        std::fs::write(roots.scratch.path.join("in/src.bin"), &content).unwrap();
        std::fs::write(roots.scratch.path.join("in/empty"), b"").unwrap();
        let input = input_root(&roots);
        let mut seen = Vec::new();
        let published = copy_file(&input, "src.bin", &roots.area, &roots.out, "copy.bin", |n| {
            seen.push(n);
            Flow::Continue
        })
        .unwrap()
        .unwrap();
        assert_eq!((published.len, published.residue.is_none()), (content.len() as u64, true));
        assert_eq!(*seen.last().unwrap(), content.len() as u64);
        assert!(read_published(&roots.out, "copy.bin").0 == content);
        assert!(std::fs::read(roots.scratch.path.join("in/src.bin")).unwrap() == content);
        let empty = copy_file(&input, "empty", &roots.area, &roots.out, "empty", |_| {
            Flow::Continue
        });
        assert_eq!(empty.unwrap().unwrap().len, 0);

        // An occupied destination is left alone; nothing private remains.
        let refused = copy_file(&input, "src.bin", &roots.area, &roots.out, "copy.bin", |_| {
            Flow::Continue
        })
        .unwrap_err()
        .error;
        assert_eq!(refused.kind, FsErrorKind::Occupied, "{refused}");
        assert!(read_published(&roots.out, "copy.bin").0 == content);
        // Stopping before publication publishes nothing.
        let stopped = copy_file(&input, "src.bin", &roots.area, &roots.out, "stopped", |_| {
            Flow::Stop
        });
        assert!(stopped.unwrap().is_none());
        // An empty source reaches only the final check before publication.
        let mut calls = Vec::new();
        let stopped = copy_file(&input, "empty", &roots.area, &roots.out, "stopped", |n| {
            calls.push(n);
            Flow::Stop
        });
        assert!(stopped.unwrap().is_none());
        assert_eq!(calls, [0]);
        // The final decision, taken after the last chunk and the destination
        // lookup and immediately before the link attempt, still publishes
        // nothing.
        let mut calls = 0;
        let stopped = copy_file(&input, "src.bin", &roots.area, &roots.out, "stopped", |_| {
            calls += 1;
            if calls > 3 {
                Flow::Stop
            } else {
                Flow::Continue
            }
        });
        assert!(stopped.unwrap().is_none());
        assert_eq!(calls, 4, "three chunks, then the final check");
        let missing = copy_file(&input, "nope", &roots.area, &roots.out, "nope", |_| {
            Flow::Continue
        });
        assert_eq!(missing.unwrap_err().error.kind, FsErrorKind::Missing);
        assert_eq!(roots.scratch.names("out"), ["copy.bin", "empty"]);
        assert!(roots.work().is_empty());
        assert!(roots.area.residue().is_none());
    }

    /// A source that shrinks during the copy leaves a stage that never
    /// completes, so nothing is published.
    #[test]
    fn a_source_that_changes_during_the_copy_publishes_nothing() {
        let roots = Roots::new();
        let path = roots.scratch.path.join("in/src.bin");
        std::fs::write(&path, pattern(3 * CHUNK_BYTES)).unwrap();
        let input = input_root(&roots);
        let mut truncated = false;
        let error = copy_file(&input, "src.bin", &roots.area, &roots.out, "copy.bin", |n| {
            if !truncated && n >= CHUNK_BYTES as u64 {
                truncated = true;
                let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
                file.set_len(CHUNK_BYTES as u64 + 10).unwrap();
            }
            Flow::Continue
        })
        .unwrap_err()
        .error;
        assert_eq!(error.kind, FsErrorKind::Changed, "{error}");
        assert!(roots.scratch.names("out").is_empty());
        assert!(roots.work().is_empty());
    }

    fn peak_rss_kib() -> u64 {
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let line = status.lines().find(|l| l.starts_with("VmHWM:")).unwrap();
        line.split_whitespace().nth(1).unwrap().parse().unwrap()
    }

    /// One block of the large source: the block number followed by a fixed
    /// pattern, so every block differs and none needs to be held at once.
    fn block(index: u64, fill: &[u8]) -> Vec<u8> {
        let mut bytes = fill.to_vec();
        bytes[..8].copy_from_slice(&index.to_le_bytes());
        bytes
    }

    /// A representative 512 MiB file is copied with memory bounded by the
    /// chunk buffer, not by the file. It writes 1 GiB and reads 1.5 GiB, and
    /// the process-wide peak is meaningful only when it runs alone, so it runs
    /// on request: `cargo test a_large_copy -- --ignored`.
    #[test]
    #[ignore = "writes 1 GiB; run alone with --ignored"]
    fn a_large_copy_streams_with_bounded_memory() {
        const BLOCKS: u64 = 512;
        let roots = Roots::new();
        let fill = pattern(CHUNK_BYTES);
        let path = roots.scratch.path.join("in/large.bin");
        let mut file = std::fs::File::create(&path).unwrap();
        for index in 0..BLOCKS {
            file.write_all(&block(index, &fill)).unwrap();
        }
        drop(file);
        let input = input_root(&roots);
        let before = peak_rss_kib();
        let started = Instant::now();
        let published = copy_file(&input, "large.bin", &roots.area, &roots.out, "large.bin", |_| {
            Flow::Continue
        })
        .unwrap()
        .unwrap();
        let elapsed = started.elapsed();
        let after = peak_rss_kib();
        eprintln!(
            "copied {} bytes in {:.1} s; peak RSS {before} KiB before, {after} KiB after",
            published.len,
            elapsed.as_secs_f64()
        );
        assert_eq!(published.len, BLOCKS * CHUNK_BYTES as u64);
        assert!(after - before < 64 * 1024, "peak RSS grew by {} KiB", after - before);
        let check = |relative: &str| {
            let mut file = std::fs::File::open(roots.scratch.path.join(relative)).unwrap();
            let mut buffer = vec![0u8; CHUNK_BYTES];
            for index in 0..BLOCKS {
                file.read_exact(&mut buffer).unwrap();
                assert!(buffer == block(index, &fill), "{relative}: block {index} differs");
            }
            assert_eq!(file.read(&mut buffer).unwrap(), 0, "{relative} is longer");
        };
        check("out/large.bin");
        check("in/large.bin");
        assert!(roots.work().is_empty());
    }
}
