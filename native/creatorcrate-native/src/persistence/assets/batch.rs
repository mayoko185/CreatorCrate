//! What the database holds of a batch: one operation on the files of several
//! assets of a project, which moves them, copies them, deletes them or renames
//! them ([`Kind`]).
//!
//! **One operation, whole or not at all.** A batch is decided
//! ([`Store::plan_asset_batch`]), admitted ([`Write::admit_asset_batch`]) and
//! registered ([`Write::register_asset_batch`]) as a single change is
//! ([`super`]), under the same label, in one short transaction each whatever
//! its size. Nothing of it is ever registered in part: until all its files are
//! where they are to be, the records say what they said before, and that is
//! where every file goes back to.
//!
//! **Its items** are its physical steps in their order ([`Step`]), one for each
//! file, or two for one that has to step aside for another. Each protects the
//! names it takes a file from and to. Its operation's own context marks it as a
//! batch and says what it does ([`Interruption`]); an item's says by what its
//! file is recognized. That of a copy is not known before the copy is made, so
//! it is recorded in between ([`Write::stage_asset_copies`]), before the copy
//! gets a name anyone can see.
//!
//! **Interrupted**, a batch that is not registered is taken back, from its last
//! step to its first, a page at a time ([`Write::unreturned_asset_files`]): what
//! that holds has one bound, whatever the batch. A deletion that is registered
//! is finished.

use std::collections::BTreeSet;

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use super::numbering::{self, AskedNumbering, Numbering};
use super::{
    ASSET_MISSING, ASSET_NOT_FOUND, Asset, BUSY, CASE_ONLY, CONFLICT, Category, DIRECTORY_UNSAFE, Ending, Facts, INVALID_FILENAME, LABEL, MARKER,
    NAME_BYTES, PATH_BYTES, PATH_PENDING, PROJECT_ARCHIVED, PROJECT_NOT_FOUND, RELOCATE, SOURCE_UNSAFE, UNCHANGED, category, outcome, review,
    unusable, with_extension,
};
use crate::authentication::service::iso_timestamp;
use crate::durable::{Names, private_dir};
use crate::jobs::authority::{Relation, order, relation};
use crate::persistence::category::plain_component;
use crate::persistence::creation::{Decided, Refusal};
use crate::persistence::missing::{IDS_BYTES, Ids, Listed, protected_paths};
use crate::persistence::obligations::{ProjectStanding, read_standing};
use crate::persistence::projects::{COMPENSATED, COMPLETED, KEPT};
use crate::persistence::records::{Effect, ItemOutcome, ItemState, OperationFields, OperationId, Phase, PlannedItem, Write};
use crate::persistence::{PersistenceError, Store, now_ms};
use crate::scan::walk::{extension, media_type, name_of};
use crate::specification::ALLOCATION_OVERHEAD;

/// The most files of one batch: each has two names, which are as many paths as
/// one operation may affect.
pub const MEMBERS: usize = 30_000;
/// The member of an operation's context that marks a batch.
const CONTEXT: &str = "asset_batch";
const VERSION: u64 = 1;
/// The longest context of an item, and the longest private name of a file.
const ITEM_BYTES: usize = 256;
const ASIDE_BYTES: usize = 80;
/// The paths one page of an interrupted batch holds, unless one item alone has
/// more; and the most items of it.
const PAGE_BYTES: usize = 16 * 1024;
const PAGE_ITEMS: u32 = 64;

/// The project records no directory, or what it records is unsafe.
pub const UNSAFE: &str = "PROJECT_DIRECTORY_UNSAFE";
pub const PUBLISHED: &str = "DELETE_PUBLISHED_RELEASE_ASSET";
pub const STALE: &str = "DELETE_STALE_ASSET";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Directly into a category's directory, or the project's own.
    Move,
    /// Likewise, the files staying where they are too.
    Copy,
    Delete,
    /// Each beside where it is, under a new name with the extension it has. The
    /// names may be those that others of them have now.
    Rename,
}

/// The application's codes for what refuses a batch, which each kind has its
/// own of.
pub struct Codes {
    /// One of the assets, or where they are to go, does not allow it.
    pub precheck: &'static str,
    /// Something has a name one of them is to have.
    pub conflict: &'static str,
    /// Two of them are to have one name.
    pub duplicate: &'static str,
}

impl Kind {
    const ALL: [Kind; 4] = [Kind::Move, Kind::Copy, Kind::Delete, Kind::Rename];

    /// The operation as a request and a record name it.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Move => "move_batch",
            Kind::Copy => "copy_batch",
            Kind::Delete => "delete_batch",
            Kind::Rename => "rename_batch",
        }
    }

    pub fn named(name: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|kind| kind.name() == name)
    }

    pub fn codes(self) -> Codes {
        let (precheck, conflict, duplicate) = match self {
            Kind::Move => ("BATCH_PRECHECK_FAILED", "BATCH_DESTINATION_CONFLICT", "BATCH_DUPLICATE_DESTINATION"),
            Kind::Copy => ("COPY_PRECHECK_FAILED", "COPY_DESTINATION_CONFLICT", "COPY_DUPLICATE_DESTINATION"),
            Kind::Delete => ("DELETE_PRECHECK_FAILED", "DELETE_PRECHECK_FAILED", "DELETE_PRECHECK_FAILED"),
            Kind::Rename => ("RENAME_PRECHECK_FAILED", CONFLICT, "INTRA_BATCH_DESTINATION_CONFLICT"),
        };
        Codes { precheck, conflict, duplicate }
    }

    /// The private directory of operation `id`, directly in the project's.
    pub fn aside(self, id: &OperationId) -> String {
        let what = match self {
            Kind::Move => "move",
            Kind::Copy => "copy",
            Kind::Delete => "delete",
            Kind::Rename => "rename",
        };
        format!(".creatorcrate-{what}-{}", id.as_str())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct AskedBatch {
    pub kind: Kind,
    pub project: i64,
    /// Whose files, in the order they were asked for.
    pub assets: Vec<i64>,
    /// The category they go into; none is the project's own directory.
    pub into: Option<i64>,
    /// Of a renaming, the new name of each without its extension.
    pub names: Vec<String>,
    /// Of a deletion, the witness of the reviewed state of each, or none.
    pub reviewed: Vec<String>,
    /// Of a renaming that is an Auto Rename: `assets` are all of a category, and
    /// their names are made here.
    pub numbering: Option<AskedNumbering>,
}

/// One asset of a batch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Member {
    pub asset: i64,
    pub from: String,
    /// Where its file, or the copy of it, is to be; empty where it is deleted.
    pub to: String,
    /// The category the asset is in.
    pub was: Option<i64>,
    /// The source it had, where that was reviewed.
    generation: Option<i64>,
    /// Whether it is animated, as its record says.
    animated: Option<i64>,
    /// Of a renaming: an asset beside the batch is recorded at `to`.
    pub taken: bool,
}

