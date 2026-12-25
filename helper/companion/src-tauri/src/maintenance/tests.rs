use super::*;
use crate::diagnostics::logged;

fn arguments(arguments: &[&str]) -> Option<Result<Task, InvalidArguments>> {
    let arguments: Vec<_> = arguments.iter().map(OsString::from).collect();
    from_arguments(&arguments)
}

#[test]
fn each_task_has_exactly_one_spelling() {
    assert_eq!(arguments(&["--register-protocols"]), Some(Ok(Task::Register)));
    assert_eq!(arguments(&["--unregister-protocols"]), Some(Ok(Task::Unregister)));
    for (argument, kind) in [
        ("--register-open-protocol", Kind::OpenLocally),
        ("--register-social-protocol", Kind::SocialPoster),
    ] {
        assert_eq!(arguments(&[argument]), Some(Ok(Task::RegisterOnly(kind))));
    }
    for refused in [
        "--register",
        "--unregister",
        "--register-social",
        "--register-protocol",
        "--register-protocols=1",
        "--register-protocols ",
        "--Register-Protocols",
        "--UNREGISTER-PROTOCOLS",
        "--register-open",
        "--register-open-protocols",
        "--register-open-protocol=1",
        "--register-social-protocols",
        "--register-social-protocol ",
        "--Register-Open-Protocol",
        // Unregistering is always for both.
        "--unregister-open-protocol",
        "--unregister-social-protocol",
    ] {
        assert_eq!(arguments(&[refused]), Some(Err(InvalidArguments)), "{refused}");
    }
}

#[test]
fn a_task_with_anything_else_is_refused() {
    let link = "creatorcrate-open://open?path=D%3A%5CA";
    for refused in [
        &["--register-protocols", "--unregister-protocols"][..],
        &["--register-protocols", "--register-protocols"],
        &["--register-protocols", ""],
        &["--unregister-protocols", "--quiet"],
        &["--quiet", "--unregister-protocols"],
        &["--register-protocols", link],
        &["--register-open-protocol", "--register-social-protocol"],
        &["--register-social-protocol", "--register-open-protocol"],
        &["--register-open-protocol", "--register-open-protocol"],
        &["--register-open-protocol", "--register-protocols"],
        &["--register-social-protocol", "--unregister-protocols"],
        &["--register-open-protocol", "extra"],
        &["", "--register-social-protocol"],
        &["--register-open-protocol", link],
        &[link, "--register-social-protocol"],
        // What a link with a quotation mark in it would turn into.
        &[link, "--unregister-protocols"],
        &[link, "--unregister-protocols", ""],
    ] {
        assert_eq!(arguments(refused), Some(Err(InvalidArguments)), "{refused:?}");
    }
}

#[test]
fn ordinary_launches_and_links_are_none_of_its_business() {
    for ordinary in [
        &[][..],
        &[""],
        &["creatorcrate-open://open?path=D%3A%5CA"],
        &["creatorcrate-social://prepare?origin=https%3A%2F%2Fcc.example&token=x"],
        &["creatorcrate-open://open?path=--register-protocols"],
        &["creatorcrate-social://prepare?origin=--register-social-protocol"],
        &["creatorcrate-open://open?a=1", "creatorcrate-social://prepare?b=2"],
        &["register-protocols"],
        &["-register-protocols"],
        &["register-open-protocol"],
        &["--other"],
        &[r"C:\--register-protocols"],
    ] {
        assert_eq!(arguments(ordinary), None, "{ordinary:?}");
    }
}

#[test]
fn a_registration_out_of_reach_is_a_failure() {
    for task in [
        Task::Register,
        Task::RegisterOnly(Kind::OpenLocally),
        Task::RegisterOnly(Kind::SocialPoster),
        Task::Unregister,
    ] {
        assert_eq!(run(task, &Store::Refused), Exit::Failed);
        // That of the computer the tests run on.
        assert_eq!(run(task, &Store::CurrentUser), Exit::Failed);
    }
    for scheme in ["creatorcrate-open", "creatorcrate-social"] {
        let line = format!("maintenance of {scheme} failed: PermissionDenied");
        assert!(logged().contains(&line), "{scheme}");
    }
}

