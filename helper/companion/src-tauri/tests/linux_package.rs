//! What the package for Debian and Ubuntu promises, checked in its source files. On Linux the
//! scripts also run, with a stand-in for the program.

use std::collections::BTreeMap;

const DESKTOP: &str = include_str!("../../installer/linux/creatorcrate-companion.desktop");
const CONTROL: &str = include_str!("../../installer/linux/DEBIAN/control");
const POSTINST: &str = include_str!("../../installer/linux/DEBIAN/postinst");
const POSTRM: &str = include_str!("../../installer/linux/DEBIAN/postrm");
const BUILD: &str = include_str!("../../installer/linux/build-deb.sh");
const ATTRIBUTES: &str = include_str!("../../installer/linux/.gitattributes");
const TAURI: &str = include_str!("../tauri.conf.json");
const ICON: &[u8] = include_bytes!("../icons/icon.png");

/// The settings of a file with one in each line. None may be there twice.
fn settings(lines: &'static str, separator: &str) -> BTreeMap<&'static str, &'static str> {
    let mut settings = BTreeMap::new();
    for (name, value) in lines.lines().filter_map(|line| line.split_once(separator)) {
        assert_eq!(settings.insert(name, value), None, "{name} is there twice");
    }
    settings
}

/// The commands of a script without comments.
fn commands(script: &str) -> String {
    let lines = script.lines().map(str::trim);
    lines.filter(|line| !line.starts_with('#')).collect::<Vec<_>>().join("\n")
}

#[test]
fn the_desktop_entry_offers_companion_for_both_protocols() {
    let (header, entry) = DESKTOP.split_once('\n').unwrap();
    assert_eq!(header, "[Desktop Entry]");
    let entry = settings(entry, "=");
    for (key, value) in [
        ("Type", "Application"),
        ("Name", "CreatorCrate Companion"),
        ("Exec", "/usr/bin/creatorcrate-companion %u"),
        ("Icon", "creatorcrate-companion"),
        ("Terminal", "false"),
        ("StartupWMClass", "creatorcrate-companion"),
        ("MimeType", "x-scheme-handler/creatorcrate-open;x-scheme-handler/creatorcrate-social;"),
    ] {
        assert_eq!(entry.get(key), Some(&value), "{key}");
    }
    assert!(entry["Categories"].ends_with(';'));
    for hidden in ["NoDisplay", "Hidden", "OnlyShowIn"] {
        assert!(!entry.contains_key(hidden), "{hidden}");
    }
}

#[test]
fn the_package_describes_companion() {
    let control = settings(CONTROL, ": ");
    for (field, value) in [
        ("Package", "creatorcrate-companion"),
        ("Version", "@VERSION@"),
        ("Architecture", "amd64"),
    ] {
        assert_eq!(control.get(field), Some(&value), "{field}");
    }
    let depends: Vec<_> = control["Depends"].split(", ").collect();
    for library in [
        "libc6 (>= @GLIBC@)",
        // Ubuntu 22.04 came with an older one, but has updated it.
        "libwebkit2gtk-4.1-0 (>= 2.40)",
        // Debian 13 and Ubuntu 24.04 have renamed these.
        "libglib2.0-0t64 | libglib2.0-0",
        "libgtk-3-0t64 | libgtk-3-0",
    ] {
        assert!(depends.contains(&library), "{library}");
    }
    // An exact version would exist on one release of one distribution only.
    assert!(!control["Depends"].contains("(= "));
    assert!(CONTROL.ends_with('\n'), "dpkg requires it");
}

