//! The pepper recovery export (NAA-WP7-A-RESUME-01): the primitive, the key
//! and export formats, sealing and opening with every refusal class, the
//! version-2 lifecycle evidence, exclusive publication and its interrupted
//! and uncertain dispositions, and the export itself over real
//! installations, its resources measured; the stored pepper's agreement with
//! its version-2 binding at the shared authority validation, and the
//! structural decoding bound (NAA-WP7-A-C1).

use std::fs;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use hmac::Mac as _;

use super::export::{self, Disposition, EvidenceOutcome, Failure, Report, Request};
use super::publish::fault::{self as publication, Fault};
use super::publish::{Destination, Material, Mismatch, Refused, Unpublished, Unsafe};
use super::*;
use crate::authentication::evidence::{Damage, Evidence, Origin, Record};
use crate::authentication::layout::{DATABASE, DIRECTORY, EVIDENCE};
use crate::authentication::{
    AuthError, Fence, InitialAuthority, Installation, ManagedPath, ManagedRole, ProvisioningAuthority, Standing,
};
use crate::filesystem::workspace::tests::Scratch;
use crate::installation_ownership::{InstallationOwnership, OwnershipError};

const PEPPER: &str = "0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0";
const OTHER_PEPPER: &str = "aa1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0";
const SECRET: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90";
const USERNAME: &str = "operator.one";
const HASH: &str = "scrypt$16384$8$1$c2FsdHNhbHRzYWx0c2FsdA==$ZGVyaXZlZGtleWRlcml2ZWRrZXk=";

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn identity(text: &str) -> Identity {
    Identity::parse(text).unwrap()
}

fn installation_a() -> Identity {
    identity("0123456789abcdef0123456789abcdef")
}

fn installation_b() -> Identity {
    identity("fedcba9876543210fedcba9876543210")
}

fn trusted(pepper: &str, installation: Identity) -> Trusted {
    Trusted { installation, binding: Binding::compute(pepper, installation).unwrap() }
}

fn sealed(pepper: &str, installation: Identity) -> (Export, RecoveryKey) {
    let key = RecoveryKey::generate().unwrap();
    (seal(pepper, installation, &key).unwrap(), key)
}

// ---------------------------------------------------------------------------
// A. The primitive, the formats, sealing and opening.

/// The dependency is the standard construction: RFC 8439 section 2.8.2.
#[test]
fn the_primitive_is_rfc8439_chacha20_poly1305() {
    let key: [u8; 32] = std::array::from_fn(|i| 0x80 + i as u8);
    let nonce = [0x07, 0, 0, 0, 0x40, 0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47];
    let aad = [0x50, 0x51, 0x52, 0x53, 0xc0, 0xc1, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7];
    let mut text =
        *b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";
    let tag = ChaCha20Poly1305::new(&key.into())
        .encrypt_inout_detached(&nonce.into(), &aad, (&mut text[..]).into())
        .unwrap();
    assert_eq!(
        hex(&text),
        "d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d63dbea45e8ca9671282fafb69da92728b1a71de0a9e060b2905d6a5b67ecd3b3692ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc3ff4def08e4b7a9de576d26586cec64b6116"
    );
    assert_eq!(hex(&tag), "1ae10b594f09e26a7e902ecbd0600691");
}