impl Member {
    /// One of an Auto Rename of `category`, which has no new name yet.
    pub(super) fn numbered(asset: i64, from: String, category: i64) -> Member {
        Member { asset, from, was: Some(category), ..Member::default() }
    }
}

/// A batch that is decided, with everything it was decided from.
#[derive(Debug)]
pub struct Batched {
    pub kind: Kind,
    pub project: i64,
    pub directory: String,
    pub owner: String,
    pub into: Option<Category>,
    pub members: Vec<Member>,
    /// The members in the order of their assets' ids.
    by_asset: Vec<u32>,
    /// Every name of a member, and whether it is the one it is to have, in the
    /// order of the names folded.
    names: Vec<(u32, bool)>,
    /// Of an Auto Rename, what its review depends on.
    numbering: Option<Numbering>,
}

/// What was decided of a batch, in the order it is told.
#[derive(Debug)]
pub enum PlannedBatch {
    /// The project has no directory, or none established as its own.
    Unowned { directory: bool },
    /// Refused, once the project's directory is proven its own.
    Refused { directory: String, owner: String, code: &'static str },
    /// An Auto Rename, whose files are still to be looked at and named.
    Numbered {
        directory: String,
        owner: String,
        members: Vec<Member>,
        /// Why a member gets no new name, by the member.
        codes: Vec<Option<&'static str>>,
        numbering: Numbering,
    },
    Batch {
        batch: Batched,
        /// Refused, once the category's directory was found.
        code: Option<&'static str>,
        /// Of a renaming: why a member cannot have its new name, by the member.
        codes: Vec<Option<&'static str>>,
    },
}

/// One physical step: which member's file moves, and between which of its names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step {
    pub member: u32,
    pub leg: Leg,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leg {
    /// From where it is to where it is to be.
    Whole,
    /// From where it is to its private name.
    Aside,
    /// From its private name to where it is to be.
    Back,
}

/// The private name of member `member`'s file.
pub fn private(aside: &str, member: u32) -> String {
    format!("{aside}/{member}")
}

fn name_at<'m>(members: &'m [Member], (member, new): &(u32, bool)) -> &'m str {
    let member = &members[*member as usize];
    if *new { &member.to } else { &member.from }
}

impl Batched {
    fn new(kind: Kind, (project, directory, owner): (i64, String, String), into: Option<Category>, members: Vec<Member>, by_asset: Vec<u32>) -> Batched {
        let mut names = Vec::with_capacity(2 * members.len());
        for (index, member) in (0u32..).zip(&members) {
            names.extend((!member.from.is_empty()).then_some((index, false)));
            names.extend((!member.to.is_empty()).then_some((index, true)));
        }
        names.sort_unstable_by(|a, b| order(name_at(&members, a), name_at(&members, b), Names::Folded));
        Batched { kind, project, directory, owner, into, members, by_asset, names, numbering: None }
    }

    /// The renaming of `members`, each to the name its review gave it.
    pub fn numbered(project: i64, (directory, owner): (String, String), members: Vec<Member>, numbering: Numbering) -> Batched {
        let mut by_asset: Vec<u32> = (0..members.len() as u32).collect();
        by_asset.sort_unstable_by_key(|member| members[*member as usize].asset);
        let batch = Batched::new(Kind::Rename, (project, directory, owner), None, members, by_asset);
        Batched { numbering: Some(numbering), ..batch }
    }

    /// Whether `asset` is a member.
    pub(super) fn has(&self, asset: i64) -> bool {
        self.member_of(asset).is_some()
    }

    /// The member asset `asset` is.
    fn member_of(&self, asset: i64) -> Option<u32> {
        let at = self.by_asset.binary_search_by_key(&asset, |member| self.members[*member as usize].asset).ok()?;
        Some(self.by_asset[at])
    }

    /// Hands `each` every name that is `path` or, with `beneath`, lies beneath
    /// it, names compared folded, until it answers true; whether it did.
    pub fn run(&self, path: &str, beneath: bool, mut each: impl FnMut(u32, bool) -> bool) -> bool {
        let first = self.names.partition_point(|name| order(name_at(&self.members, name), path, Names::Folded).is_lt());
        for name in &self.names[first..] {
            match relation(name_at(&self.members, name), path, Names::Folded) {
                Relation::Same => {}
                Relation::Descendant if beneath => {}
                _ => return false,
            }
            if each(name.0, name.1) {
                return true;
            }
        }
        false
    }