/// How Companion and the older helper get along on one computer. The registry is a file and
/// the programs are in a temporary directory.
#[cfg(windows)]
mod coexistence {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::PathBuf;

    use super::*;
    use crate::local_settings;
    use crate::open_locally::handler::windows::{Hive, Registry, RegistryFile};
    use crate::test_dir::TempDir;

    const RECORD: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{8F1D5C4E-6A2B-4E9D-9C3F-7B0A2E5D1C84}_is1";
    const TRUST: &str = r"Software\CreatorCrate\SocialPreparation";
    const OTHER_COMPANION: &str = r"D:\Portable\creatorcrate-companion.exe";
    const OTHER_APPLICATION: &str = r"C:\Program Files\Other\other.exe";

    struct Computer {
        dir: TempDir,
        registry: RegistryFile,
    }

    impl Computer {
        /// Holds what the user allowed the older helper, and something unrelated.
        fn new(name: &str) -> Self {
            let dir = TempDir::new(name);
            let registry = RegistryFile(dir.path().join("registry.json"));
            for (key, name, value) in [
                (format!(r"{TRUST}\TrustedOrigins"), "https://cc.example", "https://cc.example"),
                (format!(r"{TRUST}\TrustedMediaRoots"), "0A1B", "https://cc.example\u{1f}D:\\Media"),
                (r"Software\Classes\creatorcrate-other".into(), "", "keep"),
                (r"Software\Classes\creatorcrate-open2\shell".into(), "", "keep"),
            ] {
                registry.set(&key, name, value).unwrap();
            }
            Self { dir, registry }
        }

        fn store(&self) -> Store {
            Store::StandIn(self.dir.path().to_owned())
        }

        fn run(&self, task: Task) {
            let before = self.others();
            assert_eq!(run(task, &self.store()), Exit::Done);
            assert_eq!(self.others(), before, "{task:?} changed something else");
        }

        fn values(&self) -> BTreeMap<String, String> {
            serde_json::from_slice(&fs::read(&self.registry.0).unwrap()).unwrap()
        }

        /// Everything except the registrations of the two protocols.
        fn others(&self) -> BTreeMap<String, String> {
            let mut values = self.values();
            values.retain(|id, _| !Kind::ALL.into_iter().any(|kind| is_of(kind, id)));
            values
        }

        fn registration(&self, kind: Kind) -> BTreeMap<String, String> {
            let mut values = self.values();
            values.retain(|id, _| is_of(kind, id));
            values
        }

        fn status(&self, kind: Kind) -> HandlerStatus {
            self.store().handler(kind).unwrap().inspect().unwrap().status
        }

        fn command(&self, kind: Kind) -> Option<String> {
            self.registry.get(Hive::CurrentUser, &command_key(kind), "").unwrap()
        }

        fn legacy_folder(&self) -> PathBuf {
            self.dir.path().join(r"local-app-data\Programs\CreatorCrate\OpenLocally")
        }

