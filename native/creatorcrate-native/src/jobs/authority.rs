//! Exact native operation authority (EA-02-P1 items 2 and 3): what a job
//! that holds no project grant ([`super::Continuation::phased`]) protects
//! while it acts, as the paths it reads and writes in one storage binding.
//!
//! A [`Footprint`] is held by its job's record in the engine table from the
//! transition that grants it with the job's execution capacity
//! ([`super::Wait::Authorize`]) until the job's last step has returned, and is
//! decided only under the table lock. It names:
//!
//! - **reads**, held from the grant until the job releases them
//!   ([`super::Execution::release_reads`]) or ends;
//! - **planned writes**, each held only from its own claim
//!   ([`super::Execution::claim_write`]), made immediately before the durable
//!   admission of that write, until the job ends (or the durable admission
//!   refused it, [`super::Execution::release_write`]);
//! - or, [`Footprint::whole`], the whole binding (an effect on the binding
//!   itself, such as its lifecycle).
//!
//! **Conflicts**, on whole path components as the binding compares names:
//! a read is incompatible with a write of the same entry and with a write
//! that vacates an ancestor of it; a whole-binding footprint with every
//! other footprint of the binding. Reads never exclude each other, and
//! writes never exclude each other here: their conflicts are the durable
//! admission's (`crate::durable`) and the no-replace primitive's, unchanged,
//! so a live claim never changes which of two writes of one destination
//! wins. Footprints of different bindings are never compared.
//!
//! A write claim is decided at once and never waits: it is refused where
//! another job holds an incompatible read or the whole binding, so no two
//! holders ever wait for each other's claims. Reads are requested only with
//! the job's execution capacity, by a job holding no authority.
//!
//! **Order.** What is held decides who may go on; who waited longer decides
//! only between requests that concern each other. A waiter is passed at most
//! once by a newer request that keeps it waiting; from then on such requests
//! wait behind it, and no others do ("Bounded progression" in the engine's
//! documentation).
//!
//! **Names.** A binding that is case-sensitive compares components byte for
//! byte. One that is case-insensitive or not established compares them
//! after Unicode lowercase mapping of each character, with a final sigma
//! taken as sigma: every pair `crate::durable::Names` takes as one entry is
//! one entry here too, and comparing allocates nothing, so it is done under
//! the engine's lock. Two footprints are compared in one mode, their pair's
//! ([`Binding::names`]: exact only where both are established exact), in
//! both directions. So that one index serves either mode, every read index
//! is ordered folded ([`order`] under `Names::Folded`): folding only merges
//! entries, so an exact match, and every path beneath an entry, lies within
//! the folded run [`holds`] scans.

use std::cmp::Ordering;

use crate::durable::Names;

/// The storage binding a footprint's paths lie in: the projects root it is
/// granted under (its root label), the project directory beneath that root,
/// and how the binding compares names, as its composition grants it to every
/// scope of that root. Two footprints are of one binding where their roots
/// are the same root and their directories name one entry of it, compared
/// case-sensitively only where both bindings are established so, so two
/// project records whose directories alias on storage that folds case are
/// one binding. Each footprint compares its own paths as its binding's names
/// say.
#[derive(Clone, Copy, Debug)]
pub struct Binding<'a> {
    /// The project grant the job was admitted with: it must be the job's
    /// own project.
    pub project: &'a str,
    pub root: &'a str,
    pub directory: &'a str,
    pub names: Names,
}

impl Binding<'_> {
    /// How two bindings compare a name: case-sensitively only where both
    /// are established case-sensitive.
    pub(super) fn names(&self, other: &Binding<'_>) -> Names {
        if self.names == Names::Exact && other.names == Names::Exact {
            Names::Exact
        } else {
            Names::Folded
        }
    }

    fn same(&self, other: &Binding<'_>) -> bool {
        self.root == other.root && relation(self.directory, other.directory, self.names(other)) == Relation::Same
    }
}