    /// Hands `each` every member one of whose names is `held`, lies beneath it
    /// or above it.
    pub fn touched(&self, held: &str, mut each: impl FnMut(u32)) {
        let mut note = |member, _| {
            each(member);
            false
        };
        self.run(held, true, &mut note);
        for (end, _) in held.match_indices('/') {
            self.run(&held[..end], false, &mut note);
        }
    }

    /// The other member whose file has the name now that `member` is to have.
    pub fn waits_for(&self, member: u32) -> Option<u32> {
        let mut found = None;
        self.run(&self.members[member as usize].to, false, |other, new| {
            if !new && other != member {
                found = Some(other);
            }
            found.is_some()
        });
        found
    }

    /// Marks, in `codes`, every member that is to have a name another one is to
    /// have too, of those without a code.
    pub fn mark_duplicates(&self, codes: &mut [Option<&'static str>]) {
        let duplicate = self.kind.codes().duplicate;
        let mut last: Option<u32> = None;
        for name in &self.names {
            let (member, true) = *name else { continue };
            if codes[member as usize].is_some_and(|code| code != duplicate) {
                continue;
            }
            let path = name_at(&self.members, name);
            if let Some(last) = last
                && relation(&self.members[last as usize].to, path, Names::Folded) == Relation::Same
            {
                codes[last as usize] = Some(duplicate);
                codes[member as usize] = Some(duplicate);
            }
            last = Some(member);
        }
    }

    /// Hands `each` every directory a name of the batch lies in, the project's
    /// own aside.
    pub fn directories(&self, mut each: impl FnMut(&str)) {
        let mut last = None;
        for name in &self.names {
            let parent = name_at(&self.members, name).rsplit_once('/').map(|(parent, _)| parent);
            if let Some(parent) = parent
                && last != Some(parent)
            {
                each(parent);
                last = Some(parent);
            }
        }
    }

    /// The names step `step` takes its file from and to.
    pub fn ends(&self, aside: &str, step: Step) -> (String, String) {
        let member = &self.members[step.member as usize];
        match step.leg {
            Leg::Whole => (member.from.clone(), member.to.clone()),
            Leg::Aside => (member.from.clone(), private(aside, step.member)),
            Leg::Back => (private(aside, step.member), member.to.clone()),
        }
    }
}

impl AskedBatch {
    /// What the job of the batch holds of it at its largest, `recorded` being
    /// the bytes of the paths and names its assets are recorded under: the
    /// batch as it is asked for, decided and claimed; what is known of each file
    /// and done with it; and the texts of its record. What does not grow with it
    /// is not in this.
    pub fn held_bytes(&self, recorded: u64) -> u64 {
        let overhead = ALLOCATION_OVERHEAD;
        let count = self.assets.len() as u64;
        let submitted: u64 = self.names.iter().chain(&self.reviewed).map(|text| text.len() as u64 + overhead).sum();
        let paths = recorded + count * overhead + 2 * recorded + submitted + count * (NAME_BYTES as u64 + 1 + overhead);
        let each = size_of::<(i64, String, String)>() + size_of::<Member>() + size_of::<Facts>() + 3 * size_of::<Option<&str>>() + 4 * size_of::<u32>()
            // Its names in order, its two steps, and how each ended.
            + 2 * size_of::<(u32, bool)>() + 2 * size_of::<Step>() + 2 * size_of::<(u32, Ending)>()
            // Of each step, its texts and the item they make.
            + 2 * (ITEM_BYTES + 2 * ASIDE_BYTES + 3 * size_of::<String>() + size_of::<PlannedItem<'_>>());
        let numbered = self.numbering.as_ref().map_or(0, |numbering| numbering.held_bytes(count, recorded));
        submitted + paths + count * (each as u64 + 6 * overhead) + numbered
    }
}

struct Row {
    asset: Asset,
    animated: Option<i64>,
}

const ROW: &str = "SELECT category_id, CASE WHEN octet_length(relative_path) <= ?3 THEN relative_path ELSE '' END,
        CASE WHEN octet_length(filename) <= ?3 THEN filename ELSE '' END, source_generation, is_present = 1, source_animated
     FROM assets WHERE id = ?1 AND project_id = ?2";

/// Asset `id` of `project`, by a statement of [`ROW`].
fn row(find: &mut rusqlite::Statement<'_>, project: i64, id: i64) -> Result<Option<Row>, PersistenceError> {
    let found = find
        .query_row(params![id, project, PATH_BYTES as i64], |row| {
            Ok(Row {
                asset: Asset { project, category: row.get(0)?, path: row.get(1)?, filename: row.get(2)?, generation: row.get(3)?, present: row.get(4)? },
                animated: row.get(5)?,
            })
        })
        .optional()?;
    if found.as_ref().is_some_and(|row| row.asset.path.is_empty() || row.asset.filename.is_empty()) {
        return Err(PersistenceError::Conflict("an asset is recorded under a path no file can have".to_owned()));
    }
    Ok(found)
}

/// Whether a published release has asset `?1` of project `?2`.
pub(in crate::persistence) const IN_PUBLISHED: &str = "SELECT 1 FROM assets AS asset JOIN release_assets AS member ON member.asset_id = asset.id
     JOIN releases AS published ON published.id = member.release_id
     WHERE asset.id = ?1 AND asset.project_id = ?2 AND published.published_date IS NOT NULL";
/// The asset of project `?1` recorded at `?2`.
const AT: &str = "SELECT id FROM assets WHERE project_id = ?1 AND relative_path = ?2";

fn reserved(path: &str) -> bool {
    path.to_lowercase() == MARKER
}

/// Why the file of `row` cannot be renamed to `basename`, or its new path.
fn renamed(row: Option<&Row>, basename: &str) -> Result<String, &'static str> {
    let Row { asset, .. } = row.ok_or(ASSET_NOT_FOUND)?;
    if !asset.present {
        return Err(ASSET_MISSING);
    }
    let current = name_of(&asset.path);
    let name = with_extension(basename, current);
    if unusable(basename) || unusable(&name) {
        return Err(INVALID_FILENAME);
    }
    if name == current {
        return Err(UNCHANGED);
    }
    if name.to_lowercase() == current.to_lowercase() {
        return Err(CASE_ONLY);
    }
    let to = format!("{}{name}", &asset.path[..asset.path.len() - current.len()]);
    if reserved(&to) {
        return Err(INVALID_FILENAME);
    }
    if to.len() > PATH_BYTES { Err(DIRECTORY_UNSAFE) } else { Ok(to) }
}

fn plan(conn: &Connection, asked: &AskedBatch) -> Result<Decided<PlannedBatch>, PersistenceError> {
    if let Some(numbering) = &asked.numbering {
        return numbering::plan(conn, asked, numbering);
    }
    let refuse = |code| Ok(Err(Refusal::code(code)));
    let (kind, project) = (asked.kind, asked.project);
    let precheck = kind.codes().precheck;
    let mut by_asset: Vec<u32> = (0..asked.assets.len() as u32).collect();
    by_asset.sort_unstable_by_key(|member| asked.assets[*member as usize]);
    if by_asset.windows(2).any(|pair| asked.assets[pair[0] as usize] == asked.assets[pair[1] as usize]) {
        return refuse(precheck);
    }
    let Some(ProjectStanding { directory, archived, owner }) = read_standing(conn, project)? else { return refuse(PROJECT_NOT_FOUND) };
    if archived {
        return refuse(PROJECT_ARCHIVED);
    }
    if kind == Kind::Delete {
        let mut published = conn.prepare(IN_PUBLISHED)?;
        for asset in &asked.assets {
            if published.exists([*asset, project])? {
                return refuse(PUBLISHED);
            }
        }
    }
    let Some(directory) = directory else { return Ok(Ok(PlannedBatch::Unowned { directory: false })) };
    let Some(owner) = owner else { return Ok(Ok(PlannedBatch::Unowned { directory: true })) };
    let into = match asked.into {
        None => None,
        Some(id) => match category(conn, project, id)? {
            Some((slug, true)) if plain_component(&slug) => Some(Category { id, slug }),
            Some((_, true)) => return Ok(Ok(PlannedBatch::Refused { directory, owner, code: UNSAFE })),
            None | Some((_, false)) => return Ok(Ok(PlannedBatch::Refused { directory, owner, code: precheck })),
        },
    };
    members(conn, asked, (directory, owner), into, by_asset).map(Ok)
}

/// Decides each member of a batch whose project and category allow it.
fn members(
    conn: &Connection,
    asked: &AskedBatch,
    (directory, owner): (String, String),
    into: Option<Category>,
    by_asset: Vec<u32>,
) -> Result<PlannedBatch, PersistenceError> {
    let (kind, project) = (asked.kind, asked.project);
    let codes_of = kind.codes();
    let mut find = conn.prepare(ROW)?;
    let mut members: Vec<Member> = Vec::with_capacity(asked.assets.len());
    let mut codes = Vec::with_capacity(if kind == Kind::Rename { asked.assets.len() } else { 0 });
    let mut code = None;
    for (index, asset) in asked.assets.iter().enumerate() {
        let found = row(&mut find, project, *asset)?;
        if kind == Kind::Rename {
            let decided = renamed(found.as_ref(), asked.names.get(index).map_or("", String::as_str));
            codes.push(decided.as_ref().err().copied());
            let (from, was) = found.map(|row| (row.asset.path, row.asset.category)).unwrap_or_default();
            members.push(Member { asset: *asset, from, to: decided.unwrap_or_default(), was, ..Member::default() });
            continue;
        }
        let Some(Row { asset: found, animated }) = found.filter(|row| row.asset.present) else {
            code = Some(codes_of.precheck);
            break;
        };
        let reviewed = asked.reviewed.get(index);
        if reviewed.is_some_and(|reviewed| *reviewed != review(*asset, &found)) {
            code = Some(STALE);
            break;
        }
        let to = match kind {
            Kind::Delete => String::new(),
            _ => into.as_ref().map_or_else(|| found.filename.clone(), |into| format!("{}/{}", into.slug, found.filename)),
        };
        if kind != Kind::Delete && (kind == Kind::Move && to == found.path || reserved(&to) || to.len() > PATH_BYTES) {
            code = Some(codes_of.precheck);
            break;
        }
        members.push(Member {
            asset: *asset,
            generation: reviewed.is_some().then_some(found.generation),
            from: found.path,
            to,
            was: found.category,
            animated,
            taken: false,
        });
    }
    if matches!(kind, Kind::Move | Kind::Copy) {
        // Of the members before one that is refused, as they are looked at in
        // order.
        let mut names = BTreeSet::new();
        if !members.iter().all(|member| names.insert(member.to.as_str())) {
            code = Some(codes_of.duplicate);
        }
        drop(names);
        if code.is_none() {
            let mut at = conn.prepare(AT)?;
            for member in &members {
                let taken: Option<i64> = at.query_row(params![project, member.to], |row| row.get(0)).optional()?;
                if taken.is_some_and(|taken| kind == Kind::Copy || taken != member.asset) {
                    code = Some(codes_of.conflict);
                    break;
                }
            }
        }
    }
    let by_asset = if code.is_some() { Vec::new() } else { by_asset };
    let mut batch = Batched::new(kind, (project, directory, owner), into, members, by_asset);
    if kind == Kind::Rename {
        let mut at = conn.prepare(AT)?;
        for index in 0..batch.members.len() {
            let taken: Option<i64> = at.query_row(params![project, batch.members[index].to], |row| row.get(0)).optional()?;
            batch.members[index].taken = taken.is_some_and(|taken| batch.member_of(taken).is_none());
        }
    }
    Ok(PlannedBatch::Batch { batch, code, codes })
}

/// Whether everything `batch` was decided from is still so, and if not, why it
/// is refused now.
fn holds(conn: &Connection, batch: &Batched) -> Result<Decided<()>, PersistenceError> {
    let refuse = |code| Ok(Err(Refusal::code(code)));
    let codes = batch.kind.codes();
    let Some(standing) = read_standing(conn, batch.project)? else { return refuse(PROJECT_NOT_FOUND) };
    if standing.archived {
        return refuse(PROJECT_ARCHIVED);
    }
    if standing.directory.as_ref() != Some(&batch.directory) || standing.owner.as_ref() != Some(&batch.owner) {
        return refuse(BUSY);
    }
    if let Some(into) = &batch.into {
        match category(conn, batch.project, into.id)? {
            None | Some((_, false)) => return refuse(codes.precheck),
            Some((slug, true)) if slug != into.slug => return refuse(BUSY),
            Some(_) => {}
        }
    }
    let (mut find, mut at, mut published) = (conn.prepare(ROW)?, conn.prepare(AT)?, conn.prepare(IN_PUBLISHED)?);
    for member in &batch.members {
        let Some(row) = row(&mut find, batch.project, member.asset)?.filter(|row| row.asset.present) else { return refuse(codes.precheck) };
        let same = row.asset.path == member.from && row.asset.category == member.was;
        if !same || member.generation.is_some_and(|reviewed| reviewed != row.asset.generation) {
            return refuse(if member.generation.is_some() { STALE } else { BUSY });
        }
        if batch.kind == Kind::Delete {
            if published.exists([member.asset, batch.project])? {
                return refuse(PUBLISHED);
            }
            continue;
        }
        let taken: Option<i64> = at.query_row(params![batch.project, member.to], |row| row.get(0)).optional()?;
        // One that is renamed too gives the name up.
        if taken.is_some_and(|taken| batch.kind != Kind::Rename || batch.member_of(taken).is_none()) {
            return refuse(codes.conflict);
        }
    }
    Ok(Ok(()))
}

/// Hands `each` every path of `project` something recorded still acts on.
fn protected(conn: &Connection, project: i64, root_label: &str, mut each: impl FnMut(&str)) -> Result<(), PersistenceError> {
    let mut paths = conn.prepare(&protected_paths())?;
    let mut rows = paths.query(params![project, root_label])?;
    while let Some(row) = rows.next()? {
        for column in 0..3 {
            if let Some(path) = row.get_ref(column)?.as_str_or_null().map_err(rusqlite::Error::from)? {
                each(path);
            }
        }
    }
    Ok(())
}

/// What an interrupted batch was doing, as its operation records it.
#[derive(Debug, PartialEq, Eq)]
pub struct Interruption {
    pub kind: Kind,
    pub project: i64,
    pub directory: String,
    pub owner: String,
    /// The records have changed already, so only the deleted files are left.
    pub registered: bool,
}

fn context(batch: &Batched) -> String {
    json!({ CONTEXT: { "version": VERSION, "operation": batch.kind.name(), "directory": batch.directory, "owner": batch.owner } }).to_string()
}

impl Interruption {
    pub(super) fn recorded(project: i64, phase: Phase, context: &str) -> Option<Interruption> {
        let context: Value = serde_json::from_str(context).ok()?;
        let context = context.get(CONTEXT)?;
        if context.get("version")?.as_u64()? != VERSION {
            return None;
        }
        let kind = Kind::named(context.get("operation")?.as_str()?)?;
        let registered = match phase {
            Phase::Executing | Phase::Attention => false,
            Phase::Cleanup if kind == Kind::Delete => true,
            _ => return None,
        };
        let text = |name: &str| context.get(name)?.as_str().map(str::to_owned);
        Some(Interruption { kind, project, directory: text("directory")?, owner: text("owner")?, registered })
    }
}

/// One step of an interrupted batch whose file is not known to be back.
#[derive(Debug, PartialEq, Eq)]
pub struct Unreturned {
    pub ordinal: u32,
    /// The name the file had, and the one it was to have.
    pub from: String,
    pub to: String,
    /// What it is recognized by: unknown for a copy that never got a name.
    pub file: Option<Facts>,
}

impl Write<'_> {
    /// Records that the files of `batch` are about to go `steps`, each
    /// recognized by its facts in `files`, and protects their names from here
    /// on; or refuses all of it, recording nothing.
    pub fn admit_asset_batch(
        &self,
        id: &OperationId,
        root_label: &str,
        batch: &Batched,
        steps: &[Step],
        files: &[Facts],
    ) -> Result<Decided<()>, PersistenceError> {
        // Its own commit, whose confirmation was lost.
        if self.phase_record(id)?.is_some() {
            return Ok(Ok(()));
        }
        if let Some(numbering) = &batch.numbering
            && !numbering.holds(self.conn, batch)?
        {
            return Ok(Err(Refusal::code(numbering::STALE_PLAN)));
        }
        if let Err(refusal) = holds(self.conn, batch)? {
            return Ok(Err(refusal));
        }
        let mut held = false;
        protected(self.conn, batch.project, root_label, |path| batch.touched(path, |_| held = true))?;
        if held {
            return Ok(Err(Refusal::code(PATH_PENDING)));
        }
        self.insert_native_operation(&OperationFields {
            id,
            label: LABEL,
            project_id: Some(batch.project),
            root_label,
            private_dir: &private_dir(id),
            registration_context: Some(&context(batch)),
        })?;
        let aside = batch.kind.aside(id);
        let texts: Vec<(String, String)> = steps
            .iter()
            .map(|step| {
                // Of a copy, only what it is copied from is known yet.
                let context = json!({ CONTEXT: { "file": files[step.member as usize].recorded() } }).to_string();
                (private(&aside, step.member), context)
            })
            .collect();
        self.insert_plan(
            id,
            steps.iter().zip(&texts).map(|(step, (private, context))| {
                let member = &batch.members[step.member as usize];
                let (effect, path, source) = match (batch.kind, step.leg) {
                    (Kind::Copy, _) => (Effect::Copy, &member.to, &member.from),
                    // Its own name is what is captured, under its private one.
                    (Kind::Delete, _) => (Effect::Capture, &member.from, private),
                    (_, Leg::Whole) => (Effect::Move, &member.to, &member.from),
                    (_, Leg::Aside) => (Effect::Move, private, &member.from),
                    (_, Leg::Back) => (Effect::Move, &member.to, private),
                };
                PlannedItem { effect, path, source_path: Some(source), registration_context: Some(context) }
            }),
        )?;
        self.advance(id, Phase::Preparing, Phase::Executing)?;
        self.admit_plan(id, steps.len() as u32)?;
        Ok(Ok(()))
    }

