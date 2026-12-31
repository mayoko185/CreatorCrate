//! The review of an Auto Rename: what name each file of a category is to have,
//! what is in the way of it, and the signature by which the review is applied.
//!
//! **One review, looked at twice.** To review a numbering and to apply one is
//! the same survey of the project ([`Survey`]): every file is looked at, those
//! that are there are numbered, and every directory they lie in is listed. The
//! review tells what it found and signs it ([`sign`]). An application surveys
//! again and goes on only where that gives the same signature, so whatever the
//! review showed is what is done.
//!
//! **What is signed** is what the records say of the names
//! ([`crate::persistence::assets::numbering`]), what each file on storage is
//! recognized by ([`Facts`]), and what was made of both. What the records say
//! of a file's size, time and animation is not: the application brings that up
//! to date whenever it shows a file that was changed outside of it, the images
//! of the review among them, and that changes no file. The key is the token of
//! the project's ownership, which is told to nobody: a review stays good over a
//! restart, and is worth nothing for another project or owner.
//!
//! **Names compared.** Two names are taken for one where they differ only in
//! case or in how Unicode composes them, since the storage may take them so.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit as _, Mac as _};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use super::storage::{self, Found};
use crate::authentication::lower_hex;
use crate::filesystem::read::EntryKind;
use crate::filesystem::workspace::ContainedRoot;
use crate::persistence::assets::batch::{Batched, FILE_UNSAFE, Kind, Member};
use crate::persistence::assets::numbering::{
    CATEGORY_DISABLED, CATEGORY_EMPTY, CATEGORY_INVALID, MISSING, Numbering, ORDER_INVALID, STALE_PLAN, UNSELECTED, Written, begins,
};
use crate::persistence::assets::{CONFLICT, DIRECTORY_UNSAFE, Facts, PATH_BYTES, PROJECT_ARCHIVED, PROJECT_NOT_FOUND, unusable, with_extension};
use crate::scan::walk::name_of;
use crate::text::nfc;

/// The operation that tells what the files of a category would be named.
pub(super) const REVIEW: &str = "plan_auto_rename";
/// The operation that gives them the names a review told.
pub(super) const APPLY: &str = "auto_rename";

const UNREADABLE: &str = "FILESYSTEM_INSPECTION_FAILED";
pub(super) const BLOCKED: &str = "PLAN_BLOCKED";
pub(super) const NOTHING: &str = "NO_CHANGES";

// Why a file cannot have a new name, as the application tells it.
const UNSUPPORTED: &str = "unsupported-source";
const INVALID_NAME: &str = "invalid-name";
const IN_RECORDS: &str = "database-conflict";
const ON_STORAGE: &str = "filesystem-conflict";
const IN_CASE: &str = "case-conflict";

// What has the new name of a file: exactly, or differing only in how it is
// written.
const RECORDED: u8 = 1;
const RECORDED_ALIKE: u8 = 1 << 1;
/// Another file of the numbering, which keeps its name.
const KEPT: u8 = 1 << 2;
const KEPT_ALIKE: u8 = 1 << 3;
const THERE: u8 = 1 << 4;
const THERE_ALIKE: u8 = 1 << 5;
/// The new name is the one the file has.
const STAYS: u8 = 1 << 6;
/// The file took a number.
const NUMBERED: u8 = 1 << 7;