/// What a job protects while it acts (see the module documentation). Its
/// claimed state is changed only by the engine, under its table lock
/// ([`Engaged`]).
pub trait Footprint: Send + Sync + 'static {
    fn binding(&self) -> Binding<'_>;

    /// Whether it claims the whole binding.
    fn whole(&self) -> bool {
        false
    }

    /// Whether one of its reads, unless released, is the entry `path`
    /// names, or, with `beneath`, lies strictly beneath it, compared as
    /// `names` (the pair's mode, [`Binding::names`]) through its folded
    /// index ([`holds`]).
    fn reads(&self, path: &str, beneath: bool, names: Names) -> bool;

    /// Visits each write it holds, as its path and whether it vacates the
    /// entry there, until `visit` returns `true`; returns whether one did.
    fn writes(&self, visit: &mut dyn FnMut(&str, bool) -> bool) -> bool;

    /// Planned write `index`: its path and whether it vacates an entry.
    fn planned(&self, index: usize) -> Option<(&str, bool)>;

    /// Records planned write `index` as held or not.
    fn hold_write(&self, engaged: &Engaged, index: usize, held: bool);

    /// Releases every read.
    fn release_reads(&self, engaged: &Engaged);

    /// Holds its reads again as the engine grants it anew: a job that gave
    /// its footprint up to wait for a durable settlement asks for it again
    /// whole ([`super::Wait::Settle`]).
    fn grant_reads(&self, engaged: &Engaged) {
        let _ = engaged;
    }
}

/// A validated specification that is a footprint is one as it is held,
/// with the capacity that covers it.
impl<T: Footprint> Footprint for crate::specification::Validated<T> {
    fn binding(&self) -> Binding<'_> {
        self.get().binding()
    }

    fn whole(&self) -> bool {
        self.get().whole()
    }

    fn reads(&self, path: &str, beneath: bool, names: Names) -> bool {
        self.get().reads(path, beneath, names)
    }

    fn writes(&self, visit: &mut dyn FnMut(&str, bool) -> bool) -> bool {
        self.get().writes(visit)
    }

    fn planned(&self, index: usize) -> Option<(&str, bool)> {
        self.get().planned(index)
    }

    fn hold_write(&self, engaged: &Engaged, index: usize, held: bool) {
        self.get().hold_write(engaged, index, held)
    }

    fn release_reads(&self, engaged: &Engaged) {
        self.get().release_reads(engaged)
    }

    fn grant_reads(&self, engaged: &Engaged) {
        self.get().grant_reads(engaged)
    }
}

/// Proof that the caller is the engine deciding under its table lock: only
/// the engine makes one, so only it changes what a footprint holds.
pub struct Engaged(());

impl Engaged {
    pub(super) fn new() -> Engaged {
        Engaged(())
    }
}

/// Why a write claim was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaimRefused {
    /// The job holds no exact authority (and no project grant): nothing
    /// authorizes a write.
    Unauthorized,
    /// The footprint plans no such write.
    Unplanned,
    /// Job `job` holds a read of the entry, or beneath an entry the write
    /// vacates, or the whole binding.
    Conflict { job: u64 },
}

impl std::fmt::Display for ClaimRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClaimRefused::Unauthorized => write!(f, "not admitted: the job holds no authority for the write"),
            ClaimRefused::Unplanned => write!(f, "not admitted: the write is not planned"),
            ClaimRefused::Conflict { job } => {
                write!(f, "not admitted: job {job} holds a live read of the entry or of the binding")
            }
        }
    }
}

/// Whether `held`, another job's footprint, excludes `requested` (requested
/// or held): each one's writes against the other's reads, or a whole
/// binding.
pub(super) fn conflict(held: &dyn Footprint, requested: &dyn Footprint) -> bool {
    let (a, b) = (held.binding(), requested.binding());
    if !a.same(&b) {
        return false;
    }
    if held.whole() || requested.whole() {
        return true;
    }
    let names = a.names(&b);
    held.writes(&mut |path, vacates| requested.reads(path, vacates, names))
        || requested.writes(&mut |path, vacates| held.reads(path, vacates, names))
}

/// Whether a write `planner` plans would exclude a read of `reader` once it is
/// claimed. [`conflict`] tells what is held; this looks ahead of it, for a
/// request that is to be kept behind an older reader before it holds anything.
/// Costs one lookup in the reader's index for each planned write.
pub(super) fn plans_against(planner: &dyn Footprint, reader: &dyn Footprint) -> bool {
    let (a, b) = (planner.binding(), reader.binding());
    if !a.same(&b) {
        return false;
    }
    let names = a.names(&b);
    let mut index = 0;
    while let Some((path, vacates)) = planner.planned(index) {
        if reader.reads(path, vacates, names) {
            return true;
        }
        index += 1;
    }
    false
}

/// Whether `other`, another job's footprint, excludes the write of `path`
/// (`vacates`) by a job holding `own`.
pub(super) fn excludes_write(other: &dyn Footprint, own: &dyn Footprint, path: &str, vacates: bool) -> bool {
    let (a, b) = (other.binding(), own.binding());
    a.same(&b) && (other.whole() || other.reads(path, vacates, a.names(&b)))
}