        fn legacy_command(&self) -> String {
            format!(r#""{}\OpenLocally.exe" "%1""#, self.legacy_folder().display())
        }

        /// Installs or repairs version 1.3.1 as `CreatorCrate.OpenLocally.iss` does, including
        /// what `--register` and `--register-social` write.
        fn install_legacy(&self) {
            let folder = self.legacy_folder();
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("OpenLocally.exe"), b"").unwrap();
            let location = format!(r"{}\", folder.display());
            self.registry.set(RECORD, "InstallLocation", &location).unwrap();
            self.registry.set(RECORD, "DisplayVersion", "1.3.1").unwrap();
            for (kind, description) in [
                (Kind::OpenLocally, "URL:CreatorCrate Open Locally"),
                (Kind::SocialPoster, "URL:CreatorCrate Social Preparation"),
            ] {
                self.registry.set(&class(kind), "", description).unwrap();
                self.registry.set(&class(kind), "URL Protocol", "").unwrap();
                self.registry.set(&command_key(kind), "", &self.legacy_command()).unwrap();
            }
        }

        /// Lets one protocol be in this state, whatever it was before.
        fn put(&self, kind: Kind, status: HandlerStatus) {
            self.registry.delete_tree(&class(kind)).unwrap();
            let own = std::env::current_exe().unwrap();
            let program = match status {
                HandlerStatus::Unregistered => return,
                HandlerStatus::CompanionCurrent => own,
                HandlerStatus::CompanionOtherPath => OTHER_COMPANION.into(),
                HandlerStatus::LegacyOpenLocally => self.legacy_folder().join("OpenLocally.exe"),
                HandlerStatus::OtherHandler => OTHER_APPLICATION.into(),
            };
            self.take_over(kind, program.to_str().unwrap());
            assert_eq!(self.status(kind), status);
        }

        /// `--unregister` and `--unregister-social` remove a registration only if its command
        /// is exactly their own, in any case. Then the files and the record go.
        fn uninstall_legacy(&self) {
            for kind in Kind::ALL {
                let own = self.legacy_command();
                if self.command(kind).is_some_and(|command| command.eq_ignore_ascii_case(&own)) {
                    self.registry.delete_tree(&class(kind)).unwrap();
                }
            }
            fs::remove_dir_all(self.legacy_folder()).unwrap();
            self.registry.delete_tree(RECORD).unwrap();
        }

        /// Another application, or Companion in another folder, takes over.
        fn take_over(&self, kind: Kind, program: &str) {
            self.registry.set(&class(kind), "URL Protocol", "").unwrap();
            let command = format!(r#""{program}" "%1""#);
            self.registry.set(&command_key(kind), "", &command).unwrap();
        }

        fn assert_both(&self, status: HandlerStatus) {
            for kind in Kind::ALL {
                assert_eq!(self.status(kind), status, "{kind:?}");
            }
        }

        fn assert_companion(&self) {
            self.assert_both(HandlerStatus::CompanionCurrent);
            let own = std::env::current_exe().unwrap();
            for kind in Kind::ALL {
                let command = format!(r#""{}" "%1""#, own.display());
                assert_eq!(self.command(kind), Some(command), "{kind:?}");
            }
        }

        fn assert_nothing_registered(&self) {
            self.assert_both(HandlerStatus::Unregistered);
            for kind in Kind::ALL {
                assert_eq!(self.registration(kind), BTreeMap::new(), "{kind:?}");
            }
        }
    }

    fn class(kind: Kind) -> String {
        format!(r"Software\Classes\{}", kind.scheme())
    }

    fn command_key(kind: Kind) -> String {
        format!(r"{}\shell\open\command", class(kind))
    }

    fn is_of(kind: Kind, id: &str) -> bool {
        id.strip_prefix(&format!("HKCU|{}", class(kind)))
            .is_some_and(|rest| rest.starts_with(['|', '\\']))
    }

    #[test]
    fn scenario_1_a_clean_install_registers_both_protocols() {
        let computer = Computer::new("s7-1");
        computer.assert_nothing_registered();
        computer.run(Task::Register);
        computer.assert_companion();

        // Repairing changes nothing.
        let installed = computer.values();
        computer.run(Task::Register);
        assert_eq!(computer.values(), installed);
    }

    #[test]
    fn scenario_2_an_install_beside_the_older_helper_takes_over_both_protocols() {
        let computer = Computer::new("s7-2");
        computer.install_legacy();
        computer.assert_both(HandlerStatus::LegacyOpenLocally);
        // `run` compares the permissions of the older helper and its record.
        computer.run(Task::Register);
        computer.assert_companion();
        assert!(computer.legacy_folder().join("OpenLocally.exe").exists());
    }

    #[test]
    fn scenario_3_uninstalling_the_older_helper_leaves_companion_registered() {
        let computer = Computer::new("s7-3");
        computer.install_legacy();
        computer.run(Task::Register);
        let registered = Kind::ALL.map(|kind| computer.registration(kind));
        computer.uninstall_legacy();
        computer.assert_companion();
        assert_eq!(Kind::ALL.map(|kind| computer.registration(kind)), registered);

        // Then there is nothing left to go back to.
        computer.run(Task::Unregister);
        computer.assert_nothing_registered();
    }

    #[test]
    fn scenario_4_companion_settings_notice_a_repaired_older_helper_and_reclaim() {
        let computer = Computer::new("s7-4");
        computer.install_legacy();
        computer.run(Task::Register);
        computer.install_legacy();

        let shown = |kind, seen| {
            let view = local_settings::handler(&computer.store(), kind, seen);
            serde_json::to_value(view).unwrap()
        };
        for kind in Kind::ALL {
            let view = shown(kind, None);
            assert_eq!(view["status"], "legacyOpenLocally", "{kind:?}");
            assert_eq!(view["program"], "OpenLocally.exe");
        }
        // One protocol at a time.
        let view = shown(Kind::OpenLocally, Some(HandlerStatus::LegacyOpenLocally));
        assert_eq!((&view["status"], &view["result"]["ok"]), (&"companionCurrent".into(), &true.into()));
        assert_eq!(computer.status(Kind::SocialPoster), HandlerStatus::LegacyOpenLocally);
        let view = shown(Kind::SocialPoster, Some(HandlerStatus::LegacyOpenLocally));
        assert_eq!((&view["status"], &view["result"]["ok"]), (&"companionCurrent".into(), &true.into()));
        computer.assert_companion();
    }

    #[test]
    fn scenario_5_an_uninstall_leaves_every_other_handler_alone() {
        let computer = Computer::new("s7-5");
        computer.run(Task::Register);
        computer.install_legacy();
        let before = computer.values();
        computer.run(Task::Unregister);
        assert_eq!(computer.values(), before);
        computer.assert_both(HandlerStatus::LegacyOpenLocally);

        for (program, status) in [
            (OTHER_COMPANION, HandlerStatus::CompanionOtherPath),
            (OTHER_APPLICATION, HandlerStatus::OtherHandler),
        ] {
            computer.run(Task::Register);
            for kind in Kind::ALL {
                computer.take_over(kind, program);
            }
            let before = computer.values();
            computer.run(Task::Unregister);
            assert_eq!(computer.values(), before);
            computer.assert_both(status);
        }

        // Each protocol is decided on its own.
        for (taken, own) in [
            (Kind::OpenLocally, Kind::SocialPoster),
            (Kind::SocialPoster, Kind::OpenLocally),
        ] {
            computer.run(Task::Register);
            computer.take_over(taken, OTHER_APPLICATION);
            let before = computer.registration(taken);
            computer.run(Task::Unregister);
            assert_eq!(computer.registration(taken), before);
            assert_eq!(computer.status(own), HandlerStatus::LegacyOpenLocally);
        }
    }

    #[test]
    fn scenario_6_an_uninstall_beside_the_older_helper_gives_it_both_protocols_back() {
        let computer = Computer::new("s7-6");
        computer.install_legacy();
        computer.run(Task::Register);
        computer.run(Task::Unregister);
        computer.assert_both(HandlerStatus::LegacyOpenLocally);
        for kind in Kind::ALL {
            assert_eq!(computer.command(kind), Some(computer.legacy_command()), "{kind:?}");
        }
        // The older helper recognizes them as its own again.
        computer.uninstall_legacy();
        computer.assert_nothing_registered();
    }

    #[test]
    fn scenario_6_an_unusable_older_helper_gets_nothing_back() {
        let computer = Computer::new("s7-6-unusable");
        let folder = computer.legacy_folder().display().to_string();
        for location in [
            "",
            "OpenLocally",
            r"C:OpenLocally",
            r"\\server\share\OpenLocally\",
            r"\\localhost\C$\OpenLocally\",
            &format!(r"\\?\{folder}"),
            &format!(r"\\.\{folder}"),
            &format!(r"{folder}\..\OpenLocally\"),
            &format!(r"{folder}\OpenLocally.exe"),
            r"C:\Windows\System32\",
            &format!(r"{folder}-missing\"),
        ] {
            // It exists where it is by default, but isn't recorded there.
            computer.install_legacy();
            computer.registry.set(RECORD, "InstallLocation", location).unwrap();
            computer.run(Task::Register);
            computer.run(Task::Unregister);
            computer.assert_nothing_registered();
        }

        // The record is right, but the program is gone, or a folder has its name.
        computer.install_legacy();
        let program = computer.legacy_folder().join("OpenLocally.exe");
        fs::remove_file(&program).unwrap();
        computer.run(Task::Register);
        computer.run(Task::Unregister);
        computer.assert_nothing_registered();
        fs::create_dir(&program).unwrap();
        computer.run(Task::Register);
        computer.run(Task::Unregister);
        computer.assert_nothing_registered();
    }

    #[test]
    fn scenario_7_an_uninstall_without_the_older_helper_leaves_nothing_behind() {
        let computer = Computer::new("s7-7");
        let before = computer.values();
        computer.run(Task::Register);
        computer.run(Task::Unregister);
        computer.assert_nothing_registered();
        assert_eq!(computer.values(), before);

        // Again, with nothing to do.
        computer.run(Task::Unregister);
        assert_eq!(computer.values(), before);
    }

    /// Beside the other one in every state, with and without the older helper, and back again.
    #[test]
    fn one_protocol_is_registered_and_given_back_without_touching_the_other() {
        const STATES: [HandlerStatus; 5] = [
            HandlerStatus::Unregistered,
            HandlerStatus::LegacyOpenLocally,
            HandlerStatus::OtherHandler,
            HandlerStatus::CompanionOtherPath,
            HandlerStatus::CompanionCurrent,
        ];
        let check = |kind, neighbour, beside, legacy: bool| {
            let case = format!("{kind:?} beside {beside:?}, older helper: {legacy}");
            let computer = Computer::new("one-protocol");
            if legacy {
                computer.install_legacy();
            }
            computer.put(neighbour, beside);
            let untouched = computer.registration(neighbour);

            computer.run(Task::RegisterOnly(kind));
            assert_eq!(computer.status(kind), HandlerStatus::CompanionCurrent, "{case}");
            assert_eq!(computer.registration(neighbour), untouched, "{case}");
            let installed = computer.values();
            computer.run(Task::RegisterOnly(kind));
            assert_eq!(computer.values(), installed, "{case}");

            computer.run(Task::Unregister);
            let left = if legacy {
                HandlerStatus::LegacyOpenLocally
            } else {
                HandlerStatus::Unregistered
            };
            assert_eq!(computer.status(kind), left, "{case}");
            if beside == HandlerStatus::CompanionCurrent {
                assert_eq!(computer.status(neighbour), left, "{case}");
            } else {
                assert_eq!(computer.registration(neighbour), untouched, "{case}");
            }
        };
        let [open, social] = Kind::ALL;
        for (kind, neighbour) in [(open, social), (social, open)] {
            for beside in STATES {
                for legacy in [false, true] {
                    check(kind, neighbour, beside, legacy);
                }
            }
        }
    }

    #[test]
    fn registering_one_protocol_after_the_other_is_the_same_as_both() {
        let [both, separately] = ["both", "separately"].map(Computer::new);
        both.run(Task::Register);
        for kind in Kind::ALL {
            separately.run(Task::RegisterOnly(kind));
        }
        separately.assert_companion();
        assert_eq!(separately.values(), both.values());
    }

    #[test]
    fn a_failure_is_reported_and_no_path_is_logged() {
        let computer = Computer::new("s7-Zq9Secret");
        computer.install_legacy();
        computer.run(Task::Register);
        computer.run(Task::Unregister);
        fs::write(&computer.registry.0, b"\xff").unwrap();
        for task in [Task::Register, Task::RegisterOnly(Kind::SocialPoster), Task::Unregister] {
            assert_eq!(run(task, &computer.store()), Exit::Failed);
        }
        assert_eq!(fs::read(&computer.registry.0).unwrap(), b"\xff");
        assert!(logged().iter().all(|line| !line.contains("Zq9Secret")));
        for line in [
            "maintenance registered creatorcrate-open: CompanionCurrent",
            "maintenance unregistered creatorcrate-social: LegacyRestored",
        ] {
            assert!(logged().iter().any(|logged| logged == line), "{line}");
        }
    }
}