    /// Records what each copy, which has only its private name yet, is
    /// recognized by.
    pub fn stage_asset_copies(&self, id: &OperationId, copies: &[Facts]) -> Result<(), PersistenceError> {
        for (ordinal, copy) in (0u32..).zip(copies) {
            self.check_interrupted()?;
            self.record_item(
                id,
                ordinal,
                &ItemOutcome {
                    stage_name: Some(ordinal.to_string()),
                    stage_length: Some(copy.size.unsigned_abs()),
                    detail: Some(copy.recorded().to_string()),
                    ..outcome(ItemState::Planned, true, None)
                },
            )?;
        }
        Ok(())
    }

    /// Registers that every file of `batch` is where it was to be, each with the
    /// facts it has now, and ends operation `id`, except that of a deletion,
    /// whose files are still to go: the assets it made; or refuses all of it,
    /// registering nothing.
    pub fn register_asset_batch(&self, id: &OperationId, batch: &Batched, steps: usize, files: &[Facts]) -> Result<Decided<Listed>, PersistenceError> {
        if let Some(registered) = registered(self.conn, id)? {
            // Its own commit, whose confirmation was lost.
            return Ok(Ok(registered));
        }
        if let Err(refusal) = holds(self.conn, batch)? {
            return Ok(Err(refusal));
        }
        self.record_items(id, 0..steps as u32, &outcome(ItemState::Applied, false, None))?;
        let round = self
            .issue_registration(id)?
            .ok_or_else(|| PersistenceError::Conflict(format!("{} has nothing to register", id.as_str())))?;
        let listed = match batch.kind {
            Kind::Move | Kind::Rename => self.relocate_assets(id, batch, files)?,
            Kind::Copy => self.insert_copies(batch, files)?,
            Kind::Delete => self.delete_assets(batch)?,
        };
        self.conn.execute(
            "INSERT INTO native_registration_receipts (operation_id, registration_round, permit_token, reply, committed_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id.as_str(), round.round, round.permit_token, json!({ "count": listed.count, "ids": listed.ids }).to_string(), now_ms()],
        )?;
        self.settle_registration(id, round.round, Phase::Cleanup, false)?;
        if batch.kind != Kind::Delete {
            self.settle(id, Phase::Cleanup, COMPLETED)?;
            self.acknowledge(id)?;
        }
        self.log_batch(batch);
        Ok(Ok(listed))
    }