/// The key file is exactly `creatorcrate-recovery-key-v1:`, 64 lowercase
/// hex digits and a line feed; nothing else decodes.
#[test]
fn the_recovery_key_file_is_exact() {
    let key = RecoveryKey::generate().unwrap();
    let file = key.file();
    assert_eq!(file.len(), 94);
    assert!(file.starts_with(b"creatorcrate-recovery-key-v1:") && file[93] == b'\n');
    let text = std::str::from_utf8(&file[29..93]).unwrap();
    assert!(text.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
    assert_eq!(RecoveryKey::from_file(file.as_slice()).unwrap().file().as_slice(), file.as_slice());
    assert_eq!(format!("{key:?}"), "RecoveryKey(..)");
    let line = std::str::from_utf8(file.as_slice()).unwrap();
    let malformed = [
        String::new(),
        line.trim_end().to_owned(),
        line.replace('\n', "\r\n"),
        format!("{line}\n"),
        format!(" {line}"),
        line.to_uppercase(),
        line.replace("creatorcrate-recovery-key-v1:", "creatorcrate-recovery-key-v2:"),
        line.replace("creatorcrate-recovery-key-v1:", ""),
        format!("{}\n", &line[..92]),
        format!("{}g\n", &line[..92]),
        format!("{PEPPER}\n"),
    ];
    for bytes in malformed {
        assert!(RecoveryKey::from_file(bytes.as_bytes()).is_none(), "{bytes:?}");
    }
}

/// Sealing keeps the exact stored pepper text; the export and its
/// associated data have their documented sizes and form.
#[test]
fn sealing_and_opening_preserve_the_exact_pepper() {
    let (export, key) = sealed(PEPPER, installation_a());
    let encoded = export.encode();
    assert_eq!((encoded.len(), export.header().len()), (EXPORT_BYTES, HEADER_BYTES));
    let prefix = format!(
        "{{\"format\":\"creatorcrate-pepper-recovery\",\"version\":1,\"installation\":\"{}\",\"binding\":\"{}\",\"salt\":\"",
        installation_a().hex(),
        Binding::compute(PEPPER, installation_a()).unwrap().hex()
    );
    assert!(encoded.starts_with(&prefix) && encoded.ends_with("\"}\n"), "{encoded}");
    assert_eq!(format!("{}}}", &encoded[..encoded.find(",\"sealed\"").unwrap()]), export.header());
    assert_eq!(Export::decode(encoded.as_bytes()), Ok(export.clone()));
    assert!(!encoded.contains(PEPPER), "the pepper is never in clear");
    let recovered = open(encoded.as_bytes(), key.file().as_slice(), &trusted(PEPPER, installation_a())).unwrap();
    assert_eq!(recovered.as_str(), PEPPER);
    assert!(recovered.matches(PEPPER) && !recovered.matches(OTHER_PEPPER));
    assert_eq!(format!("{recovered:?}"), "RecoveredPepper(..)");
    assert_eq!(seal("0F1E", installation_a(), &key), Err(SealError::Pepper));
    assert_eq!(seal(&PEPPER.to_uppercase(), installation_a(), &key), Err(SealError::Pepper));
}

/// Each export has its own key, salt and nonce; every one stays valid, and
/// none opens with another's key.
#[test]
fn every_export_is_independent_and_each_stays_valid() {
    let exports: Vec<(Export, RecoveryKey)> = (0..4).map(|_| sealed(PEPPER, installation_a())).collect();
    let trusted = trusted(PEPPER, installation_a());
    for (i, (a, key_a)) in exports.iter().enumerate() {
        assert_eq!(open(a.encode().as_bytes(), key_a.file().as_slice(), &trusted).unwrap().as_str(), PEPPER);
        for (b, key_b) in &exports[i + 1..] {
            assert_ne!(key_a.file().as_slice(), key_b.file().as_slice());
            assert_ne!((a.salt, a.nonce), (b.salt, b.nonce));
            assert_ne!(a.sealed, b.sealed);
            assert_eq!(a.binding, b.binding, "one pepper, one binding");
            assert_eq!(open(a.encode().as_bytes(), key_b.file().as_slice(), &trusted).err(), Some(Refusal::Authentication));
        }
    }
}

/// A wrong key, a modified ciphertext or tag and modified authenticated
/// metadata are one authentication refusal.
#[test]
fn wrong_keys_and_modified_exports_are_one_authentication_refusal() {
    let (export, key) = sealed(PEPPER, installation_a());
    let trusted = trusted(PEPPER, installation_a());
    let wrong = RecoveryKey::generate().unwrap();
    let authentic = |export: &Export, key: &RecoveryKey| open(export.encode().as_bytes(), key.file().as_slice(), &trusted);
    assert_eq!(authentic(&export, &wrong).err(), Some(Refusal::Authentication));
    for index in [0, 31, 63, 64, 79] {
        let mut modified = export.clone();
        modified.sealed[index] ^= 0x01;
        assert_eq!(authentic(&modified, &key).err(), Some(Refusal::Authentication), "sealed byte {index}");
    }
    let mut salt = export.clone();
    salt.salt[0] ^= 0x80;
    let mut nonce = export.clone();
    nonce.nonce[11] ^= 0x01;
    for modified in [salt, nonce] {
        assert_eq!(authentic(&modified, &key).err(), Some(Refusal::Authentication));
    }
    // The binding is authenticated too: one the trusted evidence would
    // accept, substituted into the header, no longer decrypts.
    let mut rebound = export.clone();
    rebound.binding = Binding::compute(OTHER_PEPPER, installation_a()).unwrap();
    let substituted = Trusted { installation: installation_a(), binding: rebound.binding };
    assert_eq!(
        open(rebound.encode().as_bytes(), key.file().as_slice(), &substituted).err(),
        Some(Refusal::Authentication)
    );
}

/// Anything but the exact canonical record is malformed.
#[test]
fn malformed_exports_are_refused() {
    let (export, key) = sealed(PEPPER, installation_a());
    let valid = export.encode();
    let trusted = trusted(PEPPER, installation_a());
    let field = |name: &str| {
        let start = valid.find(&format!("\"{name}\":")).unwrap();
        let end = valid[start..].find(',').map_or(valid.len() - 2, |end| start + end);
        valid[start..end].to_owned()
    };
    let sealed_field = field("sealed");
    let malformed = [
        String::new(),
        "not json".to_owned(),
        "[]".to_owned(),
        "{}\n".to_owned(),
        valid.trim_end().to_owned(),
        valid.replace('\n', "\r\n"),
        format!("{valid}\n"),
        valid.replacen(':', ": ", 1),
        valid.replace("\"}\n", &format!("\",{sealed_field}}}\n")),
        valid.replace("\"}\n", "\",\"secret\":\"x\"}\n"),
        valid.replace(&format!(",{}", field("nonce")), ""),
        valid.replace(&format!(",{}", field("salt")), "").replace("\"sealed\"", &format!("{},\"sealed\"", field("salt"))),
        valid.replace(&installation_a().hex(), &installation_a().hex().to_uppercase()),
        valid.replace(&hex(&export.nonce), &hex(&export.nonce)[..22]),
        valid.replace("\"version\":1", "\"version\":\"1\""),
        valid.replace("\"version\":1", "\"version\":1.0"),
        valid.replace("\"version\":1", "\"version\":-1"),
        valid.replace("creatorcrate-pepper-recovery", "creatorcrate-pepper-backup"),
        valid.replace(&field("binding"), "\"binding\":null"),
        format!("{}{}", valid.trim_end(), " ".repeat(1100)),
    ];
    for bytes in malformed {
        assert_eq!(Export::decode(bytes.as_bytes()), Err(Refusal::Malformed), "{bytes:?}");
        assert_eq!(open(bytes.as_bytes(), key.file().as_slice(), &trusted).err(), Some(Refusal::Malformed));
    }
    assert_eq!(open(valid.as_bytes(), b"", &trusted).err(), Some(Refusal::MalformedKey));
}

/// A later or earlier integer version is unsupported, whatever else the
/// record holds.
#[test]
fn unsupported_export_versions_are_refused() {
    let (export, key) = sealed(PEPPER, installation_a());
    let valid = export.encode();
    for version in ["0", "2", "99"] {
        let later = valid.replace("\"version\":1", &format!("\"version\":{version}"));
        assert_eq!(Export::decode(later.as_bytes()), Err(Refusal::Unsupported));
        assert_eq!(open(later.as_bytes(), key.file().as_slice(), &trusted(PEPPER, installation_a())).err(), Some(Refusal::Unsupported));
    }
    let different = "{\"format\":\"creatorcrate-pepper-recovery\",\"version\":2,\"cipher\":\"other\"}\n";
    assert_eq!(Export::decode(different.as_bytes()), Err(Refusal::Unsupported));
}

/// Material of another installation, of another pepper, or claiming the
/// current binding without its pepper never opens.
#[test]
fn foreign_and_differently_bound_exports_are_refused() {
    let (export, key) = sealed(PEPPER, installation_a());
    let file = export.encode();
    assert_eq!(open(file.as_bytes(), key.file().as_slice(), &trusted(PEPPER, installation_b())).err(), Some(Refusal::Foreign));
    assert_eq!(
        open(file.as_bytes(), key.file().as_slice(), &trusted(OTHER_PEPPER, installation_a())).err(),
        Some(Refusal::IncorrectBinding)
    );
    // An export of another pepper of this installation.
    let (other, other_key) = sealed(OTHER_PEPPER, installation_a());
    assert_eq!(
        open(other.encode().as_bytes(), other_key.file().as_slice(), &trusted(PEPPER, installation_a())).err(),
        Some(Refusal::IncorrectBinding)
    );
    // A forged export: another pepper sealed authentically under its own key
    // but labelled with the current binding.
    let current = trusted(PEPPER, installation_a());
    let forger = RecoveryKey::generate().unwrap();
    let mut forged = Export { installation: installation_a(), binding: current.binding, salt: [3; 32], nonce: [4; 12], sealed: [0; 80] };
    let mut buffer = [0u8; 80];
    buffer[..64].copy_from_slice(OTHER_PEPPER.as_bytes());
    let header = forged.header();
    let tag = forger.cipher(&forged.salt).encrypt_inout_detached(&forged.nonce.into(), header.as_bytes(), (&mut buffer[..64]).into()).unwrap();
    buffer[64..].copy_from_slice(&tag);
    forged.sealed = buffer;
    assert_eq!(open(forged.encode().as_bytes(), forger.file().as_slice(), &current).err(), Some(Refusal::IncorrectBinding));
    // An authentic plaintext that is not a stored pepper.
    let mut buffer = [0u8; 80];
    buffer[..64].copy_from_slice(&[b'G'; 64]);
    let tag = forger.cipher(&forged.salt).encrypt_inout_detached(&forged.nonce.into(), header.as_bytes(), (&mut buffer[..64]).into()).unwrap();
    buffer[64..].copy_from_slice(&tag);
    forged.sealed = buffer;
    assert_eq!(open(forged.encode().as_bytes(), forger.file().as_slice(), &current).err(), Some(Refusal::Malformed));
}

/// The binding is exactly the documented HMAC; it separates peppers and
/// installations and needs nothing but the two.
#[test]
fn the_pepper_binding_is_the_documented_hmac() {
    let decoded: Vec<u8> = (0..32).map(|i| u8::from_str_radix(&PEPPER[2 * i..2 * i + 2], 16).unwrap()).collect();
    let mut mac = <hmac::Hmac<sha2::Sha256> as hmac::KeyInit>::new_from_slice(&decoded).unwrap();
    mac.update(b"creatorcrate-pepper-binding-v1");
    mac.update(&[0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef]);
    let expected = hex(&mac.finalize().into_bytes());
    let binding = Binding::compute(PEPPER, installation_a()).unwrap();
    assert_eq!(binding.hex(), expected);
    assert_eq!(Binding::parse(&expected), Some(binding));
    assert!(binding.matches(&Binding::parse(&expected).unwrap()));
    assert_ne!(Binding::compute(PEPPER, installation_b()), Some(binding));
    assert_ne!(Binding::compute(OTHER_PEPPER, installation_a()), Some(binding));
    assert_eq!(Binding::compute(&PEPPER.to_uppercase(), installation_a()), None);
}

// ---------------------------------------------------------------------------
// B. Lifecycle evidence version 2.

/// Version 2 adds the binding as every standing's final field and decodes
/// as strictly as version 1; version 1 never carries it.
#[test]
fn version_two_evidence_decodes_strictly() {
    let (a, b, c) = (installation_a(), installation_b(), identity("00000000000000000000000000000001"));
    let binding = Binding::compute(PEPPER, a).unwrap();
    for evidence in [
        Evidence::Preparing { installation: a, store: b, origin: Origin::Provisioning },
        Evidence::Active { installation: a, store: b },
        Evidence::Reconstructing { installation: a, former: b, store: c },
    ] {
        let record = Record { evidence: evidence.clone(), binding: Some(binding) };
        let text = record.encode();
        assert!(text.contains("\"version\":2,") && text.ends_with(&format!(",\"pepper_binding\":\"{}\"}}\n", binding.hex())));
        assert_eq!(Record::decode(text.as_bytes()), Ok(record.clone()));
        assert_eq!(Evidence::decode(text.as_bytes()), Ok(evidence.clone()));
        let unbound = Record { evidence, binding: None }.encode();
        assert_eq!(Record::decode(unbound.as_bytes()).unwrap().binding, None);
        for bytes in [
            text.replace("\"version\":2", "\"version\":1"),
            unbound.replace("\"version\":1", "\"version\":2"),
            text.replace(&binding.hex(), &binding.hex().to_uppercase()),
            text.replace(&binding.hex(), &binding.hex()[..62]),
            text.replace("\"pepper_binding\"", "\"binding\""),
            text.replace("}\n", &format!(",\"pepper_binding\":\"{}\"}}\n", binding.hex())),
        ] {
            assert_eq!(Record::decode(bytes.as_bytes()), Err(Damage::Malformed), "{bytes}");
        }
        assert_eq!(Record::decode(text.replace("\"version\":2", "\"version\":3").as_bytes()), Err(Damage::Unsupported));
    }
    // The binding's place is fixed: last.
    let active = Record { evidence: Evidence::Active { installation: a, store: b }, binding: Some(binding) }.encode();
    let moved = active
        .replace(&format!(",\"pepper_binding\":\"{}\"", binding.hex()), "")
        .replace(",\"installation\"", &format!(",\"pepper_binding\":\"{}\",\"installation\"", binding.hex()));
    assert_eq!(Record::decode(moved.as_bytes()), Err(Damage::Malformed));
}

struct Site {
    _scratch: Scratch,
    root: PathBuf,
    /// A directory outside the installation for recovery files.
    out: PathBuf,
}

fn site() -> Site {
    let scratch = Scratch::new();
    let root = scratch.path.join("app");
    let out = scratch.path.join("media");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&out).unwrap();
    Site { _scratch: scratch, root, out }
}