/// Where a path lies relative to another, on whole components.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Relation {
    Same,
    /// The first is a strict ancestor of the second.
    Ancestor,
    /// The first lies strictly beneath the second.
    Descendant,
    Unrelated,
}

fn components(path: &str) -> impl Iterator<Item = &str> {
    path.split('/').filter(|component| !component.is_empty())
}

/// The characters a folded component compares as.
fn folded(c: char) -> impl Iterator<Item = char> {
    c.to_lowercase().map(|c| if c == 'ς' { 'σ' } else { c })
}

/// Orders two components as `names` compares them; `Equal` exactly where
/// they name one entry.
fn component(a: &str, b: &str, names: Names) -> Ordering {
    match names {
        Names::Exact => a.as_bytes().cmp(b.as_bytes()),
        Names::Folded if a == b => Ordering::Equal,
        Names::Folded => a.chars().flat_map(folded).cmp(b.chars().flat_map(folded)),
    }
}

/// Orders two paths component by component, so that every path beneath a
/// path directly follows it.
pub fn order(a: &str, b: &str, names: Names) -> Ordering {
    let (mut a, mut b) = (components(a), components(b));
    loop {
        match (a.next(), b.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => match component(x, y, names) {
                Ordering::Equal => {}
                unequal => return unequal,
            },
        }
    }
}

/// Where `a` lies relative to `b`.
pub fn relation(a: &str, b: &str, names: Names) -> Relation {
    let (mut a, mut b) = (components(a), components(b));
    loop {
        match (a.next(), b.next()) {
            (None, None) => return Relation::Same,
            (None, Some(_)) => return Relation::Ancestor,
            (Some(_), None) => return Relation::Descendant,
            (Some(x), Some(y)) if component(x, y, names) == Ordering::Equal => {}
            _ => return Relation::Unrelated,
        }
    }
}