    fn relocate_assets(&self, id: &OperationId, batch: &Batched, files: &[Facts]) -> Result<Listed, PersistenceError> {
        let gone = || PersistenceError::Conflict("an asset of the batch is not where it was".to_owned());
        // No two rows may have one path even for a moment, and one may be to
        // have the path another has now.
        let aside = batch.kind.aside(id);
        let shifted = batch.kind == Kind::Rename;
        if shifted {
            let mut shift = self.conn.prepare("UPDATE assets SET relative_path = ?4 WHERE project_id = ?1 AND id = ?2 AND relative_path = ?3")?;
            for (index, member) in (0u32..).zip(&batch.members) {
                self.check_interrupted()?;
                if shift.execute(params![batch.project, member.asset, member.from, private(&aside, index)])? != 1 {
                    return Err(gone());
                }
            }
        }
        let mut relocate = self.conn.prepare(RELOCATE)?;
        for ((index, member), file) in (0u32..).zip(&batch.members).zip(files) {
            self.check_interrupted()?;
            let name = name_of(&member.to);
            let extension = extension(name);
            let private = shifted.then(|| private(&aside, index));
            let changed = relocate.execute(params![
                batch.project,
                member.asset,
                private.as_ref().unwrap_or(&member.from),
                member.to,
                name,
                extension,
                media_type(&extension),
                shifted,
                batch.into.as_ref().map(|into| into.id),
                file.size,
                iso_timestamp(file.modified_ms),
            ])?;
            if changed != 1 {
                return Err(gone());
            }
        }
        Ok(Listed { count: batch.members.len() as u64, ids: None })
    }