/// Establishes ownership, waiting out the bounded window in which a process
/// another test creates still holds a released descriptor (NAA-OWN-01-R05).
fn establish(root: &Path) -> Result<Installation, AuthError> {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match Installation::establish(root, &[]) {
            Err(AuthError::Ownership(OwnershipError::Contended)) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            other => return other,
        }
    }
}

fn initial(enabled: bool, pepper: &str) -> InitialAuthority {
    InitialAuthority {
        enabled,
        operator_username: Some(USERNAME.to_owned()),
        password_hash: Some(HASH.to_owned()),
        session_secret: enabled.then(|| SECRET.to_owned()),
        csrf_pepper: pepper.to_owned(),
    }
}

impl Site {
    fn provisioned(&self, enabled: bool) -> Identity {
        let installation = establish(&self.root).unwrap();
        let provisioned = installation.provision(ProvisioningAuthority::affirmed(), initial(enabled, PEPPER)).unwrap();
        assert!(installation.release().is_ok());
        provisioned.installation
    }

    fn export_to(&self, export: &str, key: &str, configured: &[ManagedPath]) -> Report {
        let installation = establish(&self.root).unwrap();
        let report = export::export(&installation, Request { export: &self.out.join(export), key: &self.out.join(key), configured });
        assert!(installation.release().is_ok(), "settled and released after {report:?}");
        report
    }

    fn export(&self, export: &str, key: &str) -> Report {
        self.export_to(export, key, &[])
    }

    fn evidence(&self) -> Record {
        Record::decode(&fs::read(self.root.join(EVIDENCE)).unwrap()).unwrap()
    }

    /// The authentication database's whole contents and the evidence's
    /// bytes and inode.
    fn authority(&self) -> (Vec<u8>, Vec<u8>, u64) {
        let evidence = self.root.join(EVIDENCE);
        (fs::read(self.root.join(DIRECTORY).join(DATABASE)).unwrap(), fs::read(&evidence).unwrap(), fs::metadata(&evidence).unwrap().ino())
    }