/// What a refusal of the application of a review is told as. Where what was
/// reviewed is no longer so, that is all there is to tell: another review
/// shows what is there now.
pub(super) fn applied(code: &'static str) -> &'static str {
    const CHANGED: [&str; 12] = [
        PROJECT_NOT_FOUND, PROJECT_ARCHIVED, CATEGORY_INVALID, CATEGORY_DISABLED, CATEGORY_EMPTY, ORDER_INVALID, CONFLICT, DIRECTORY_UNSAFE,
        FILE_UNSAFE, super::SOURCE_MISSING, super::SOURCE_SYMLINK, super::SOURCE_NOT_REGULAR,
    ];
    let of_batch = Kind::Rename.codes();
    if CHANGED.contains(&code) || [of_batch.precheck, of_batch.duplicate].contains(&code) { STALE_PLAN } else { code }
}

/// What a text is compared by.
fn key(text: &str) -> String {
    nfc(text).to_lowercase()
}

fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

fn joined(directory: &str, name: &str) -> String {
    if directory.is_empty() { name.to_owned() } else { format!("{directory}/{name}") }
}

/// Whether no path within a project is written so.
fn absolute(path: &str) -> bool {
    path.starts_with(['/', '\\']) || matches!(path.as_bytes(), [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic())
}

/// The new name of a file, by its directory and what it is compared by.
struct Taken {
    /// Its place among the directories.
    directory: u32,
    key: String,
    member: u32,
}

struct Directory {
    key: String,
    path: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Files,
    Directories,
    Over,
}

/// The files of a category as they are looked at, one after another.
pub(super) struct Survey {
    project: i64,
    directory: String,
    owner: String,
    numbering: Numbering,
    members: Vec<Member>,
    /// Why a member gets no new name.
    codes: Vec<Option<&'static str>>,
    files: Vec<Facts>,
    marks: Vec<u8>,
    /// Those that got one: in the order of their directories and names.
    taken: Vec<Taken>,
    /// Every directory they lie in, once.
    directories: Vec<Directory>,
    /// The members in the order of their assets' ids, and of their paths.
    by_asset: Vec<u32>,
    by_path: Vec<u32>,
    width: usize,
    stage: Stage,
    at: usize,
}

/// What is told of a survey.
#[derive(Debug)]
pub(super) struct Told {
    /// One byte for each file: 0 where it is renamed, 1 where it keeps its
    /// name, otherwise a place among `legend` counted from 2; and the highest
    /// bit where the file took a number.
    places: Vec<u8>,
    legend: Vec<&'static str>,
    stem: String,
    width: usize,
    /// The signature of the review.
    review: String,
    /// What `places` stand for, told by one digest: whoever writes the names out
    /// knows by it that they are those that were signed.
    witness: String,
}

impl Told {
    pub(super) fn summary(&self) -> Value {
        json!({
            "places": base64::engine::general_purpose::STANDARD.encode(&self.places), "legend": self.legend,
            "stem": self.stem, "width": self.width, "review": self.review, "witness": self.witness,
        })
    }
}

impl Survey {
    pub(super) fn new(project: i64, (directory, owner): (String, String), members: Vec<Member>, codes: Vec<Option<&'static str>>, numbering: Numbering) -> Survey {
        let count = members.len();
        Survey {
            project,
            directory,
            owner,
            numbering,
            codes,
            files: vec![Facts::default(); count],
            marks: vec![0; count],
            taken: Vec::with_capacity(count),
            directories: Vec::new(),
            by_asset: Vec::new(),
            by_path: Vec::new(),
            members,
            width: 0,
            stage: Stage::Files,
            at: 0,
        }
    }

    /// Looks at the next file or directory; whether any is left.
    pub(super) fn go_on(&mut self, root: &ContainedRoot) -> Result<bool, &'static str> {
        match self.stage {
            Stage::Files if self.at < self.members.len() => {
                if self.codes[self.at].is_none() {
                    self.look(root)?;
                }
                self.at += 1;
            }
            Stage::Files => {
                self.name();
                (self.stage, self.at) = (Stage::Directories, 0);
            }
            Stage::Directories if self.at < self.directories.len() => {
                self.list(root).map_err(|()| UNREADABLE)?;
                self.at += 1;
            }
            Stage::Directories => self.stage = Stage::Over,
            Stage::Over => return Ok(false),
        }
        Ok(true)
    }

    fn look(&mut self, root: &ContainedRoot) -> Result<(), &'static str> {
        let path = &self.members[self.at].from;
        let found = if absolute(path) { Found::Unsafe } else { storage::look(root, path) };
        self.codes[self.at] = match found {
            Found::File(file) => {
                self.files[self.at] = file;
                let name = name_of(path);
                (unusable(name) || name.contains(char::is_control)).then_some(INVALID_NAME)
            }
            Found::Absent => Some(MISSING),
            Found::Directory | Found::Link | Found::Other | Found::Unsafe => Some(UNSUPPORTED),
            Found::Unknown => return Err(UNREADABLE),
        };
        Ok(())
    }

    /// Numbers the files, once it is known which of them are there. Of all of
    /// a category, one that cannot be renamed takes no number; a selected one
    /// keeps its place.
    fn name(&mut self) {
        let selecting = self.numbering.selecting;
        let numbered = |code: &Option<&str>| if selecting { *code != Some(UNSELECTED) } else { code.is_none() };
        let count = self.codes.iter().filter(|code| numbered(code)).count();
        self.width = count.to_string().len().max(2);
        let mut number = 0;
        let mut directories: Vec<Directory> = Vec::new();
        for index in 0..self.members.len() {
            if !numbered(&self.codes[index]) {
                continue;
            }
            let named = self.codes[index].is_none().then(|| self.named(index, number + 1)).flatten();
            if named.is_some() || selecting {
                number += 1;
                self.marks[index] |= NUMBERED;
            }
            let Some(name) = named else {
                self.codes[index].get_or_insert(INVALID_NAME);
                continue;
            };
            let (directory, current) = split(&self.members[index].from);
            let key_of = key(&name);
            if key_of == key(current) {
                self.marks[index] |= STAYS;
            }
            // Files of one directory mostly follow one another; [`Survey::sort`]
            // finds the rest.
            if directories.last().is_none_or(|last| last.path != directory) {
                directories.push(Directory { key: key(directory), path: directory.to_owned() });
            }
            self.taken.push(Taken { directory: directories.len() as u32 - 1, key: key_of, member: index as u32 });
            self.members[index].to = joined(directory, &name);
        }
        self.sort(directories);
    }

    /// The name of member `index` as the `number`th, if a file can have it.
    fn named(&self, index: usize, number: usize) -> Option<String> {
        let stem = self.numbering.stem.as_ref()?;
        let from = &self.members[index].from;
        let name = nfc(&with_extension(&format!("{stem}{number:0width$}", width = self.width), name_of(from))).into_owned();
        let bytes = from.len() - name_of(from).len() + name.len();
        (!unusable(&name) && !name.contains(char::is_control) && bytes <= PATH_BYTES).then_some(name)
    }

    /// Puts the names in the order they are looked for in, `directories` that
    /// are compared as one being one.
    fn sort(&mut self, directories: Vec<Directory>) {
        let mut order: Vec<u32> = (0..directories.len() as u32).collect();
        order.sort_by(|a, b| directories[*a as usize].key.cmp(&directories[*b as usize].key));
        let mut places = vec![0u32; directories.len()];
        let mut directories: Vec<Option<Directory>> = directories.into_iter().map(Some).collect();
        for old in order {
            let Some(directory) = directories[old as usize].take() else { continue };
            if self.directories.last().is_none_or(|last| last.key != directory.key) {
                self.directories.push(directory);
            }
            places[old as usize] = self.directories.len() as u32 - 1;
        }
        for taken in &mut self.taken {
            taken.directory = places[taken.directory as usize];
        }
        self.taken.sort_by(|a, b| (a.directory, &a.key).cmp(&(b.directory, &b.key)));
        let members = &self.members;
        self.by_asset = (0..members.len() as u32).collect();
        self.by_asset.sort_unstable_by_key(|member| members[*member as usize].asset);
        self.by_path = (0..members.len() as u32).collect();
        self.by_path.sort_unstable_by(|a, b| members[*a as usize].from.cmp(&members[*b as usize].from));
    }

    /// The member that is to have the name `name` of a directory compared by
    /// `directory`.
    fn takes(&self, directory: usize, name: &str) -> Option<usize> {
        let key = key(name);
        let found = self.taken.binary_search_by(|taken| (taken.directory as usize, taken.key.as_str()).cmp(&(directory, key.as_str()))).ok()?;
        Some(self.taken[found].member as usize)
    }

    /// Whether the file of `member` leaves its name.
    fn leaves(&self, member: usize) -> bool {
        self.codes[member].is_none() && self.marks[member] & STAYS == 0
    }

    fn mark(&mut self, member: usize, path: &str, exactly: u8, alike: u8) {
        self.marks[member] |= if self.members[member].to == path { exactly } else { alike };
    }

    /// Every directory that is compared as the one at `place`, as storage
    /// names it.
    fn alike(&self, root: &ContainedRoot, place: usize) -> Result<Vec<String>, ()> {
        let mut found = vec![String::new()];
        for component in self.directories[place].path.split('/').filter(|component| !component.is_empty()) {
            let wanted = key(component);
            let mut beneath = Vec::new();
            for parent in found {
                each_entry(root, &parent, |name, kind| {
                    if kind == EntryKind::Directory && key(name) == wanted {
                        beneath.push(joined(&parent, name));
                    }
                })?;
            }
            found = beneath;
        }
        // One that is gone was there when its files were looked at.
        if found.is_empty() { Err(()) } else { Ok(found) }
    }

    /// Lists the next directory for whatever has one of the new names.
    fn list(&mut self, root: &ContainedRoot) -> Result<(), ()> {
        let Some(stem) = self.numbering.stem.clone() else { return Ok(()) };
        for directory in self.alike(root, self.at)? {
            let mut there = Vec::new();
            each_entry(root, &directory, |name, _| {
                if begins(name, &stem)
                    && let Some(member) = self.takes(self.at, name)
                {
                    there.push((member, joined(&directory, name)));
                }
            })?;
            for (member, path) in there {
                let leaving = self.by_path.binary_search_by(|other| self.members[*other as usize].from.as_str().cmp(&path)).ok();
                let leaving = leaving.is_some_and(|at| self.leaves(self.by_path[at] as usize));
                if !leaving && self.members[member].from != path {
                    self.mark(member, &path, THERE, THERE_ALIKE);
                }
            }
        }
        Ok(())
    }

    /// Notes that `asset` is recorded at `path`.
    pub(super) fn recorded(&mut self, asset: i64, path: &str) {
        let (directory, name) = split(path);
        if self.numbering.stem.as_ref().is_none_or(|stem| !begins(name, stem)) {
            return;
        }
        let place = key(directory);
        let Ok(place) = self.directories.binary_search_by(|known| known.key.cmp(&place)) else { return };
        let Some(member) = self.takes(place, name) else { return };
        let found = self.by_asset.binary_search_by_key(&asset, |other| self.members[*other as usize].asset);
        match found.ok().map(|at| self.by_asset[at] as usize).filter(|other| self.codes[*other] != Some(UNSELECTED)) {
            Some(other) if other == member || self.leaves(other) => {}
            Some(_) => self.mark(member, path, KEPT, KEPT_ALIKE),
            None => self.mark(member, path, RECORDED, RECORDED_ALIKE),
        }
    }

    /// Tells of every file what is in its way, once everything is known.
    pub(super) fn end(&mut self) {
        for (code, marks) in self.codes.iter_mut().zip(&self.marks) {
            let has = |mark: u8| marks & mark != 0;
            if code.is_some() {
                continue;
            }
            *code = if has(RECORDED | RECORDED_ALIKE) {
                Some(if has(RECORDED) { IN_RECORDS } else { IN_CASE })
            } else if has(KEPT | KEPT_ALIKE) {
                Some(if has(KEPT) { IN_RECORDS } else { IN_CASE })
            } else if has(THERE | THERE_ALIKE) {
                Some(if has(THERE) { ON_STORAGE } else { IN_CASE })
            } else {
                None
            };
        }
    }

    /// How member `index` is told: its state, and the path it is told with.
    fn state(&self, index: usize) -> (&'static str, &str) {
        let member = &self.members[index];
        match self.codes[index] {
            Some(UNSELECTED) => ("unchanged", &member.from),
            Some(code) => (code, ""),
            None if self.marks[index] & STAYS != 0 => ("unchanged", &member.to),
            None => ("rename", &member.to),
        }
    }

    /// What keeps the review from being applied.
    pub(super) fn refusal(&self) -> Option<&'static str> {
        if self.codes.iter().flatten().any(|code| *code != UNSELECTED) {
            return Some(BLOCKED);
        }
        (!(0..self.members.len()).any(|member| self.leaves(member))).then_some(NOTHING)
    }

    /// Signs the survey for this database `generation`: what is told of it.
    pub(super) fn told(&self, generation: &str) -> Told {
        let mut written = Written::new("creatorcrate.auto-rename-review.v1");
        written.text(generation);
        written.bytes(&self.numbering.records);
        written.number(self.numbering.selecting.into());
        written.number(self.members.len() as i128);
        let mut witness = Sha256::new();
        let mut legend: Vec<&'static str> = Vec::new();
        let mut places = Vec::with_capacity(self.members.len());
        for (index, member) in self.members.iter().enumerate() {
            let (state, to) = self.state(index);
            let file = &self.files[index];
            written.number((self.codes[index] == Some(UNSELECTED)).into());
            written.text(state);
            written.text(to);
            for number in [file.device.into(), file.file.into(), file.size.into(), file.modified_ns] {
                written.number(number);
            }
            for text in [member.asset.to_string().as_str(), state, &member.from, to] {
                witness.update(text);
                witness.update([0]);
            }
            let place = match state {
                "rename" => 0,
                "unchanged" => 1,
                _ => {
                    let known = legend.iter().position(|known| *known == state);
                    2 + known.unwrap_or_else(|| {
                        legend.push(state);
                        legend.len() - 1
                    }) as u8
                }
            };
            places.push(place | self.marks[index] & NUMBERED);
        }
        // One that no name begins with is none to tell.
        let stem = self.numbering.stem.clone().filter(|stem| stem.len() <= crate::persistence::assets::NAME_BYTES).unwrap_or_default();
        let witness = lower_hex(&witness.finalize());
        Told { places, legend, stem, width: self.width, review: sign(&self.owner, &written.end()), witness: witness.to_string() }
    }

    /// The files whose names change, as a batch, and as they were looked at.
    pub(super) fn batch(self) -> (Batched, Vec<Facts>) {
        let leaving: Vec<bool> = (0..self.members.len()).map(|member| self.leaves(member)).collect();
        let (members, files) = self.members.into_iter().zip(self.files).zip(leaving).filter(|(_, leaves)| *leaves).map(|(found, _)| found).unzip();
        (Batched::numbered(self.project, (self.directory, self.owner), members, self.numbering), files)
    }
}

/// Hands `each` every entry of the directory `path`. One whose name is no text
/// has no name a file is to have.
fn each_entry(root: &ContainedRoot, path: &str, mut each: impl FnMut(&str, EntryKind)) -> Result<(), ()> {
    let opened = if path.is_empty() { root.open_same() } else { root.open_listed_directory(path) };
    let directory = opened.map_err(|_| ())?;
    for entry in directory.entries().map_err(|_| ())? {
        let entry = entry.map_err(|_| ())?;
        if let Some(name) = entry.name().to_str() {
            each(name, entry.kind());
        }
    }
    Ok(())
}

/// Signs what `digest` stands for with the ownership token `owner`.
fn sign(owner: &str, digest: &[u8; 32]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(owner.as_bytes()).expect("HMAC takes a key of any length");
    mac.update(digest);
    URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
}

/// Whether `reviewed` is the signature `told` has, compared in constant time.
pub(super) fn same(told: &Told, reviewed: &str) -> bool {
    let (told, reviewed) = (told.review.as_bytes(), reviewed.as_bytes());
    told.len() == reviewed.len() && told.iter().zip(reviewed).fold(0, |differs, (a, b)| differs | (a ^ b)) == 0
}

#[cfg(test)]
mod tests;
