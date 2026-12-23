//! The outgoing implementation's authentication files: sized before their
//! contents are read, read through one bounded buffer by the exclusive
//! conversion's pre-examination ([`super::scan`]), examined in full only
//! under the conversion's reservation, and re-verified by identity and
//! content before retirement.
//!
//! The records are read as the outgoing implementation reads them
//! (`JSON.parse` of the whole file) and accepted only as it accepts them
//! (`src/auth/auth-state.js` and `src/auth/credential-provider.js` of the
//! `outgoing` historical reference,
//! `tests/native-qualification/historical-reference.mjs`), whatever their
//! size: the bounded inspection of standing classification is not a limit
//! here (NAA-WP4-R4). Identity-bearing values are kept exactly as stored.

use std::fs::File;
use std::io::Read as _;
use std::os::fd::{AsFd, OwnedFd};

use rustix::fs::{Mode, OFlags, Stat};
use rustix::io::Errno;
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use super::super::credentials::{self, Inspected};
use super::super::layout::{self, FileId, LEGACY};
use super::{ConversionError, LegacyFile, SourceDefect};

pub(super) const ENABLEMENT: &str = LEGACY[0];
pub(super) const CREDENTIAL: &str = LEGACY[1];

/// One legacy file, opened without following a link and accepted as a safe
/// regular file, with what it was when opened.
pub(super) struct Opened {
    file: File,
    stat: Stat,
}

impl Opened {
    pub(super) fn size(&self) -> u64 {
        u64::try_from(self.stat.st_size).unwrap_or(u64::MAX)
    }

    /// Reads the file from its start through `buffer`, exactly the size it
    /// had when opened, handing each part to `each` until it returns
    /// `false` (`Ok(false)`). Positioned reads leave the file's offset where
    /// it was, so the full examination still reads it from its start. A file
    /// that ended early is refused as changed.
    pub(super) fn stream(&self, which: LegacyFile, buffer: &mut [u8], mut each: impl FnMut(&[u8]) -> bool) -> Result<bool, ConversionError> {
        use std::os::unix::fs::FileExt as _;
        let size = self.size();
        let mut offset = 0u64;
        while offset < size {
            let wanted = usize::try_from(size - offset).map_or(buffer.len(), |left| left.min(buffer.len()));
            let read = match self.file.read_at(&mut buffer[..wanted], offset) {
                Ok(0) => return Err(ConversionError::Source(SourceDefect::Changed(which.into()))),
                Ok(read) => read,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    return Err(ConversionError::Source(SourceDefect::Access(which, Errno::from_io_error(&error).unwrap_or(Errno::IO))));
                }
            };
            offset += read as u64;
            if !each(&buffer[..read]) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// Both legacy files, sized and not yet read.
pub(super) struct Sized {
    pub(super) enablement: Opened,
    pub(super) credential: Option<Opened>,
}

impl Sized {
    /// E and K: the files' bytes (K is zero without a credential file).
    pub(super) fn sizes(&self) -> (u64, u64) {
        (self.enablement.size(), self.credential.as_ref().map_or(0, Opened::size))
    }
}

/// Opens `name` in `dir`: the entry is examined before it is opened, so no
/// device, FIFO or socket is opened, and the opened object must be the one
/// examined. `None` when nothing has the name.
pub(super) fn open_in(dir: impl AsFd, name: &str, which: LegacyFile) -> Result<Option<Opened>, ConversionError> {
    let refused = ConversionError::Source(SourceDefect::Unsafe(which));
    let access = |errno| ConversionError::Source(SourceDefect::Access(which, errno));
    let dir = dir.as_fd();
    let Some(found) = layout::lookup(dir, name, super::super::Object::Legacy).map_err(ConversionError::Storage)? else {
        return Ok(None);
    };
    if !layout::legacy_safe(&found) {
        return Err(refused);
    }
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
    let fd: OwnedFd = match rustix::fs::openat(dir, name, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::LOOP) => return Err(refused),
        Err(errno) => return Err(access(errno)),
    };
    let stat = rustix::fs::fstat(&fd).map_err(access)?;
    if !layout::legacy_safe(&stat) || FileId::of(&stat) != FileId::of(&found) {
        return Err(refused);
    }
    Ok(Some(Opened { file: File::from(fd), stat }))
}

/// Opens both legacy files for sizing. The enablement record must exist.
pub(super) fn open(root: &OwnedFd) -> Result<Sized, ConversionError> {
    let enablement = open_in(root, ENABLEMENT, LegacyFile::Enablement)?
        .ok_or(ConversionError::Source(SourceDefect::Unsafe(LegacyFile::Enablement)))?;
    let credential = open_in(root, CREDENTIAL, LegacyFile::Credential)?;
    Ok(Sized { enablement, credential })
}

/// What identifies one legacy file and its content: the object, its size,
/// permissions, owner and modification time (which a rename keeps), and the
/// SHA-256 of its bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SourceFile {
    pub(super) device: u64,
    pub(super) inode: u64,
    pub(super) size: u64,
    pub(super) mode: u32,
    pub(super) owner: u32,
    pub(super) modified: (i64, i64),
    pub(super) sha256: [u8; 32],
}

impl SourceFile {
    fn of(stat: &Stat, sha256: [u8; 32]) -> SourceFile {
        let (device, inode) = FileId::of(stat).parts();
        SourceFile {
            device,
            inode,
            size: u64::try_from(stat.st_size).unwrap_or(u64::MAX),
            mode: stat.st_mode & 0o7777,
            owner: stat.st_uid,
            modified: (stat.st_mtime as i64, stat.st_mtime_nsec as i64),
            sha256,
        }
    }
}