    fn opens(&self, export: &str, key: &str) -> Result<RecoveredPepper, Refusal> {
        let record = self.evidence();
        let trusted = Trusted { installation: record.evidence.installation(), binding: record.binding.unwrap() };
        open(&fs::read(self.out.join(export)).unwrap(), &fs::read(self.out.join(key)).unwrap(), &trusted)
    }
}

/// Every authorized transition carries a published binding; the binding
/// transition only turns version-1 active evidence into version 2.
#[test]
fn evidence_transitions_keep_a_published_binding() {
    let site = site();
    let root = rustix::fs::open(&site.root, rustix::fs::OFlags::RDONLY | rustix::fs::OFlags::DIRECTORY, rustix::fs::Mode::empty()).unwrap();
    let (a, b) = (installation_a(), installation_b());
    let binding = Binding::compute(PEPPER, a).unwrap();
    let preparing = Evidence::Preparing { installation: a, store: b, origin: Origin::Conversion };
    let active = Evidence::Active { installation: a, store: b };
    let write = |record: &Record| {
        fs::write(site.root.join(EVIDENCE), record.encode()).unwrap();
        fs::set_permissions(site.root.join(EVIDENCE), fs::Permissions::from_mode(0o600)).unwrap();
    };
    write(&Record { evidence: preparing.clone(), binding: Some(binding) });
    evidence::replace(&root, &preparing, &active).unwrap();
    assert_eq!(site.evidence(), Record { evidence: active.clone(), binding: Some(binding) });
    // Never rewritten by the binding transition once bound.
    let unpublished = |result| matches!(result, Err(crate::authentication::PublicationError::NotPublished { .. }));
    assert!(unpublished(evidence::bind(&root, &active, binding)));
    assert!(unpublished(evidence::bind(&root, &active, Binding::compute(OTHER_PEPPER, a).unwrap())));
    assert_eq!(site.evidence().binding, Some(binding));
    // Only active evidence of exactly the named standing is bound.
    write(&Record { evidence: preparing.clone(), binding: None });
    assert!(unpublished(evidence::bind(&root, &preparing, binding)));
    assert!(unpublished(evidence::bind(&root, &active, binding)));
    write(&Record { evidence: active.clone(), binding: None });
    assert!(unpublished(evidence::bind(&root, &Evidence::Active { installation: b, store: a }, binding)));
    evidence::bind(&root, &active, binding).unwrap();
    assert_eq!(site.evidence(), Record { evidence: active, binding: Some(binding) });
    assert_eq!(fs::metadata(site.root.join(EVIDENCE)).unwrap().permissions().mode() & 0o7777, 0o600);
}

/// A healthy version-1 installation stays as it is until its first export,
/// which migrates it durably; it then restarts, opens and exports again
/// without its evidence being rewritten.
#[test]
fn the_first_export_migrates_version_one_evidence_and_restart_keeps_it() {
    let site = site();
    let installation = site.provisioned(true);
    assert_eq!(site.evidence().binding, None, "provisioning publishes version 1");
    let before = site.authority();
    assert!(matches!(establish(&site.root).unwrap().standing(), Ok(Standing::Established { .. })));

    let report = site.export("first.export", "first.key");
    assert_eq!(report.failure, None, "{report:?}");
    assert_eq!((report.evidence, report.publication, report.closed), (EvidenceOutcome::Migrated, Disposition::Verified, true));
    let binding = Binding::compute(PEPPER, installation).unwrap();
    assert_eq!((report.installation, report.binding), (Some(installation), Some(binding)));
    assert_eq!(site.evidence().binding, Some(binding));
    let after = site.authority();
    assert_eq!(after.0, before.0, "the authentication store is unchanged");
    assert_ne!(after.1, before.1, "the evidence was migrated");

    // Restart: a fresh owner establishes and opens the version-2 installation.
    let owner = establish(&site.root).unwrap();
    assert!(matches!(owner.standing(), Ok(Standing::Established { .. })));
    let store = owner.open().unwrap();
    assert_eq!(store.opened_authority().csrf_pepper, PEPPER);
    store.close().unwrap();
    assert!(owner.release().is_ok());

    let report = site.export("second.export", "second.key");
    assert_eq!((report.failure, report.evidence, report.publication), (None, EvidenceOutcome::Verified, Disposition::Verified));
    assert_eq!(site.authority(), after, "version-2 evidence and the store are never rewritten");
    for (export, key) in [("first.export", "first.key"), ("second.export", "second.key")] {
        assert_eq!(site.opens(export, key).unwrap().as_str(), PEPPER, "every export stays valid");
    }
    assert_eq!(site.opens("first.export", "second.key").err(), Some(Refusal::Authentication));
}