#[test]
fn the_version_has_a_single_source() {
    let version = env!("CARGO_PKG_VERSION");
    let tauri: serde_json::Value = serde_json::from_str(TAURI).unwrap();
    assert!(tauri.get("version").is_none_or(|found| found == version));
    for text in [DESKTOP, CONTROL, POSTINST, POSTRM, BUILD] {
        assert!(!text.contains(version));
    }
    assert!(BUILD.contains(r#""$source/Cargo.toml""#) && BUILD.contains("s/@VERSION@/$version/"));
}

#[test]
fn the_maintainer_scripts_only_refresh_the_desktop_database() {
    for (name, script) in [("postinst", POSTINST), ("postrm", POSTRM)] {
        assert!(script.starts_with("#!/bin/sh\n"), "{name}");
        let commands = commands(script);
        assert!(commands.starts_with("set -e\n"), "{name}");
        assert!(commands.contains("command -v update-desktop-database >/dev/null 2>&1; then"), "{name}");
        // Every other line is part of the control flow.
        for line in commands.lines().filter(|line| !line.is_empty()) {
            let known = [
                "set -e",
                "if [ \"$1\" = configure ] && command -v update-desktop-database >/dev/null 2>&1; then",
                "if command -v update-desktop-database >/dev/null 2>&1; then",
                "update-desktop-database -q /usr/share/applications || true",
                "case $1 in",
                "remove | purge)",
                ";;",
                "esac",
                "fi",
                "exit 0",
            ];
            assert!(known.contains(&line), "{name}: {line}");
        }
    }
}

#[test]
fn the_build_is_locked_and_reproducible() {
    let build = commands(BUILD);
    assert!(BUILD.starts_with("#!/bin/sh\n") && build.contains("\nset -eu\n"));
    for part in [
        "--locked $offline",
        "--features tauri/custom-protocol",
        "--remap-path-prefix=",
        "git -C \"$companion\" log -1 --format=%ct",
        "export SOURCE_DATE_EPOCH",
        "touch -h -d \"@$SOURCE_DATE_EPOCH\"",
        "dpkg-deb --build --root-owner-group -Zxz",
        "${CARGO_TARGET_DIR:-",
        "${output:-$companion/dist/linux}",
    ] {
        assert!(build.contains(part), "{part}");
    }
}

#[test]
fn nothing_depends_on_the_computer_it_was_written_on() {
    for (name, text) in [
        ("desktop entry", DESKTOP),
        ("control", CONTROL),
        ("postinst", POSTINST),
        ("postrm", POSTRM),
        ("build", BUILD),
    ] {
        assert!(text.is_ascii(), "{name}");
        assert!(!text.contains('\r'), "{name}: Linux can't run or read it");
        for forbidden in ["/home/", "/mnt/", "/Users/", ":\\", ":/", "test-results", "_toolchain"] {
            assert!(!text.contains(forbidden), "{name}: {forbidden}");
        }
    }
    // Otherwise Git for Windows would add carriage returns.
    assert!(ATTRIBUTES.lines().any(|line| line == "* text eol=lf"));
}

#[test]
fn the_icon_has_the_size_of_its_folder() {
    assert!(BUILD.contains("/usr/share/icons/hicolor/256x256/apps/$name.png"));
    assert_eq!(ICON[..8], *b"\x89PNG\r\n\x1a\n");
    assert_eq!(ICON[16..24], [0, 0, 1, 0, 0, 0, 1, 0]);
}

#[cfg(target_os = "linux")]
mod on_linux {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("companion-deb-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        fn file(&self, name: &str, contents: &[u8]) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, contents).unwrap();
            path
        }

        /// The start of a program for `machine`, and the version of glibc that it needs.
        fn program(&self, machine: u8) -> PathBuf {
            let mut program = b"\x7fELF\x02\x01\x01".to_vec();
            program.resize(16, 0);
            program.extend([3, 0, machine, 0]);
            program.extend(b"\0GLIBC_2.9\0GLIBC_2.34\0GLIBC_2.4\0");
            self.file(&format!("program-{machine}"), &program)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn companion() -> &'static Path {
        Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
    }

    fn build(companion: &Path, arguments: &[&Path]) -> Output {
        Command::new("sh")
            .arg(companion.join("installer/linux/build-deb.sh"))
            .args(arguments)
            .env("SOURCE_DATE_EPOCH", "1700000000")
            .output()
            .unwrap()
    }

    fn assert_refused(output: &Output, reason: &str) {
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{error}");
        assert!(error.starts_with("build-deb.sh: ") && error.contains(reason), "{reason}: {error}");
        assert_eq!(error.lines().count(), 1, "{error}");
    }

    fn dpkg_deb(arguments: &[&str], package: &Path) -> Option<String> {
        let output = Command::new("dpkg-deb").args(arguments).arg(package).output().ok()?;
        assert!(output.status.success(), "{arguments:?}: {output:?}");
        Some(String::from_utf8(output.stdout).unwrap())
    }

    #[test]
    fn unusable_input_is_refused_before_anything_is_written() {
        let dir = TempDir::new("refused");
        let output = dir.0.join("output");
        let (binary, to) = (Path::new("--binary"), Path::new("--output-dir"));
        for (arguments, reason) in [
            (&[Path::new("--install")][..], "unknown argument '--install'"),
            (&[binary], "--binary needs a value"),
            (&[to, Path::new("")], "--output-dir needs a value"),
            (&[to, &output, binary, &dir.0.join("missing")], "there is no program"),
            (&[to, &output, binary, &dir.file("text", b"#!/bin/sh\nexit 0\n# padding\n")], "not a Linux program"),
            (&[to, &output, binary, &dir.file("empty", b"")], "not a Linux program"),
            // For ARM.
            (&[to, &output, binary, &dir.program(0xb7)], "not a Linux program for x64"),
        ] {
            assert_refused(&build(companion(), arguments), reason);
        }
        assert!(!output.exists());
    }

    #[test]
    fn a_source_that_contradicts_itself_is_refused() {
        let dir = TempDir::new("source");
        let program = dir.program(0x3e);
        let arguments = [Path::new("--binary"), &program];
        let copy = dir.0.join("repository/helper/companion");
        for file in [
            "installer/linux/build-deb.sh",
            "installer/linux/creatorcrate-companion.desktop",
            "installer/linux/DEBIAN/control",
            "installer/linux/DEBIAN/postinst",
            "installer/linux/DEBIAN/postrm",
            "src-tauri/Cargo.toml",
            "src-tauri/tauri.conf.json",
            "src-tauri/icons/icon.png",
        ] {
            dir.file(&format!("repository/helper/companion/{file}"), &fs::read(companion().join(file)).unwrap());
        }

        let downloads = dir.0.join("repository/downloads/linux");
        let published = [arguments[0], arguments[1], Path::new("--output-dir"), &downloads];
        assert_refused(&build(&copy, &published), "published downloads folder");
        assert!(!downloads.exists());

        let postrm = copy.join("installer/linux/DEBIAN/postrm");
        fs::write(&postrm, super::POSTRM.replace('\n', "\r\n")).unwrap();
        assert_refused(&build(&copy, &arguments), "postrm has Windows line endings");
        fs::write(&postrm, super::POSTRM).unwrap();

        let tauri = copy.join("src-tauri/tauri.conf.json");
        fs::write(&tauri, super::TAURI.replacen('{', "{\n  \"version\": \"9.8.7\",", 1)).unwrap();
        assert_refused(&build(&copy, &arguments), "tauri.conf.json has version '9.8.7'");

        let manifest = copy.join("src-tauri/Cargo.toml");
        fs::write(&manifest, "[package]\nname = \"x\"\n\n[dependencies]\nversion = \"1.2.3\"\n").unwrap();
        assert_refused(&build(&copy, &arguments), "Cargo.toml has the version ''");
        assert!(!copy.join("dist").exists());
    }

    #[test]
    fn the_same_program_always_results_in_the_same_package() {
        let dir = TempDir::new("package");
        let program = dir.program(0x3e);
        let name = concat!("creatorcrate-companion_", env!("CARGO_PKG_VERSION"), "_amd64.deb");
        let [first, second] = ["first", "second"].map(|folder| {
            let folder = dir.0.join(folder);
            let arguments = [Path::new("--binary"), &program, Path::new("--output-dir"), &folder];
            let output = build(companion(), &arguments);
            if !output.status.success() {
                assert_refused(&output, "dpkg-deb was not found");
                return None;
            }
            assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
            Some(folder.join(name))
        });
        let (Some(first), Some(second)) = (first, second) else {
            eprintln!("skipped: this system has no dpkg-deb");
            return;
        };
        assert!(fs::read(&first).unwrap() == fs::read(&second).unwrap());

        let field = |name| dpkg_deb(&["--field"], &first).unwrap().lines().find_map(|line| {
            line.strip_prefix(&format!("{name}: ")).map(str::to_owned)
        });
        assert_eq!(field("Version").as_deref(), Some(env!("CARGO_PKG_VERSION")));
        assert!(field("Depends").unwrap().contains("libc6 (>= 2.34)"));
        // One for the program and one for the desktop entry, both rounded up.
        assert_eq!(field("Installed-Size"), Some((2 + super::ICON.len().div_ceil(1024)).to_string()));

        let contents = dpkg_deb(&["--contents"], &first).unwrap();
        let files: BTreeMap<_, _> = contents
            .lines()
            .filter(|line| !line.starts_with('d'))
            .map(|line| {
                let mut columns = line.split_whitespace();
                assert_eq!(columns.clone().nth(1), Some("root/root"), "{line}");
                let mode = columns.next().unwrap();
                (columns.last().unwrap(), mode)
            })
            .collect();
        assert_eq!(files, BTreeMap::from([
            ("./usr/bin/creatorcrate-companion", "-rwxr-xr-x"),
            ("./usr/share/applications/creatorcrate-companion.desktop", "-rw-r--r--"),
            ("./usr/share/icons/hicolor/256x256/apps/creatorcrate-companion.png", "-rw-r--r--"),
        ]));
    }

    #[test]
    fn the_maintainer_scripts_never_stop_dpkg() {
        let dir = TempDir::new("maintainer");
        fs::create_dir(dir.0.join("without")).unwrap();
        let broken = dir.file("broken/update-desktop-database", b"#!/bin/sh\nexit 7\n");
        fs::set_permissions(&broken, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        for (script, tasks) in [
            ("postinst", &["configure", "abort-upgrade", "abort-remove"][..]),
            ("postrm", &["remove", "purge", "upgrade", "disappear"]),
        ] {
            for (task, path) in tasks.iter().flat_map(|task| [(task, "without"), (task, "broken")]) {
                let status = Command::new("/bin/sh")
                    .arg(companion().join("installer/linux/DEBIAN").join(script))
                    .arg(task)
                    .env("PATH", dir.0.join(path))
                    .status()
                    .unwrap();
                assert!(status.success(), "{script} {task}, {path}");
            }
        }
    }
}