    fn insert_copies(&self, batch: &Batched, files: &[Facts]) -> Result<Listed, PersistenceError> {
        let mut insert = self.conn.prepare(
            "INSERT INTO assets (project_id, relative_path, category_id, nested_path, filename, extension, mime_type, size_bytes, modified_at,
                 source_animated, is_present, last_seen_at, missing_since)
             VALUES (?1, ?2, ?3, '', ?4, ?5, ?6, ?7, ?8, ?9, 1, datetime('now'), NULL) RETURNING id",
        )?;
        let mut ids = Ids::within(IDS_BYTES.min(10 * batch.members.len()));
        for (member, file) in batch.members.iter().zip(files) {
            self.check_interrupted()?;
            let name = name_of(&member.to);
            let extension = extension(name);
            ids.add(insert.query_row(
                params![
                    batch.project,
                    member.to,
                    batch.into.as_ref().map(|into| into.id),
                    name,
                    extension,
                    media_type(&extension),
                    file.size,
                    iso_timestamp(file.modified_ms),
                    member.animated,
                ],
                |row| row.get(0),
            )?);
        }
        Ok(ids.alone())
    }

    /// What refers to an asset goes with it by the schema's own references.
    fn delete_assets(&self, batch: &Batched) -> Result<Listed, PersistenceError> {
        let mut delete = self.conn.prepare("DELETE FROM assets WHERE project_id = ?1 AND id = ?2 AND relative_path = ?3")?;
        for member in &batch.members {
            self.check_interrupted()?;
            if delete.execute(params![batch.project, member.asset, member.from])? != 1 {
                return Err(PersistenceError::Conflict("an asset of the batch is not where it was".to_owned()));
            }
        }
        Ok(Listed { count: batch.members.len() as u64, ids: None })
    }

    fn log_batch(&self, batch: &Batched) {
        let count = batch.members.len();
        if batch.numbering.is_some() {
            return self.log_asset("info", "activity", "asset.bulk_renamed", "Assets renamed.", batch.project, &json!({ "assetCount": count }));
        }
        let into = batch.into.as_ref().map(|into| into.id);
        let (event, context) = match batch.kind {
            Kind::Move => ("asset.bulk_moved", json!({ "assetCount": count, "destinationCategoryId": into })),
            Kind::Copy if count == 1 => ("asset.copied", json!({ "assetCount": count, "destinationCategoryId": into })),
            Kind::Copy => ("asset.bulk_copied", json!({ "assetCount": count, "destinationCategoryId": into })),
            Kind::Delete if count == 1 => ("asset.deleted", json!({ "assetCount": count })),
            Kind::Delete => ("asset.bulk_deleted", json!({ "assetCount": count })),
            Kind::Rename => ("asset.renamed", json!({})),
        };
        for _ in 0..if batch.kind == Kind::Rename { count } else { 1 } {
            self.log_asset("info", "activity", event, "Asset activity completed.", batch.project, &context);
        }
    }

    /// Records how the steps `endings` names, of a batch that registers nothing,
    /// ended, the last step first.
    pub fn end_asset_steps(&self, id: &OperationId, endings: &[(u32, Ending)], why: Option<&str>) -> Result<(), PersistenceError> {
        if self.phase_record(id)?.is_none_or(|record| record.phase == Phase::Settled) {
            return Ok(());
        }
        // A file that is not at its private name either may still have to come
        // back there from where a later step took it.
        let mut later = self.conn.prepare(
            "SELECT 1 FROM native_operation_items AS item JOIN native_operation_items AS later
                 ON later.operation_id = item.operation_id AND later.source_path = item.path AND later.ordinal > item.ordinal AND later.pending = 1
             WHERE item.operation_id = ?1 AND item.ordinal = ?2 AND item.effect = 'move'",
        )?;
        // What a copy is recognized by is recorded nowhere but here. Without it
        // nobody could tell the copy that is still to be taken away, so it stays
        // in the place of `why`.
        let mut staged = self.conn.prepare(
            "SELECT stage_name, stage_length, detail FROM native_operation_items
             WHERE operation_id = ?1 AND ordinal = ?2 AND effect = 'copy' AND stage_name IS NOT NULL",
        )?;
        for (ordinal, ending) in endings {
            self.check_interrupted()?;
            let ended = match ending {
                Ending::Undone => outcome(ItemState::NotApplied, false, why),
                Ending::Lost => outcome(ItemState::Uncertain, later.exists(params![id.as_str(), ordinal])?, why),
                Ending::Astray => staged
                    .query_row(params![id.as_str(), ordinal], |row| {
                        Ok(ItemOutcome {
                            stage_name: row.get(0)?,
                            stage_length: row.get::<_, Option<i64>>(1)?.map(i64::unsigned_abs),
                            detail: row.get(2)?,
                            ..outcome(ItemState::Uncertain, true, None)
                        })
                    })
                    .optional()?
                    .unwrap_or_else(|| outcome(ItemState::Uncertain, true, why)),
            };
            self.record_item(id, *ordinal, &ended)?;
        }
        Ok(())
    }

    /// Ends operation `id` of a batch whose steps have all ended, unless a file
    /// of it is still astray, or `left` says that something else of it is still
    /// to be taken away: what it came to.
    pub fn end_asset_batch(&self, id: &OperationId, left: bool) -> Result<Option<&'static str>, PersistenceError> {
        let Some(phase) = self.phase_record(id)?.map(|record| record.phase) else { return Ok(Some(COMPENSATED)) };
        let (astray, lost, applied): (bool, bool, bool) = self.conn.query_row(
            "SELECT coalesce(max(pending), 0), coalesce(max(state = 'uncertain'), 0), coalesce(max(state = 'applied'), 0)
             FROM native_operation_items WHERE operation_id = ?1",
            [id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        let ended = match phase {
            // Its steps are recorded as taken only with its registration.
            Phase::Cleanup | Phase::Settled if applied => COMPLETED,
            _ if lost => KEPT,
            _ => COMPENSATED,
        };
        match phase {
            Phase::Settled => Ok(Some(ended)),
            _ if !astray && !left => {
                self.settle(id, phase, ended)?;
                self.acknowledge(id)?;
                Ok(Some(ended))
            }
            Phase::Executing => self.advance(id, phase, Phase::Attention).map(|()| None),
            _ => Ok(None),
        }
    }

    /// The next steps of the interrupted batch `id` to look at, beyond the last
    /// of the page before: those whose files are not known to be back, from the
    /// last; or, of a `registered` deletion, all of them from the first.
    pub fn unreturned_asset_files(&self, id: &OperationId, registered: bool, beyond: Option<u32>) -> Result<Vec<Unreturned>, PersistenceError> {
        let selected = if registered { "ordinal > ?2 ORDER BY ordinal" } else { "ordinal < ?2 AND pending = 1 ORDER BY ordinal DESC" };
        let beyond = match beyond {
            Some(ordinal) => i64::from(ordinal),
            None if registered => -1,
            None => i64::MAX,
        };
        let mut items = self.conn.prepare(&format!(
            "SELECT ordinal, effect, path, source_path, registration_context, CASE WHEN stage_name IS NOT NULL THEN detail END,
                    stage_name IS NOT NULL OR state <> 'planned'
             FROM native_operation_items WHERE operation_id = ?1 AND {selected} LIMIT ?3"
        ))?;
        let mut rows = items.query(params![id.as_str(), beyond, PAGE_ITEMS])?;
        let (mut page, mut bytes) = (Vec::new(), 0);
        while let Some(row) = rows.next()? {
            let text = |column| row.get_ref(column).and_then(|value| Ok(value.as_str_or_null()?));
            let (path, source) = (text(2)?.unwrap_or_default(), text(3)?.unwrap_or_default());
            bytes += path.len() + source.len();
            if bytes > PAGE_BYTES && !page.is_empty() {
                break;
            }
            let effect = text(1)?.and_then(Effect::parse);
            let file = match effect {
                Some(Effect::Copy) => text(5)?.and_then(|copy| Facts::from_record(&serde_json::from_str(copy).ok()?)),
                _ => text(4)?.and_then(|context| Facts::from_record(serde_json::from_str::<Value>(context).ok()?.get(CONTEXT)?.get("file")?)),
            };
            // Only a copy nothing was recorded of since it was planned never got
            // a name. Any other may be there, so it is not taken for undone.
            if file.is_none() && (effect != Some(Effect::Copy) || row.get(6)?) {
                return Err(PersistenceError::Conflict(format!("{} does not tell what a file of it is recognized by", id.as_str())));
            }
            let (from, to) = if effect == Some(Effect::Capture) { (path, source) } else { (source, path) };
            page.push(Unreturned { ordinal: row.get(0)?, from: from.to_owned(), to: to.to_owned(), file });
        }
        Ok(page)
    }

    /// Tells the log that an interrupted batch was resolved.
    pub fn log_batch_resolved(&self, batch: &Interruption, outcome: &str) {
        let (level, message) = match outcome {
            KEPT => ("warn", "Some files of an interrupted asset batch were not found under any of its names."),
            _ => ("info", "An interrupted asset batch was resolved."),
        };
        let context = json!({ "operation": batch.kind.name(), "outcome": outcome });
        self.log_asset(level, "diagnostic", "asset.interruption.resolved", message, batch.project, &context);
    }
}