/// Missing, damaged, unsupported or contradicting trusted evidence is
/// refused: never reconstructed, adopted or corrected, nothing published.
#[test]
fn missing_damaged_or_contradicting_evidence_is_refused() {
    let site = site();
    let installation = site.provisioned(false);
    let path = site.root.join(EVIDENCE);
    let good = fs::read(&path).unwrap();
    let store = Identity::parse(std::str::from_utf8(&good).unwrap().split("\"store\":\"").nth(1).unwrap().get(..32).unwrap()).unwrap();
    let active = Evidence::Active { installation, store };
    let wrong = Record { evidence: active.clone(), binding: Some(Binding::compute(OTHER_PEPPER, installation).unwrap()) };
    let cases: [(Vec<u8>, fn(&Failure) -> bool); 5] = [
        (Vec::new(), |f| matches!(f, Failure::Standing(Standing::Ambiguous(_)))),
        (b"{}".to_vec(), |f| matches!(f, Failure::Storage(AuthError::Evidence(Damage::Malformed)))),
        (
            String::from_utf8(good.clone()).unwrap().replace("\"version\":1", "\"version\":3").into_bytes(),
            |f| matches!(f, Failure::Storage(AuthError::Evidence(Damage::Unsupported))),
        ),
        (wrong.encode().into_bytes(), |f| matches!(f, Failure::Standing(Standing::MismatchedPepper))),
        (
            Record { evidence: Evidence::Active { installation: installation_b(), store }, binding: None }.encode().into_bytes(),
            |f| matches!(f, Failure::Standing(Standing::ForeignStore)),
        ),
    ];
    for (bytes, expected) in cases {
        if bytes.is_empty() {
            fs::remove_file(&path).unwrap();
        } else {
            fs::write(&path, &bytes).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let database = fs::read(site.root.join(DIRECTORY).join(DATABASE)).unwrap();
        let report = site.export("x.export", "x.key");
        assert!(report.failure.as_ref().is_some_and(expected), "{report:?}");
        assert_eq!((report.publication, report.evidence), (Disposition::Nothing, EvidenceOutcome::Unchanged));
        assert!(fs::read_dir(&site.out).unwrap().next().is_none(), "nothing published");
        assert_eq!(fs::read(&path).unwrap_or_default(), bytes, "the evidence is left as it is");
        assert_eq!(fs::read(site.root.join(DIRECTORY).join(DATABASE)).unwrap(), database);
    }
}

/// An uncertain evidence migration fences the owner, publishes nothing,
/// and is settled by the next standing examination.
#[test]
fn an_uncertain_evidence_migration_publishes_nothing() {
    let site = site();
    site.provisioned(false);
    crate::authentication::tests::fault::arm(crate::authentication::tests::fault::Fault::TransitionUnconfirmed);
    let installation = establish(&site.root).unwrap();
    let report = export::export(&installation, Request { export: &site.out.join("e"), key: &site.out.join("k"), configured: &[] });
    assert!(matches!(report.failure, Some(Failure::Migration(crate::authentication::PublicationError::Uncertain(_)))), "{report:?}");
    assert_eq!((report.evidence, report.publication), (EvidenceOutcome::Uncertain, Disposition::Nothing));
    assert_eq!(installation.fenced(), Some(Fence::EvidencePublication));
    assert!(fs::read_dir(&site.out).unwrap().next().is_none());
    assert!(matches!(installation.standing(), Ok(Standing::Established { .. })), "settled by synchronization");
    assert!(installation.release().is_ok());
    assert!(site.evidence().binding.is_some(), "the rename itself had happened");
}

/// Ordinary authentication operations keep the version-2 evidence and its
/// binding unchanged: password change, session invalidation, disablement
/// and re-enablement through the service, each across a restart.
#[test]
fn the_binding_survives_ordinary_authentication_operations() {
    use crate::authentication::service::{Completion, Settings};
    use crate::authentication::service_tests::{self as harness, Harness, NEW_PASSWORD, PASSWORD};
    let h = Harness::new(true);
    let out = h.root().parent().unwrap().join("media");
    fs::create_dir(&out).unwrap();
    let export_to = |name: &str| {
        let installation = establish(h.root()).unwrap();
        let report = export::export(&installation, Request { export: &out.join(format!("{name}.export")), key: &out.join(format!("{name}.key")), configured: &[] });
        assert!(installation.release().is_ok());
        assert_eq!((report.failure.clone(), report.publication), (None, Disposition::Verified), "{report:?}");
        report
    };
    let evidence = || {
        let path = h.root().join(EVIDENCE);
        (fs::read(&path).unwrap(), fs::metadata(&path).unwrap().ino())
    };
    let first = export_to("first");
    assert_eq!(first.evidence, EvidenceOutcome::Migrated);
    let bound = evidence();
    let steps: [&dyn Fn(&mut crate::authentication::service::AuthenticationService<'_>); 4] = [
        &|service| {
            let t = harness::token(h.login(service, USERNAME, PASSWORD));
            let initiating = harness::session(service, &t);
            let begun = service.begin_password_change(&initiating, harness::text(PASSWORD), harness::text(NEW_PASSWORD), harness::text(NEW_PASSWORD));
            assert!(matches!(harness::run(service, begun), Completion::PasswordChanged));
        },
        &|service| assert!(matches!(service.invalidate_sessions().unwrap(), Completion::Invalidated)),
        &|service| {
            let t = harness::token(h.login(service, USERNAME, NEW_PASSWORD));
            let initiating = harness::session(service, &t);
            let begun = service.begin_disable(&initiating, harness::text(USERNAME), harness::text(NEW_PASSWORD));
            assert!(matches!(harness::run(service, begun), Completion::Disabled));
        },
        &|service| {
            let begun = service.begin_enable(harness::text(USERNAME), harness::text(PASSWORD), harness::text(PASSWORD));
            assert!(matches!(harness::run(service, begun), Completion::Enabled));
        },
    ];
    for (i, step) in steps.iter().enumerate() {
        let authority = h.authority();
        let mut service = h.service(&authority, Settings::default());
        step(&mut service);
        service.close().unwrap();
        harness::settle(authority);
        assert_eq!(evidence(), bound, "step {i} left the evidence as it was");
        let report = export_to(&format!("after-{i}"));
        assert_eq!((report.evidence, report.binding), (EvidenceOutcome::Verified, first.binding));
        assert_eq!(evidence(), bound);
    }
    let record = Record::decode(&bound.0).unwrap();
    let trusted = Trusted { installation: record.evidence.installation(), binding: record.binding.unwrap() };
    for name in ["first", "after-0", "after-3"] {
        let recovered = open(&fs::read(out.join(format!("{name}.export"))).unwrap(), &fs::read(out.join(format!("{name}.key"))).unwrap(), &trusted);
        assert_eq!(recovered.unwrap().as_str(), harness::PEPPER, "{name}: no pepper rotation");
    }
}

// ---------------------------------------------------------------------------
// C. Publication.

/// Unsafe destinations are refused before anything is written.
#[test]
fn unsafe_destinations_are_refused_before_anything_is_written() {
    let site = site();
    site.provisioned(true);
    let before = site.authority();
    let projects = site._scratch.path.join("projects");
    fs::create_dir(&projects).unwrap();
    let configured = [ManagedPath { role: ManagedRole::Projects, path: projects.clone() }];
    fs::write(site.out.join("existing"), b"earlier").unwrap();
    symlink(site.out.join("nowhere"), site.out.join("dangling")).unwrap();
    symlink(&site.root, site._scratch.path.join("alias")).unwrap();
    fs::write(site._scratch.path.join("file"), b"").unwrap();
    let key = |name: &str| site.out.join(name);
    let cases: Vec<(PathBuf, PathBuf, Material, Unsafe)> = vec![
        (key("e"), key("existing"), Material::Key, Unsafe::Exists),
        (key("existing"), key("k"), Material::Export, Unsafe::Exists),
        (key("e"), key("dangling"), Material::Key, Unsafe::Exists),
        (key("same"), key("same"), Material::Export, Unsafe::Same),
        (key("e"), PathBuf::from("media/k"), Material::Key, Unsafe::NotAbsolute),
        (key("e"), PathBuf::from(format!("{}/", key("k").display())), Material::Key, Unsafe::Name),
        (key("e"), site.out.join("."), Material::Key, Unsafe::Name),
        (key("e"), site.out.join(".."), Material::Key, Unsafe::Name),
        (key("e"), site.out.join(".creatorcrate-recovery.00.tmp"), Material::Key, Unsafe::Name),
        (key("e"), site.root.join("k"), Material::Key, Unsafe::Reserved),
        (site.root.join(DIRECTORY).join("e"), key("k"), Material::Export, Unsafe::Reserved),
        (key("e"), site._scratch.path.join("alias").join("k"), Material::Key, Unsafe::Reserved),
        (key("e"), projects.join("k"), Material::Key, Unsafe::Reserved),
        (key("e"), site.out.join("missing").join("k"), Material::Key, Unsafe::Directory(rustix::io::Errno::NOENT)),
        (key("e"), site._scratch.path.join("file").join("k"), Material::Key, Unsafe::Directory(rustix::io::Errno::NOTDIR)),
    ];
    for (export, key, material, problem) in cases {
        let installation = establish(&site.root).unwrap();
        let report = export::export(&installation, Request { export: &export, key: &key, configured: &configured });
        assert!(installation.release().is_ok());
        assert_eq!(report.failure, Some(Failure::Destination { material, problem }), "{export:?} {key:?}");
        assert_eq!((report.publication, report.evidence, report.installation), (Disposition::Nothing, EvidenceOutcome::Unchanged, None));
    }
    assert_eq!(site.authority(), before, "nothing about the authority was touched");
    assert_eq!(fs::read(site.out.join("existing")).unwrap(), b"earlier");
    let mut names: Vec<String> = fs::read_dir(&site.out).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    assert_eq!(names, ["dangling", "existing"]);
}

/// Both files are private, single-linked regular files of this user with
/// exactly their contents.
#[test]
fn published_files_are_protected() {
    let site = site();
    site.provisioned(true);
    let report = site.export("pepper.export", "pepper.key");
    assert_eq!(report.publication, Disposition::Verified);
    for (name, size) in [("pepper.key", 94), ("pepper.export", 462)] {
        let metadata = fs::symlink_metadata(site.out.join(name)).unwrap();
        assert!(metadata.file_type().is_file());
        assert_eq!((metadata.mode() & 0o7777, metadata.nlink(), metadata.uid(), metadata.len()), (0o600, 1, rustix::process::geteuid().as_raw(), size));
    }
    let names: Vec<String> = fs::read_dir(&site.out).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(names.len(), 2, "no temporary remains: {names:?}");
}

/// Interrupted and uncertain publications are reported as they are; the
/// authority, the evidence and an earlier valid export are never touched,
/// nothing is removed or retried.
#[test]
fn interrupted_publications_are_reported_as_they_are() {
    let site = site();
    site.provisioned(true);
    assert_eq!(site.export("earlier.export", "earlier.key").publication, Disposition::Verified);
    let earlier = (fs::read(site.out.join("earlier.export")).unwrap(), fs::read(site.out.join("earlier.key")).unwrap());
    let authority = site.authority();
    let cases: [(&str, &[Fault], Disposition, bool, bool); 7] = [
        ("a", &[Fault::RenameFails(Material::Key)], Disposition::Nothing, false, false),
        ("b", &[Fault::KeepTemporary(Material::Key), Fault::RenameFails(Material::Key)], Disposition::Nothing, false, false),
        ("c", &[Fault::RenameFails(Material::Export)], Disposition::KeyOnly, true, false),
        ("d", &[Fault::RenameUncertain(Material::Key)], Disposition::KeyUncertain, true, false),
        ("e", &[Fault::DirectorySyncFails(Material::Export)], Disposition::ExportUncertain, true, true),
        ("f", &[Fault::Tamper(Material::Key)], Disposition::KeyUnverified, true, false),
        ("g", &[Fault::Tamper(Material::Export)], Disposition::VerificationFailed, true, true),
    ];
    for (name, faults, disposition, key, export) in cases {
        let (export_name, key_name) = (format!("{name}.export"), format!("{name}.key"));
        let installation = establish(&site.root).unwrap();
        for fault in faults {
            publication::arm(*fault);
        }
        let report = export::export(&installation, Request { export: &site.out.join(&export_name), key: &site.out.join(&key_name), configured: &[] });
        publication::disarm();
        assert!(installation.release().is_ok());
        assert_eq!(report.publication, disposition, "{name}: {report:?}");
        assert!(report.failure.is_some());
        assert_eq!((site.out.join(&key_name).exists(), site.out.join(&export_name).exists()), (key, export), "{name}");
        // Each definite disposition states which files are published.
        let published = match disposition {
            Disposition::Nothing => Some((false, false)),
            Disposition::KeyOnly | Disposition::KeyUnverified => Some((true, false)),
            Disposition::VerificationFailed | Disposition::Verified => Some((true, true)),
            Disposition::KeyUncertain | Disposition::ExportUncertain => None,
        };
        assert!(published.is_none_or(|published| published == (key, export)), "{name}");
        match name {
            "a" | "c" => assert!(report.remnants.is_empty(), "{name}: the temporary was removed"),
            "b" => {
                assert_eq!(report.remnants.len(), 1);
                assert!(report.remnants[0].exists(), "the kept temporary is reported, not removed");
                assert!(matches!(report.failure, Some(Failure::Publication { material: Material::Key, problem: Unpublished::NotPublished { .. } })));
            }
            "d" | "e" => assert_eq!(report.remnants.len(), 1, "{name}: the temporary that may remain is named"),
            "f" | "g" => assert!(matches!(report.failure, Some(Failure::ReadBack { problem: Mismatch::Protection, .. })), "{report:?}"),
            _ => unreachable!(),
        }
        if name == "c" {
            assert!(RecoveryKey::from_file(&fs::read(site.out.join(&key_name)).unwrap()).is_some(), "the key-only key is complete");
        }
        let now = site.authority();
        assert_eq!(now.0, authority.0, "{name}: the store is unchanged");
        assert_eq!((&now.1, now.2), (&authority.1, authority.2), "{name}: the evidence is unchanged");
        assert_eq!((fs::read(site.out.join("earlier.export")).unwrap(), fs::read(site.out.join("earlier.key")).unwrap()), earlier);
        assert_eq!(site.opens("earlier.export", "earlier.key").unwrap().as_str(), PEPPER, "{name}: the earlier export stays valid");
        // A collision with what this attempt left never overwrites it.
        if key {
            let content = fs::read(site.out.join(&key_name)).unwrap();
            let again = site.export(&format!("{name}.other"), &key_name);
            assert_eq!(again.failure, Some(Failure::Destination { material: Material::Key, problem: Unsafe::Exists }));
            assert_eq!(fs::read(site.out.join(&key_name)).unwrap(), content);
        }
    }
}

// ---------------------------------------------------------------------------
// D. The export's resources and diagnostics.

/// The export holds no more than it reserves: the working set from the
/// evidence migration to the end of verification stays within
/// `RECOVERY_BYTES`, and the whole export within the connection, the opened
/// authority's standing and that working set.
#[test]
fn the_recovery_working_set_stays_within_its_reservation() {
    use crate::authentication::allocation::CONNECTION_BYTES;
    use crate::authentication::service::standing_bytes;
    let site = site();
    site.provisioned(true);
    let installation = establish(&site.root).unwrap();
    let store = installation.open().unwrap();
    let authority = store.sizes().unwrap().authority_bytes();
    let pepper = crate::authentication::store::read_pepper(store.raw()).unwrap();
    store.close().unwrap();
    let trusted = evidence::read_record(&installation.root).unwrap().unwrap().0;
    let refused = Refused::default();
    let key = Destination::resolve(&site.out.join("measured.key"), &refused).unwrap();
    let export_file = Destination::resolve(&site.out.join("measured.export"), &refused).unwrap();
    let mut report = Report {
        installation: None,
        binding: None,
        evidence: EvidenceOutcome::Unchanged,
        publication: Disposition::Nothing,
        remnants: Vec::with_capacity(4),
        closed: true,
        failure: None,
    };
    let (result, peak) = crate::allocations::measure_charged(|| export::after_closure(&installation, &trusted, &pepper, [&key, &export_file], &mut report));
    assert_eq!(result, Ok(()));
    assert_eq!((report.evidence, report.publication), (EvidenceOutcome::Migrated, Disposition::Verified));
    assert!(installation.release().is_ok());
    assert!(peak <= export::RECOVERY_BYTES, "measured {peak} > reserved {}", export::RECOVERY_BYTES);

    let installation = establish(&site.root).unwrap();
    let (report, whole) = crate::allocations::measure_charged(|| {
        export::export(&installation, Request { export: &site.out.join("whole.export"), key: &site.out.join("whole.key"), configured: &[] })
    });
    assert!(installation.release().is_ok());
    assert_eq!(report.publication, Disposition::Verified);
    let reserved = CONNECTION_BYTES + standing_bytes(authority) + export::RECOVERY_BYTES;
    assert!(whole <= reserved, "measured {whole} > reserved {reserved}");
    println!(
        "WP7A-RECOVERY-BYTES reserved {} measured {peak}; export reserved {reserved} (connection {CONNECTION_BYTES} standing {} recovery {}) measured {whole}; authority {authority}",
        export::RECOVERY_BYTES,
        standing_bytes(authority),
        export::RECOVERY_BYTES
    );
}

/// Nothing the export reports or prints, and no diagnostic of its secret
/// holders, reveals the key, the pepper or any other secret.
#[test]
fn reports_and_diagnostics_reveal_no_secret() {
    let site = site();
    site.provisioned(true);
    let report = site.export("s.export", "s.key");
    assert_eq!(report.publication, Disposition::Verified);
    let key = fs::read_to_string(site.out.join("s.key")).unwrap();
    let key_hex = &key[29..93];
    let mut texts = vec![format!("{report:?}")];
    let failed = site.export("s.export", "t.key");
    texts.push(format!("{failed:?}"));
    texts.push(failed.failure.unwrap().to_string());
    for refusal in [Refusal::Malformed, Refusal::Unsupported, Refusal::Foreign, Refusal::IncorrectBinding, Refusal::MalformedKey, Refusal::Authentication] {
        texts.push(refusal.to_string());
    }
    texts.push(format!("{:?}", RecoveryKey::from_file(key.as_bytes()).unwrap()));
    texts.push(format!("{:?}", site.opens("s.export", "s.key").unwrap()));
    let export = fs::read_to_string(site.out.join("s.export")).unwrap();
    for text in texts.iter().map(String::as_str).chain([export.as_str()]) {
        for secret in [PEPPER, key_hex, SECRET, HASH, USERNAME] {
            assert!(!text.contains(secret), "{text}");
        }
    }
}

/// The export refuses while another holder owns the installation; it is
/// the caller's ownership that the export runs under.
#[test]
fn ownership_is_exclusive() {
    let site = site();
    site.provisioned(true);
    let held = InstallationOwnership::acquire(&site.root).unwrap();
    assert!(matches!(Installation::establish(&site.root, &[]), Err(AuthError::Ownership(OwnershipError::Contended))));
    drop(held);
    assert_eq!(site.export("o.export", "o.key").publication, Disposition::Verified);
    assert!(InstallationOwnership::acquire(&site.root).is_ok(), "released after the export");
}

// ---------------------------------------------------------------------------
// E. The authority's pepper against its version-2 binding (NAA-WP7-A-C1 F01).

/// Replaces the stored pepper directly in the store, leaving every identity
/// and the evidence as they are.
fn store_pepper(site: &Site, pepper: &str) {
    let conn = rusqlite::Connection::open(site.root.join(DIRECTORY).join(DATABASE)).unwrap();
    assert_eq!(conn.execute("UPDATE authority SET csrf_pepper = ?1 WHERE id = 1", [pepper]).unwrap(), 1);
    conn.close().unwrap();
}

/// Healthy version-1 and version-2 authority opens; a store whose pepper
/// contradicts its version-2 binding is refused by every consumer of the
/// shared validation, under identities that match, with nothing changed and
/// every connection closed; once the bound pepper is back, it opens and
/// exports again.
#[test]
fn a_stored_pepper_contradicting_its_binding_is_refused_everywhere() {
    let site = site();
    let installation = site.provisioned(true);
    let opens = |pepper: &str| {
        let owner = establish(&site.root).unwrap();
        assert!(matches!(owner.standing(), Ok(Standing::Established { .. })));
        let store = owner.open().unwrap();
        assert_eq!(store.opened_authority().csrf_pepper, pepper);
        store.close().unwrap();
        assert!(owner.release().is_ok());
    };
    // A. Version 1 binds no pepper: it stays usable as it is, even with
    // another pepper, which nothing records.
    opens(PEPPER);
    store_pepper(&site, OTHER_PEPPER);
    opens(OTHER_PEPPER);
    store_pepper(&site, PEPPER);
    // B. Version 2 (migrated by the first export) opens.
    assert_eq!(site.export("first.export", "first.key").evidence, EvidenceOutcome::Migrated);
    opens(PEPPER);
    let bound = site.evidence();

    // C. Only the pepper changes: the evidence and the store's identities
    // still agree.
    store_pepper(&site, OTHER_PEPPER);
    let tampered = site.authority();
    assert_eq!(site.evidence(), bound);
    let refused = |owner: &Installation| {
        assert_eq!(owner.fenced(), None, "a refusal, not an uncertainty");
    };

    // D. Standing.
    let owner = establish(&site.root).unwrap();
    assert_eq!(owner.standing(), Ok(Standing::MismatchedPepper));
    refused(&owner);
    // E. Opening, after standing and on its own.
    assert_eq!(owner.open().err(), Some(AuthError::NotAdmitted(Standing::MismatchedPepper)));
    refused(&owner);
    // Initialization and conversion refuse it as not theirs to repair.
    let provisioning = owner.provision(ProvisioningAuthority::affirmed(), initial(true, OTHER_PEPPER));
    assert_eq!(provisioning.err(), Some(AuthError::ProvisioningRefused(Standing::MismatchedPepper)));
    let initializing = crate::authentication::initialization::InitializationError::Standing(Standing::MismatchedPepper).to_string();
    assert!(initializing.contains("mismatched pepper") && initializing.contains("never repairs or reconstructs"), "{initializing}");
    assert!(matches!(
        owner.recover_conversion(),
        Err(crate::authentication::conversion::ConversionError::Refused(Standing::MismatchedPepper))
    ));
    // I. Every connection is closed: the owner is released normally.
    assert!(owner.release().is_ok());
    assert!(InstallationOwnership::acquire(&site.root).is_ok(), "ownership released");
    let owner = establish(&site.root).unwrap();
    assert_eq!(owner.open().err(), Some(AuthError::NotAdmitted(Standing::MismatchedPepper)));
    assert!(owner.release().is_ok());

    // G. The export refuses before anything is read, published or migrated.
    let report = site.export("second.export", "second.key");
    assert_eq!(report.failure, Some(Failure::Standing(Standing::MismatchedPepper)), "{report:?}");
    assert_eq!((report.publication, report.evidence, report.closed), (Disposition::Nothing, EvidenceOutcome::Unchanged, false));
    assert!(!site.out.join("second.key").exists() && !site.out.join("second.export").exists());

    // H. Nothing of the authority or its evidence changed.
    assert_eq!(site.authority(), tampered);

    // J. With the bound pepper back, ordinary operation continues.
    store_pepper(&site, PEPPER);
    opens(PEPPER);
    let report = site.export("third.export", "third.key");
    assert_eq!((report.failure, report.evidence, report.publication), (None, EvidenceOutcome::Verified, Disposition::Verified));
    assert_eq!(report.binding, Some(Binding::compute(PEPPER, installation).unwrap()));
    assert_eq!(site.evidence(), bound);
}

// ---------------------------------------------------------------------------
// F. The structural decoding bound (NAA-WP7-A-C1 N03).

/// An object of `count` short fields after `head`.
fn many_fields(head: &str, count: usize) -> String {
    let mut text = format!("{{{head}");
    for i in 0..count {
        text.push_str(&format!(",\"{i:x}\":0"));
    }
    text.push('}');
    text
}

/// Input beyond the eight-field bound, with nested values or with escapes,
/// all within the 1,024-byte read limit, is refused while it is decoded and
/// never holds more than the accounted field table, whichever format decodes
/// it; the opening candidate decoded every such field first.
#[test]
fn excessive_structure_is_refused_within_the_accounted_table() {
    let head = "\"format\":\"creatorcrate-authentication-lifecycle\",\"version\":1";
    let record = Record { evidence: Evidence::Active { installation: installation_a(), store: installation_b() }, binding: None }.encode();
    let inputs = [
        many_fields(head, 120),
        many_fields("\"a\":0", 140),
        record.replace("}\n", ",\"w\":0,\"x\":0,\"y\":0,\"z\":0}\n"),
        format!("{{\"a\":[{}0]}}", "0,".repeat(500)),
        format!("{{{head},\"a\":[{}]}}", "[".repeat(400) + &"]".repeat(400)),
        format!("{{{head},\"a\":{{{}\"b\":0}}}}", "\"b\":0,".repeat(150)),
        format!("{{\"{}\":0}}", "\\u0061".repeat(160)),
        format!("{{{head},\"a\":\"{}\"}}", "\\n".repeat(450)),
        format!("[{}0]", "0,".repeat(500)),
    ];
    let mut largest = 0;
    for input in &inputs {
        assert!(input.len() <= LIMIT, "{}", input.len());
        let (decoded, peak) = crate::allocations::measure_charged(|| Record::decode(input.as_bytes()));
        assert_eq!(decoded, Err(Damage::Malformed), "{input}");
        assert!(peak <= export::TABLE_BYTES, "evidence: measured {peak} > {} for {input}", export::TABLE_BYTES);
        let (decoded, export_peak) = crate::allocations::measure_charged(|| Export::decode(input.as_bytes()));
        assert_eq!(decoded.err(), Some(Refusal::Malformed), "{input}");
        assert!(export_peak <= export::TABLE_BYTES, "export: measured {export_peak} > {}", export::TABLE_BYTES);
        largest = largest.max(peak).max(export_peak);
    }
    // Exactly eight fields are still decoded, and refused only by the
    // format's own checks.
    let eight = many_fields(head, 6);
    assert_eq!(evidence::fields(eight.as_bytes(), |_| true).map(|fields| fields.len()), Ok(8));
    assert_eq!(Record::decode(eight.as_bytes()), Err(Damage::Malformed));
    // An unsupported version stays unsupported, also beyond the bound.
    let future = many_fields("\"format\":\"creatorcrate-authentication-lifecycle\",\"version\":3", 40);
    assert_eq!(Record::decode(future.as_bytes()), Err(Damage::Unsupported));
    let nested = format!("{{\"format\":\"creatorcrate-pepper-recovery\",\"version\":2,\"a\":[{}0]}}", "0,".repeat(100));
    assert_eq!(Export::decode(nested.as_bytes()).err(), Some(Refusal::Unsupported));
    // Every approved record fits the bound and still decodes.
    let binding = Binding::compute(PEPPER, installation_a()).unwrap();
    let reconstructing = Record {
        evidence: Evidence::Reconstructing { installation: installation_a(), former: installation_b(), store: identity("00000000000000000000000000000001") },
        binding: Some(binding),
    };
    let text = reconstructing.encode();
    // A valid record also holds its canonical re-encoding.
    let (decoded, valid) = crate::allocations::measure_charged(|| Record::decode(text.as_bytes()));
    assert_eq!(decoded, Ok(reconstructing));
    assert!(valid <= export::TABLE_BYTES + export::RECORD_BYTES, "valid: measured {valid}");
    let (sealed_export, _) = sealed(PEPPER, installation_a());
    let text = sealed_export.encode();
    let (decoded, valid_export) = crate::allocations::measure_charged(|| Export::decode(text.as_bytes()).map(|decoded| decoded.encode()));
    assert_eq!(decoded, Ok(text));
    assert!(valid_export <= export::TABLE_BYTES + 2 * export::RECORD_BYTES, "valid export: measured {valid_export}");
    println!(
        "WP7A-C1-DECODE-BYTES table {} largest refused {largest}; valid version-2 record {valid}, valid export {valid_export} (with its returned re-encoding)",
        export::TABLE_BYTES
    );
}