/// Reads the whole opened file, exactly the size it had when opened: a file
/// that changed size since is refused as changed. The buffer is cleared when
/// dropped.
fn read(opened: &mut Opened, which: LegacyFile) -> Result<(Zeroizing<Vec<u8>>, SourceFile), ConversionError> {
    let size = opened.size();
    let capacity = usize::try_from(size).map_err(|_| ConversionError::Source(SourceDefect::Changed(which.into())))?;
    let mut bytes = Zeroizing::new(Vec::with_capacity(capacity));
    (&mut opened.file)
        .take(size.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| ConversionError::Source(SourceDefect::Access(which, Errno::from_io_error(&error).unwrap_or(Errno::IO))))?;
    if bytes.len() as u64 != size {
        return Err(ConversionError::Source(SourceDefect::Changed(which.into())));
    }
    let sha256: [u8; 32] = Sha256::digest(bytes.as_slice()).into();
    Ok((bytes, SourceFile::of(&opened.stat, sha256)))
}

/// The examined outgoing authority, in its stored representations.
pub(super) struct LegacyAuthority {
    pub(super) enabled: bool,
    pub(super) session_secret: Option<Zeroizing<String>>,
    pub(super) csrf_pepper: Zeroizing<String>,
    /// The enabled authority's operator and encoded credential. A disabled
    /// installation's inert credential file is retired, never imported.
    pub(super) operator: Option<(String, Zeroizing<String>)>,
}

pub(super) struct Examined {
    pub(super) authority: LegacyAuthority,
    pub(super) enablement: SourceFile,
    pub(super) credential: Option<SourceFile>,
}

fn object(bytes: &[u8], which: LegacyFile) -> Result<serde_json::Map<String, serde_json::Value>, ConversionError> {
    match serde_json::from_slice::<serde_json::Value>(bytes) {
        Ok(serde_json::Value::Object(map)) => Ok(map),
        _ => Err(ConversionError::Source(SourceDefect::Malformed(which))),
    }
}

fn text(map: &serde_json::Map<String, serde_json::Value>, key: &str) -> Option<Zeroizing<String>> {
    map.get(key).and_then(serde_json::Value::as_str).map(|value| Zeroizing::new(value.to_owned()))
}

/// Reads and validates both files under the caller's reservation. An
/// enabled authority needs its credential, and a credential this
/// implementation can verify (`Usable` and derivable): anything else stops
/// conversion, nothing replaced or disabled.
pub(super) fn examine(mut sized: Sized) -> Result<Examined, ConversionError> {
    let (bytes, enablement) = read(&mut sized.enablement, LegacyFile::Enablement)?;
    let (enabled, session_secret, csrf_pepper) = {
        let record = object(&bytes, LegacyFile::Enablement)?;
        if !layout::enablement_valid(&record) {
            return Err(ConversionError::Source(SourceDefect::Malformed(LegacyFile::Enablement)));
        }
        let enabled = record.get("enabled") == Some(&serde_json::Value::Bool(true));
        let pepper = text(&record, "csrfPepper").expect("validated");
        (enabled, if enabled { text(&record, "sessionSecret") } else { None }, pepper)
    };
    drop(bytes);
    let (operator, credential) = match sized.credential.as_mut() {
        Some(opened) => {
            let (bytes, file) = read(opened, LegacyFile::Credential)?;
            let record = object(&bytes, LegacyFile::Credential)?;
            if !layout::credential_valid(&record) {
                return Err(ConversionError::Source(SourceDefect::Malformed(LegacyFile::Credential)));
            }
            let operator = if enabled {
                let username = record.get("username").and_then(serde_json::Value::as_str).expect("validated").to_owned();
                let hash = text(&record, "passwordHash").expect("validated");
                Some((username, hash))
            } else {
                None
            };
            (operator, Some(file))
        }
        None => (None, None),
    };
    if enabled {
        let Some((_, hash)) = operator.as_ref() else {
            return Err(ConversionError::Source(SourceDefect::MissingCredential));
        };
        if !matches!(credentials::inspect(hash), Inspected::Usable { .. }) {
            return Err(ConversionError::Source(SourceDefect::UnsupportedCredential));
        }
    }
    Ok(Examined {
        authority: LegacyAuthority { enabled, session_secret, csrf_pepper, operator },
        enablement,
        credential,
    })
}

/// Confirms that `name` in `dir` is still exactly `expected`: the same
/// object, size, permissions, owner, modification time and bytes. A
/// retired file is confirmed this way after its rename, which keeps all of
/// them. `Ok(false)` when nothing has the name.
pub(super) fn confirm(dir: impl AsFd, name: &str, which: LegacyFile, expected: &SourceFile) -> Result<bool, ConversionError> {
    let Some(mut opened) = open_in(dir, name, which)? else {
        return Ok(false);
    };
    if opened.size() != expected.size {
        return Err(ConversionError::Source(SourceDefect::Changed(which.into())));
    }
    let (_, found) = read(&mut opened, which)?;
    if found != *expected {
        return Err(ConversionError::Source(SourceDefect::Changed(which.into())));
    }
    Ok(true)
}

/// The size of `name` in `dir` without reading it, for sizing recovery.
pub(super) fn size_of(dir: impl AsFd, name: &str, which: LegacyFile) -> Result<Option<u64>, ConversionError> {
    Ok(open_in(dir, name, which)?.map(|opened| opened.size()))
}