/// What the batch `id` registered, if it did.
fn registered(conn: &Connection, id: &OperationId) -> Result<Option<Listed>, PersistenceError> {
    let reply: Option<String> = conn
        .query_row("SELECT reply FROM native_registration_receipts WHERE operation_id = ?1", [id.as_str()], |row| row.get(0))
        .optional()?;
    let unreadable = || PersistenceError::Conflict(format!("{} does not tell what it registered", id.as_str()));
    reply
        .map(|reply| {
            let reply: Value = serde_json::from_str(&reply).map_err(|_| unreadable())?;
            let count = reply.get("count").and_then(Value::as_u64).ok_or_else(unreadable)?;
            Ok(Listed { count, ids: reply.get("ids").and_then(Value::as_str).map(str::to_owned) })
        })
        .transpose()
}

impl Store {
    /// The bytes of the paths and names the assets of `asked` are recorded
    /// under.
    pub fn asset_batch_bytes(&self, asked: &AskedBatch) -> Result<u64, PersistenceError> {
        let mut measure =
            self.conn.prepare("SELECT octet_length(relative_path) + octet_length(filename) FROM assets WHERE id = ?1 AND project_id = ?2")?;
        let mut bytes = 0;
        for asset in &asked.assets {
            let found: Option<i64> = measure.query_row([*asset, asked.project], |row| row.get(0)).optional()?;
            bytes += found.unwrap_or_default().unsigned_abs();
        }
        Ok(bytes)
    }

    /// Decides the batch `asked`, changing nothing.
    pub fn plan_asset_batch(&self, asked: &AskedBatch) -> Result<Decided<PlannedBatch>, PersistenceError> {
        plan(&self.conn, asked)
    }

    /// Marks, in `codes`, the members of `batch` without a code that something
    /// recorded still acts on.
    pub fn mark_pending(&self, batch: &Batched, root_label: &str, codes: &mut [Option<&'static str>]) -> Result<(), PersistenceError> {
        protected(&self.conn, batch.project, root_label, |path| {
            batch.touched(path, |member| {
                codes[member as usize].get_or_insert(PATH_PENDING);
            });
        })
    }

    /// What the batch `id` registered, after a commit that may have taken
    /// effect; none where it did not.
    pub fn asset_batch_registered(&self, id: &OperationId) -> Result<Option<Listed>, PersistenceError> {
        registered(&self.conn, id)
    }
}

/// The code of a member whose file, or a directory above it, is unsafe.
pub const FILE_UNSAFE: &str = SOURCE_UNSAFE;

#[cfg(test)]
mod tests;
