//! Runs the program itself with the arguments that the installer uses. A directory stands in for
//! the registration of the computer in every case.

#![cfg(debug_assertions)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use std::{fs, thread};

struct Sandbox(PathBuf);

impl Sandbox {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("companion-cli-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("store")).unwrap();
        Self(root)
    }

    fn data(&self) -> PathBuf {
        self.0.join("data")
    }

    fn store(&self) -> PathBuf {
        self.0.join("store")
    }

    fn run(&self, arguments: &[&str], store: &Path) -> (i32, String) {
        let mut command = Command::new(env!("CARGO_BIN_EXE_creatorcrate-companion"));
        command
            .args(arguments)
            .env("CREATORCRATE_COMPANION_TEST_HANDLER_STORE", store);
        self.finish(command)
    }

    /// The exit code and what was written to standard error.
    fn finish(&self, mut command: Command) -> (i32, String) {
        let mut child = command
            .env("CREATORCRATE_COMPANION_DATA_DIR", self.data())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // With a window it would run until someone closes that.
        let started = Instant::now();
        while child.try_wait().unwrap().is_none() {
            if started.elapsed() > Duration::from_secs(30) {
                child.kill().unwrap();
                panic!("{command:?} didn't end");
            }
            thread::sleep(Duration::from_millis(20));
        }
        let output = child.wait_with_output().unwrap();
        // The first thing that an ordinary launch does is to create it.
        assert!(!self.data().exists(), "{command:?} started the application");
        (
            output.status.code().unwrap(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn both_protocols_are_registered_and_unregistered_without_a_window() {
    let sandbox = Sandbox::new("tasks");
    let store = sandbox.store();
    for (task, status) in [
        ("--register-protocols", "registered {}: CompanionCurrent"),
        ("--unregister-protocols", "unregistered {}: Removed"),
        ("--unregister-protocols", "unregistered {}: NotOwned"),
    ] {
        let (code, log) = sandbox.run(&[task], &store);
        assert_eq!(code, 0, "{task}: {log}");
        let expected: String = ["creatorcrate-open", "creatorcrate-social"]
            .map(|scheme| format!("companion: maintenance {}\n", status.replace("{}", scheme)))
            .concat();
        assert_eq!(log.replace("\r\n", "\n"), expected);

        #[cfg(windows)]
        {
            let values = fs::read_to_string(store.join("registry.json")).unwrap();
            let values: serde_json::Value = serde_json::from_str(&values).unwrap();
            let program = env!("CARGO_BIN_EXE_creatorcrate-companion");
            for scheme in ["creatorcrate-open", "creatorcrate-social"] {
                let id = format!(r"HKCU|Software\Classes\{scheme}\shell\open\command|");
                let command = values.get(&id).and_then(|value| value.as_str());
                let expected = format!(r#""{program}" "%1""#);
                assert_eq!(command, (task == "--register-protocols").then_some(&*expected));
            }
        }
    }
}

#[test]
fn invalid_arguments_end_with_their_own_exit_code_and_change_nothing() {
    let sandbox = Sandbox::new("invalid");
    for arguments in [
        &["--register-protocols", "--unregister-protocols"][..],
        &["--unregister-protocols", "extra"],
        &["--register"],
        &["creatorcrate-open://open?path=Zq7Secret", "--unregister-protocols"],
    ] {
        let (code, log) = sandbox.run(arguments, &sandbox.store());
        assert_eq!(code, 2, "{arguments:?}");
        assert_eq!(log.trim_end(), "companion: maintenance refused: invalid arguments");
    }
    assert_eq!(fs::read_dir(sandbox.store()).unwrap().count(), 0);
}

#[test]
fn a_registration_that_cannot_be_reached_ends_with_a_failure() {
    let sandbox = Sandbox::new("refused");
    for task in ["--register-protocols", "--unregister-protocols"] {
        // Not absolute, so it can't be used, and the real registration isn't used instead.
        let (code, log) = sandbox.run(&[task], Path::new("relative"));
        assert_eq!(code, 1, "{log}");
        assert_eq!(log.matches("failed: PermissionDenied").count(), 2, "{log}");
    }
}

/// Without a stand-in, as the installed program runs, but in XDG directories of its own.
#[cfg(target_os = "linux")]
mod in_xdg_directories {
    use super::*;

    const PROGRAM: &str = env!("CARGO_BIN_EXE_creatorcrate-companion");
    const OPEN_ENTRY: &str = "data-home/applications/app.creatorcrate.companion.desktop";
    const SOCIAL_ENTRY: &str = "data-home/applications/app.creatorcrate.companion.social.desktop";
    const OTHER_ENTRY: &str = "data-home/applications/other.desktop";
    const LIST: &str = "config-home/mimeapps.list";
    const SETTINGS: &str = "data-home/app.creatorcrate.companion/config/companion.json";

    impl Sandbox {
        fn put(&self, name: &str, contents: &str) {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }

        /// `None` if there is no such file.
        fn get(&self, name: &str) -> Option<String> {
            fs::read_to_string(self.0.join(name)).ok()
        }

        /// What became of Open locally and Social Poster links.
        fn maintain(&self, task: &str) -> [String; 2] {
            let mut command = Command::new(PROGRAM);
            command
                .arg(task)
                .env_remove("CREATORCRATE_COMPANION_TEST_HANDLER_STORE")
                .env("HOME", self.0.join("home"))
                .env("XDG_DATA_HOME", self.0.join("data-home"))
                .env("XDG_CONFIG_HOME", self.0.join("config-home"))
                .env("XDG_DATA_DIRS", self.0.join("system"));
            let (code, log) = self.finish(command);
            assert_eq!(code, 0, "{task}: {log}");
            let results: Vec<_> = log
                .lines()
                .map(|line| line.rsplit(": ").next().unwrap().to_owned())
                .collect();
            results.try_into().unwrap()
        }
    }

    #[test]
    fn a_clean_registration_leaves_nothing_behind() {
        let sandbox = Sandbox::new("xdg-clean");
        sandbox.put(SETTINGS, "{}");
        assert_eq!(sandbox.maintain("--unregister-protocols"), ["NotOwned"; 2]);
        assert_eq!(sandbox.get(LIST), None);

        assert_eq!(sandbox.maintain("--register-protocols"), ["CompanionCurrent"; 2]);
        for (entry, scheme) in [(OPEN_ENTRY, "creatorcrate-open"), (SOCIAL_ENTRY, "creatorcrate-social")] {
            let contents = sandbox.get(entry).unwrap();
            assert!(contents.contains(&format!("\nExec=\"{PROGRAM}\" %u\n")), "{contents}");
            assert!(contents.contains(&format!("\nMimeType=x-scheme-handler/{scheme};\n")), "{contents}");
            let id = entry.rsplit('/').next().unwrap();
            let default = format!("\nx-scheme-handler/{scheme}={id}\n");
            assert!(sandbox.get(LIST).unwrap().contains(&default));
        }

        assert_eq!(sandbox.maintain("--unregister-protocols"), ["Removed"; 2]);
        assert_eq!(sandbox.get(OPEN_ENTRY), None);
        assert_eq!(sandbox.get(SOCIAL_ENTRY), None);
        assert_eq!(sandbox.get(LIST).as_deref(), Some("[Default Applications]\n"));
        assert_eq!(sandbox.get(SETTINGS).as_deref(), Some("{}"));
        assert!(!sandbox.0.join("home").exists());
    }

    #[test]
    fn other_handlers_and_copies_of_companion_stay() {
        let other = "[Desktop Entry]\nType=Application\nName=Other\nExec=/usr/bin/other %u\n";
        for (taken, kept, results) in [
            ("creatorcrate-open", "creatorcrate-social", ["OtherHandler", "CompanionCurrent"]),
            ("creatorcrate-social", "creatorcrate-open", ["CompanionCurrent", "OtherHandler"]),
        ] {
            let sandbox = Sandbox::new(&format!("xdg-{taken}"));
            sandbox.put(OTHER_ENTRY, other);
            sandbox.maintain("--register-protocols");
            // The other application takes over one protocol.
            let list = |own: &str| {
                format!("[Default Applications]\ntext/plain=editor.desktop\n{own}x-scheme-handler/{taken}=other.desktop\n")
            };
            let id = |entry: &str| entry.rsplit('/').next().unwrap().to_owned();
            let own = if results[0] == "CompanionCurrent" { id(OPEN_ENTRY) } else { id(SOCIAL_ENTRY) };
            sandbox.put(LIST, &list(&format!("x-scheme-handler/{kept}={own}\n")));

            assert_eq!(sandbox.maintain("--unregister-protocols"), ["Removed"; 2]);
            assert_eq!(sandbox.get(LIST), Some(list("")));
            assert_eq!(sandbox.get(OTHER_ENTRY).as_deref(), Some(other));
            assert_eq!(sandbox.get(OPEN_ENTRY), None);
            assert_eq!(sandbox.get(SOCIAL_ENTRY), None);

            // The registration of a Companion elsewhere isn't this one's to remove.
            let copy = "[Desktop Entry]\nType=Application\nExec=/opt/creatorcrate-companion %u\n";
            sandbox.put(OPEN_ENTRY, copy);
            sandbox.put(SOCIAL_ENTRY, copy);
            assert_eq!(sandbox.maintain("--unregister-protocols"), ["NotOwned"; 2]);
            assert_eq!(sandbox.get(OPEN_ENTRY).as_deref(), Some(copy));
            assert_eq!(sandbox.get(SOCIAL_ENTRY).as_deref(), Some(copy));
            assert_eq!(sandbox.get(LIST), Some(list("")));
        }
    }

    #[test]
    fn with_the_package_only_the_list_of_the_user_changes() {
        const PACKAGED_ENTRY: &str = "system/applications/creatorcrate-companion.desktop";
        let sandbox = Sandbox::new("xdg-package");
        let packaged = include_str!("../../installer/linux/creatorcrate-companion.desktop")
            .replace("/usr/bin/creatorcrate-companion", &format!("\"{PROGRAM}\""));
        sandbox.put(PACKAGED_ENTRY, &packaged);
        sandbox.put(SETTINGS, "{}");
        assert_eq!(sandbox.maintain("--unregister-protocols"), ["NotOwned"; 2]);
        assert_eq!(sandbox.get(LIST), None);

        let other = "[Desktop Entry]\nType=Application\nName=Other\nExec=/usr/bin/other %u\n";
        sandbox.put("system/applications/other.desktop", other);
        sandbox.put(LIST, "[Default Applications]\ntext/plain=editor.desktop\nx-scheme-handler/creatorcrate-open=other.desktop\nx-scheme-handler/creatorcrate-social=other.desktop\n");
        assert_eq!(sandbox.maintain("--unregister-protocols"), ["NotOwned"; 2]);
        assert_eq!(sandbox.maintain("--register-protocols"), ["CompanionCurrent"; 2]);
        let list = sandbox.get(LIST).unwrap();
        for scheme in ["creatorcrate-open", "creatorcrate-social"] {
            let default = format!("\nx-scheme-handler/{scheme}=creatorcrate-companion.desktop\n");
            assert!(list.contains(&default), "{list}");
        }
        assert!(!sandbox.0.join("data-home/applications").exists());

        assert_eq!(sandbox.maintain("--unregister-protocols"), ["Removed"; 2]);
        assert_eq!(sandbox.get(LIST).as_deref(), Some("[Default Applications]\ntext/plain=editor.desktop\n"));
        assert_eq!(sandbox.get(PACKAGED_ENTRY), Some(packaged));
        assert_eq!(sandbox.get(SETTINGS).as_deref(), Some("{}"));
        assert!(!sandbox.0.join("home").exists());
    }
}