/// Whether `sorted`, ordered by [`order`] under `Names::Folded` as `path_of`
/// reads each item (every footprint's index, whatever its binding's names),
/// holds the entry `target`, or, with `beneath`, a path strictly beneath it,
/// compared as `names`. The items folded-equal to `target`, then those
/// folded-beneath it, follow the first item not before it contiguously, and
/// every exact match lies among them, so only that run is compared: for an
/// entry, the folded-equal items; with `beneath`, also the folded
/// descendants.
pub fn holds<'a, T>(
    sorted: &'a [T],
    path_of: impl Fn(&'a T) -> &'a str,
    target: &str,
    beneath: bool,
    names: Names,
) -> bool {
    let (mut low, mut high) = (0, sorted.len());
    while low < high {
        let mid = low + (high - low) / 2;
        if order(path_of(&sorted[mid]), target, Names::Folded) == Ordering::Less {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    for item in &sorted[low..] {
        let path = path_of(item);
        match relation(path, target, Names::Folded) {
            Relation::Same => {}
            Relation::Descendant if beneath => {}
            _ => return false,
        }
        match relation(path, target, names) {
            Relation::Same => return true,
            Relation::Descendant if beneath => return true,
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn components_compare_whole_and_as_the_binding_grants_without_releasing_an_ambiguity() {
        use Relation::*;
        // Every pair the durable admission's folded comparison takes as one
        // entry (`str::to_lowercase` equality per component) is one here.
        let durable_same = |a: &str, b: &str| {
            components(a).map(str::to_lowercase).eq(components(b).map(str::to_lowercase))
        };
        for (a, b) in [
            ("art/a", "art/ab"),
            ("Exports/Cover.png", "exports/cover.png"),
            ("ÉTÉ/x", "été/x"),
            ("ΟΔΟΣ/x", "οδος/x"),
            ("ΟΔΟΣ/x", "ΟΔΟΣ/x"),
            ("İ/x", "i̇/x"),
            ("a//b/", "a/b"),
        ] {
            if durable_same(a, b) {
                assert_eq!(relation(a, b, Names::Folded), Same, "{a} {b}");
                assert_eq!(order(a, b, Names::Folded), Ordering::Equal, "{a} {b}");
            }
        }
        assert_eq!(relation("art/a", "art/ab", Names::Folded), Unrelated);
        assert_eq!(relation("art", "art/a", Names::Exact), Ancestor);
        assert_eq!(relation("art/a/b.png", "art/a", Names::Exact), Descendant);
        assert_eq!(relation("Exports/Cover.png", "exports/cover.png", Names::Exact), Unrelated);
        assert_eq!(relation("Exports/Cover.png", "exports/cover.png", Names::Folded), Same);
        assert_eq!(relation("ΟΔΟΣ", "οδος", Names::Folded), Same);
        assert_eq!(relation("ΟΔΟΣ", "οδοσ", Names::Folded), Same, "a final sigma is one entry with sigma");
        assert_eq!(relation("a//b/", "a/b", Names::Exact), Same);
    }

    #[test]
    fn a_sorted_index_finds_an_entry_and_what_lies_beneath_it_only() {
        for names in [Names::Exact, Names::Folded] {
            let mut paths = vec!["b/c.png", "a/b/c.png", "a/bc.png", "a/b.png", "A/B/D.png", "z.png", "a/b/c/d.png"];
            paths.sort_unstable_by(|a, b| order(a, b, Names::Folded));
            let holds = |target: &str, beneath: bool| holds(&paths, |p| p, target, beneath, names);
            assert!(holds("a/b.png", false));
            assert!(holds("a/b/c.png", false));
            assert!(!holds("a/b", false), "no read of the directory itself");
            assert!(holds("a/b", true), "a read beneath it");
            assert!(holds("a", true));
            assert!(!holds("a/bc", true), "a sibling's prefix is no ancestor");
            assert!(!holds("y", true));
            assert!(holds("z.png", true));
            assert!(!holds("a/b/c.png/x", true));
            assert_eq!(holds("A/B/C.png", false), names == Names::Folded);
            assert_eq!(holds("a/b/d.png", false), names == Names::Folded);
            assert_eq!(holds("A/B", true), true, "A/B/D.png lies beneath A/B in either mode");
            assert_eq!(holds("A", true), true);
        }
        // An exact lookup finds an exact entry behind folded-equal ones of
        // other case, and an exact descendant behind folded-only ones.
        let mut paths = vec!["X/a.png", "x/A.png", "x/a.png", "Y/1", "Y/2", "y/3"];
        paths.sort_unstable_by(|a, b| order(a, b, Names::Folded));
        assert!(holds(&paths, |p| p, "x/a.png", false, Names::Exact));
        assert!(holds(&paths, |p| p, "y", true, Names::Exact));
        assert!(!holds(&paths, |p| p, "x/a.PNG", false, Names::Exact));
        assert!(holds(&paths, |p| p, "x/a.PNG", false, Names::Folded));
    }

    struct One {
        names: Names,
        read: Option<&'static str>,
        write: Option<&'static str>,
    }

    impl Footprint for One {
        fn binding(&self) -> Binding<'_> {
            Binding { project: "p", root: "projects", directory: "p", names: self.names }
        }

        fn reads(&self, path: &str, beneath: bool, names: Names) -> bool {
            self.read.is_some_and(|read| holds(&[read], |p| p, path, beneath, names))
        }

        fn writes(&self, visit: &mut dyn FnMut(&str, bool) -> bool) -> bool {
            self.write.is_some_and(|write| visit(write, false))
        }

        fn planned(&self, _: usize) -> Option<(&str, bool)> {
            self.write.map(|write| (write, false))
        }

        fn hold_write(&self, _: &Engaged, _: usize, _: bool) {}

        fn release_reads(&self, _: &Engaged) {}
    }

    /// F6: an exact and a folded binding compare folded, in both directions
    /// and for both roles, whichever one's index is searched.
    #[test]
    fn an_exact_and_a_folded_binding_conflict_symmetrically() {
        for (writer, reader) in [(Names::Folded, Names::Exact), (Names::Exact, Names::Folded)] {
            let held = One { names: writer, read: None, write: Some("A/x.png") };
            let requested = One { names: reader, read: Some("a/x.png"), write: None };
            assert!(conflict(&held, &requested), "{writer:?} write, {reader:?} read");
            assert!(conflict(&requested, &held), "{reader:?} read held, {writer:?} write requested");
            assert!(excludes_write(&requested, &held, "A/x.png", false));
        }
        let held = One { names: Names::Exact, read: None, write: Some("A/x.png") };
        let requested = One { names: Names::Exact, read: Some("a/x.png"), write: None };
        assert!(!conflict(&held, &requested), "two exact bindings keep case apart");
        assert!(!excludes_write(&requested, &held, "A/x.png", false));
    }
}
