use super::*;

use std::env;
use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

/// A fresh, exclusively created directory under the test temporary
/// directory, removed on drop.
struct Scratch {
    path: PathBuf,
}

impl Scratch {
    fn new() -> Scratch {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = env::temp_dir().join(format!("creatorcrate-elevation-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir(&path).unwrap();
        Scratch { path }
    }

    /// A new directory `name` with `mode`.
    fn dir(&self, name: &str, mode: u32) -> PathBuf {
        let path = self.path.join(name);
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// The test process's own account: the only one an unprivileged test may
/// give a directory to.
fn me() -> Account {
    // SAFETY: no arguments.
    let gid = unsafe { libc::getgid() };
    // SAFETY: no arguments.
    Account { uid: unsafe { libc::getuid() }, gid, groups: vec![gid] }
}

/// An account that neither owns nor shares the group of the test's
/// directories.
fn stranger() -> Account {
    account(me().uid + 1, me().gid + 1, &[])
}

/// An account with `uid` and `gid` that also keeps the supplementary `groups`.
fn account(uid: u32, gid: u32, groups: &[u32]) -> Account {
    Account { uid, gid, groups: retained(groups, &[0], &[gid], gid) }
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
}

fn observed(path: &Path) -> Id {
    id_of(&rustix::fs::stat(path).unwrap())
}

fn never(_: u32, _: u32, _: u32, _: &Account) -> bool {
    false
}

#[test]
fn usability_follows_the_permission_bits_that_apply() {
    let runtime = account(999, 999, &[]);
    assert!(!usable(0, 0, 0o755, &runtime), "the DEP-F03 directory: root-owned 0755");
    assert!(usable(999, 0, 0o000, &runtime), "the owner is never changed");
    assert!(usable(0, 999, 0o770, &runtime));
    assert!(!usable(0, 999, 0o757, &runtime), "the group's bits apply to the group, not the other bits");
    assert!(usable(0, 0, 0o777, &runtime));
    assert!(!usable(0, 0, 0o775, &runtime));
    assert!(!usable(1000, 1000, 0o750, &runtime));
}

#[test]
fn usability_through_a_kept_supplementary_group_follows_its_group_bits() {
    let runtime = account(999, 999, &[0, 4242]);
    assert!(usable(0, 4242, 0o770, &runtime), "a directory usable through a group the deployment adds");
    assert!(usable(1000, 4242, 0o2770, &runtime));
    assert!(!usable(0, 4242, 0o750, &runtime), "the group's bits decide, not membership alone");
    assert!(!usable(0, 4242, 0o707, &runtime), "the group's bits apply to the group, not the other bits");
    assert!(!usable(0, 4243, 0o770, &runtime), "a group the process does not keep");
    assert!(!usable(0, 0, 0o770, &runtime), "group 0 is never kept, even when the process started with it");
    assert!(!usable(0, 4242, 0o770, &account(999, 999, &[])), "without the added group");
}

#[test]
fn the_kept_groups_are_the_started_ones_without_root_s_plus_the_runtime_account_s() {
    // The image's account database gives root only group 0 and the runtime
    // account only its own group 999; Docker starts the container as root
    // with group 0 and the groups the deployment adds.
    assert_eq!(retained(&[0, 4242, 4243], &[0], &[999], 999), [999, 4242, 4243], "group_add 4242 and 4243, as when started as the runtime account");
    assert_eq!(retained(&[0], &[0], &[999], 999), [999], "nothing added: the runtime account's group only");
    assert_eq!(retained(&[], &[0], &[999], 999), [999]);
    assert_eq!(retained(&[4243, 0, 4242, 4242, 999, 4243], &[0], &[999, 999], 999), [999, 4242, 4243], "sorted, without duplicates");
    assert_eq!(retained(&[0, 4242], &[0], &[], 999), [999, 4242], "the runtime account's group, even where the database omits it");
    assert_eq!(retained(&[0, 4242], &[], &[999], 999), [999, 4242], "group 0, even where the database does not attribute it to root");
    assert_eq!(retained(&[0, 6, 10, 4242], &[0, 6, 10], &[999], 999), [999, 4242], "groups an image's database gives root are never kept");
    assert_eq!(retained(&[0, 6, 4242], &[0, 6, 50], &[999, 50, 0], 999), [50, 999, 4242], "the runtime account's own groups, never group 0");
    assert_eq!(retained(&[0, 4242], &[0], &[999], 999).first(), Some(&999));
}

#[test]
fn a_root_usable_through_a_kept_supplementary_group_is_never_changed() {
    let scratch = Scratch::new();
    let projects = scratch.dir("projects", 0o755);
    let root = scratch.dir("app", 0o770);
    // Neither the owner nor its group's account: the root's group, this
    // test's own, is usable only as a kept supplementary group.
    let member = account(me().uid + 1, me().gid + 1, &[me().gid]);
    assert!(matches!(prepare(&root, &projects, &member), Ok(Preparation::Unchanged(_))));
    assert_eq!(mode(&root), 0o770);
    assert!(matches!(prepare_unusable(&root, &projects, &member, observed(&root), usable), Ok(Preparation::Unchanged(_))), "decided again under ownership");
    assert_eq!(mode(&root), 0o770);

    // Without that group the same empty root is a candidate, and preparation
    // attempts to give it to the account (which an unprivileged test cannot).
    let outsider = account(me().uid + 1, me().gid + 1, &[]);
    assert!(
        matches!(prepare(&root, &projects, &outsider), Err(Refusal { kind: Kind::Failed { operation: "changing its owner and group (fchown)", .. }, changed: false })),
        "an unusable empty root is prepared"
    );
    assert_eq!(mode(&root), 0o770);
}

#[test]
fn a_process_without_root_privileges_is_left_as_it_is() {
    assert!(!elevated(), "the tests run without root privileges");
    let mut err = Vec::new();
    assert!(matches!(serve(Path::new("/nonexistent/app"), Path::new("/nonexistent/projects"), &mut err), Ok(None)));
    assert!(operator(&mut err).is_ok());
    assert!(err.is_empty(), "{}", String::from_utf8_lossy(&err));
}

#[test]
fn an_absent_usable_or_non_directory_root_is_never_changed() {
    let scratch = Scratch::new();
    let projects = scratch.dir("projects", 0o755);
    let absent = scratch.path.join("absent");
    assert!(matches!(prepare(&absent, &projects, &stranger()), Ok(Preparation::Unchanged(_))));
    assert!(fs::symlink_metadata(&absent).is_err(), "an absent root is never created here");

    let owned = scratch.dir("owned", 0o700);
    assert!(matches!(prepare(&owned, &projects, &me()), Ok(Preparation::Unchanged(_))));
    assert_eq!(mode(&owned), 0o700, "a root the account can use is not changed");

    let file = scratch.path.join("file");
    fs::write(&file, b"").unwrap();
    assert!(matches!(prepare(&file, &projects, &stranger()), Ok(Preparation::Ineligible(_))));
}

#[test]
fn an_empty_unusable_root_is_prepared_through_its_descriptor_and_its_ownership_is_handed_over() {
    let scratch = Scratch::new();
    let projects = scratch.dir("projects", 0o755);
    let root = scratch.dir("app", 0o700);
    let Ok(Preparation::Prepared { ownership, before }) = prepare_unusable(&root, &projects, &me(), observed(&root), never) else {
        panic!("not prepared");
    };
    assert_eq!(before, Before { uid: me().uid, gid: me().gid, mode: 0o700 });
    let metadata = fs::metadata(&root).unwrap();
    assert_eq!((std::os::unix::fs::MetadataExt::uid(&metadata), std::os::unix::fs::MetadataExt::gid(&metadata)), (me().uid, me().gid));
    assert_eq!(mode(&root), PREPARED_MODE);
    assert_eq!(mode(&projects), 0o755, "project storage is untouched");
    assert!(
        matches!(InstallationOwnership::acquire(&root), Err(OwnershipError::Contended)),
        "the prepared root stays owned, with no interval another process could adopt it in"
    );
    drop(ownership);
}

#[test]
fn a_nonempty_root_is_never_adopted() {
    let scratch = Scratch::new();
    let projects = scratch.dir("projects", 0o755);
    let root = scratch.dir("app", 0o700);
    fs::write(root.join("creatorcrate.db"), b"").unwrap();
    assert!(matches!(prepare_unusable(&root, &projects, &me(), observed(&root), never), Ok(Preparation::Ineligible(_))));
    assert_eq!(mode(&root), 0o700);
}

#[test]
fn a_root_reached_through_a_symbolic_link_is_refused_unchanged() {
    let scratch = Scratch::new();
    let projects = scratch.dir("projects", 0o755);
    let real = scratch.dir("real", 0o700);
    let app = real.join("app");
    fs::create_dir(&app).unwrap();
    fs::set_permissions(&app, fs::Permissions::from_mode(0o700)).unwrap();
    let link = scratch.path.join("link");
    symlink(&real, &link).unwrap();
    for root in [link.clone(), link.join("app")] {
        assert!(matches!(prepare(&root, &projects, &stranger()), Err(Refusal { kind: Kind::Unsafe(_), changed: false })), "{}", root.display());
    }
    assert_eq!((mode(&real), mode(&app)), (0o700, 0o700));
}

#[test]
fn a_root_overlapping_project_storage_is_refused_unchanged() {
    let scratch = Scratch::new();
    let projects = scratch.dir("projects", 0o755);
    let within = projects.join("app");
    fs::create_dir(&within).unwrap();
    fs::set_permissions(&within, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(matches!(prepare(&within, &projects, &stranger()), Err(Refusal { kind: Kind::Unsafe(_), changed: false })));
    assert!(matches!(prepare(&projects, &within, &stranger()), Err(Refusal { kind: Kind::Unsafe(_), changed: false })));

    let root = scratch.dir("app", 0o700);
    let alias = scratch.path.join("alias");
    symlink(&root, &alias).unwrap();
    assert!(matches!(prepare(&root, &alias, &stranger()), Err(Refusal { kind: Kind::Unsafe(_), changed: false })), "the same directory under another path");
    let enclosing = scratch.path.join("enclosing");
    symlink(&scratch.path, &enclosing).unwrap();
    assert!(matches!(prepare(&root, &enclosing, &stranger()), Err(Refusal { kind: Kind::Unsafe(_), changed: false })), "a root within project storage");
    assert_eq!((mode(&root), mode(&within), mode(&projects)), (0o700, 0o700, 0o755));
}

#[test]
fn an_owned_root_is_refused_unchanged() {
    let scratch = Scratch::new();
    let projects = scratch.dir("projects", 0o755);
    let root = scratch.dir("app", 0o700);
    let held = InstallationOwnership::acquire(&root).unwrap();
    assert!(matches!(prepare(&root, &projects, &stranger()), Err(Refusal { kind: Kind::Owned, changed: false })));
    assert!(matches!(prepare_unusable(&root, &projects, &me(), observed(&root), never), Err(Refusal { kind: Kind::Owned, changed: false })));
    assert_eq!(mode(&root), 0o700);
    drop(held);
}

#[test]
fn a_substituted_root_is_refused_unchanged() {
    let scratch = Scratch::new();
    let projects = scratch.dir("projects", 0o755);
    let root = scratch.dir("app", 0o700);
    assert!(matches!(prepare_unusable(&root, &projects, &me(), observed(&projects), never), Err(Refusal { kind: Kind::Unsafe(_), changed: false })));
    assert_eq!(mode(&root), 0o700);
}

#[test]
fn a_path_that_is_not_normalized_or_is_the_filesystem_root_is_refused() {
    let scratch = Scratch::new();
    scratch.dir("a", 0o700);
    scratch.dir("b", 0o700);
    for root in [PathBuf::from("/"), scratch.path.join("a/../b"), PathBuf::from("relative")] {
        assert!(matches!(reach(&root), Err(Kind::Unsafe(_))), "{}", root.display());
    }
    let reached = reach(&scratch.path.join("b")).unwrap();
    assert_eq!(id_of(&rustix::fs::fstat(&reached.fd).unwrap()), observed(&scratch.path.join("b")));
    assert_eq!(reached.ancestors.first(), Some(&observed(Path::new("/"))));
    assert_eq!(reached.ancestors.last(), Some(&observed(&scratch.path)));
}

#[test]
fn only_a_completely_reduced_status_passes() {
    let account = account(999, 999, &[]);
    let reduced = "Name:\tcreatorcrate-nat\nUmask:\t0022\nUid:\t999\t999\t999\t999\nGid:\t999\t999\t999\t999\nGroups:\t999 \nThreads:\t1\nCapInh:\t0000000000000000\nCapPrm:\t0000000000000000\nCapEff:\t0000000000000000\nCapBnd:\t00000000a80425fb\nCapAmb:\t0000000000000000\nNoNewPrivs:\t1\n";
    assert_eq!(check(reduced, &account), Ok(()));
    for (from, to) in [
        ("Uid:\t999\t999\t999\t999", "Uid:\t999\t999\t0\t999"),
        ("Uid:\t999\t999\t999\t999", "Uid:\t999\t999\t999\t0"),
        ("Gid:\t999\t999\t999\t999", "Gid:\t0\t999\t999\t999"),
        ("Groups:\t999 ", "Groups:\t0 999 "),
        ("Groups:\t999 ", "Groups:\t"),
        ("CapPrm:\t0000000000000000", "CapPrm:\t0000000000000001"),
        ("CapEff:\t0000000000000000", "CapEff:\t00000000a80425fb"),
        ("CapAmb:\t0000000000000000", "CapAmb:\t0000000000000400"),
        ("CapInh:\t0000000000000000", "CapInh:\t0000000000000400"),
        ("NoNewPrivs:\t1", "NoNewPrivs:\t0"),
        ("NoNewPrivs:\t1\n", ""),
    ] {
        assert!(check(&reduced.replace(from, to), &account).is_err(), "{to:?}");
    }
}

#[test]
fn only_exactly_the_kept_supplementary_groups_pass() {
    let account = account(999, 999, &[0, 4243, 4242, 4242]);
    assert_eq!(account.groups, [999, 4242, 4243]);
    let reduced = "Uid:\t999\t999\t999\t999\nGid:\t999\t999\t999\t999\nGroups:\t999 4242 4243 \nCapInh:\t0000000000000000\nCapPrm:\t0000000000000000\nCapEff:\t0000000000000000\nCapAmb:\t0000000000000000\nNoNewPrivs:\t1\n";
    assert_eq!(check(reduced, &account), Ok(()));
    assert_eq!(check(&reduced.replace("999 4242 4243", "4243 999 4242"), &account), Ok(()), "in any order");
    for groups in ["999", "999 4242", "0 999 4242 4243", "999 4242 4243 4244", "999 4242 4243 4243", "4242 4243", "999 4242 x", ""] {
        let status = reduced.replace("999 4242 4243 ", groups);
        assert!(check(&status, &account).is_err(), "{groups:?}");
    }
    assert!(check(&reduced.replace("Groups:\t999 4242 4243 \n", ""), &account).is_err(), "no groups reported");
    // An account that would keep group 0 is refused, even by its own record.
    let mut root = account.clone();
    root.groups.insert(0, 0);
    assert!(check(&reduced.replace("999 4242 4243", "0 999 4242 4243"), &root).is_err());
}

#[test]
fn every_refusal_states_whether_the_root_was_changed() {
    let before = Refusal::before(Kind::Failed { operation: "changing its owner and group (fchown)", errno: Errno::PERM });
    let text = before.to_string();
    assert!(text.starts_with("ownership or permission preparation failed: changing its owner and group (fchown): "), "{text}");
    assert!(text.ends_with("; nothing was changed"), "{text}");
    let after = Refusal::after(Kind::Unsupported("after preparation the storage reports owner uid 0".to_owned())).to_string();
    assert!(after.starts_with("unsupported storage behavior: ") && after.ends_with("had been changed, for the runtime account"), "{after}");
    assert!(Refusal::before(Kind::Owned).to_string().ends_with("owns this installation; nothing was changed"));
}

#[test]
fn a_reduction_that_cannot_complete_fails_without_continuing() {
    // The test harness runs threads, and an unprivileged process cannot
    // change its groups: either way the reduction fails and reports it.
    assert!(!elevated(), "never reduce the test process itself");
    assert!(reduce(&me()).is_err());
}

#[test]
fn a_reduction_to_groups_holding_group_0_or_lacking_the_account_s_is_refused_before_any_change() {
    assert!(!elevated(), "never reduce the test process itself");
    let mut root = me();
    root.groups.insert(0, 0);
    let refused = reduce(&root).unwrap_err();
    assert!(refused.contains("hold group 0 or lack group"), "{refused}");
    let lacking = Account { groups: vec![me().gid + 1], ..me() };
    assert!(reduce(&lacking).unwrap_err().contains("hold group 0 or lack group"));
}
