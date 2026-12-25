//! What the installer for Windows promises, checked in its source files.

const SCRIPT: &str = include_str!("../../installer/CreatorCrate.Companion.iss");
const BUILD: &str = include_str!("../../installer/build-installer.ps1");
const IGNORED: &str = include_str!("../../.gitignore");
const TAURI: &str = include_str!("../tauri.conf.json");
const LEGACY_APP_ID: &str = "8F1D5C4E-6A2B-4E9D-9C3F-7B0A2E5D1C84";

/// The lines of a section without comments. `None` if there is no such section.
fn section(name: &str) -> Option<Vec<&'static str>> {
    let mut lines = SCRIPT.lines().map(str::trim);
    lines.find(|line| *line == format!("[{name}]"))?;
    let ends = |line: &str| line.starts_with('[') && line.ends_with(']');
    let lines = lines.take_while(|line| !ends(line));
    Some(lines.filter(|line| !line.is_empty() && !line.starts_with(';')).collect())
}

/// A directive in `[Setup]`.
fn setup(name: &str) -> Option<&'static str> {
    let mut values = section("Setup")?
        .into_iter()
        .filter_map(|line| line.split_once('='))
        .filter(|(found, _)| *found == name)
        .map(|(_, value)| value);
    let value = values.next();
    assert_eq!(values.next(), None, "{name} is there twice");
    value
}

fn define(name: &str) -> &'static str {
    SCRIPT
        .lines()
        .find_map(|line| line.strip_prefix(&format!("#define {name} ")))
        .unwrap()
        .trim_matches('"')
}

fn tauri() -> serde_json::Value {
    serde_json::from_str(TAURI).unwrap()
}

/// The entry of a section with this name or these parameters.
fn entry(section_name: &str, start: &str) -> &'static str {
    let entries = section(section_name).unwrap();
    let mut found = entries.into_iter().filter(|line| line.contains(start));
    let entry = found.next().unwrap_or_else(|| panic!("no {start} in [{section_name}]"));
    assert_eq!(found.next(), None, "{start} is there twice");
    entry
}

/// A parameter of an entry. No value has a semicolon in it.
fn parameter<'a>(entry: &'a str, name: &str) -> Option<&'a str> {
    let mut parameters = entry.split(';').filter_map(|part| part.trim().split_once(": "));
    parameters.find(|(found, _)| *found == name).map(|(_, value)| value)
}

/// The part of `[Code]` that belongs to one function or procedure.
fn routine(name: &str) -> &'static str {
    let start = ["function", "procedure"]
        .iter()
        .find_map(|kind| SCRIPT.find(&format!("\n{kind} {name}")))
        .unwrap();
    let end = SCRIPT[start..].find("\nend;").unwrap();
    &SCRIPT[start..start + end]
}

#[test]
fn it_is_an_application_of_its_own() {
    assert_eq!(setup("AppId"), Some("{#MyAppId}"));
    let id = define("MyAppId");
    let id = id.strip_prefix("{{").and_then(|id| id.strip_suffix('}')).unwrap();
    let groups: Vec<_> = id.split('-').map(str::len).collect();
    assert_eq!(groups, [8, 4, 4, 4, 12]);
    assert!(id.chars().all(|it| it == '-' || it.is_ascii_hexdigit()));
    assert!(!SCRIPT.to_uppercase().contains(LEGACY_APP_ID));
    assert_eq!(setup("AppName"), Some("{#MyAppName}"));
    assert_eq!(define("MyAppName"), "CreatorCrate Companion");
    assert_eq!(define("MyAppName"), tauri()["productName"]);
    assert_eq!(
        setup("DefaultDirName"),
        Some(r"{localappdata}\Programs\CreatorCrate\Companion")
    );
}

#[test]
fn the_version_has_a_single_source() {
    // Tauri uses the one in Cargo.toml if its own configuration has none.
    let version = tauri().get("version").cloned();
    assert!(version.is_none_or(|version| version == env!("CARGO_PKG_VERSION")));
    assert_eq!(setup("AppVersion"), Some("{#MyAppVersion}"));
    assert_eq!(setup("VersionInfoVersion"), Some("{#MyAppVersion}"));
    assert!(setup("OutputBaseFilename").unwrap().contains("{#MyAppVersion}"));
    for text in [SCRIPT, BUILD] {
        assert!(!text.contains(env!("CARGO_PKG_VERSION")));
    }
    assert!(!SCRIPT.contains("#define MyAppVersion"));
    assert!(BUILD.contains("$version = $package.version"));
    assert!(BUILD.contains("\"/DMyAppVersion=$version\""));
}

#[test]
fn it_installs_for_the_current_user_on_x64() {
    assert_eq!(setup("PrivilegesRequired"), Some("lowest"));
    assert_eq!(setup("PrivilegesRequiredOverridesAllowed"), None);
    assert_eq!(setup("ArchitecturesAllowed"), Some("x64compatible"));
    assert_eq!(setup("ArchitecturesInstallIn64BitMode"), Some("x64compatible"));
    let icons = section("Icons").unwrap();
    assert_eq!(icons.len(), 2);
    assert!(icons[0].starts_with(r#"Name: "{autoprograms}\"#) && !icons[0].contains("Tasks:"));
    assert!(icons[1].starts_with(r#"Name: "{autodesktop}\"#) && icons[1].ends_with("Tasks: desktopicon"));
    assert_eq!(parameter(entry("Tasks", r#""desktopicon""#), "Flags"), Some("unchecked"));
}

/// The size of a PNG file, from its first chunk.
fn png_size(path: &std::path::Path) -> (u32, u32) {
    let bytes = std::fs::read(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"), "{}", path.display());
    let number = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
    (number(16), number(20))
}

#[test]
fn it_is_dark_and_has_a_picture_for_every_scale() {
    // Anything else than Inno Setup's own dark style would also ignore contrast themes.
    assert_eq!(setup("WizardStyle"), Some("modern dark"));
    assert_eq!(setup("WizardStyleFile"), None);
    assert!(!SCRIPT.to_lowercase().contains(".dll") && !SCRIPT.contains("external '"));

    // Setup neither shrinks nor enlarges them, so they need exactly the sizes in its help.
    assert_eq!(setup("WizardImageStretch"), Some("no"));
    assert_eq!(setup("WizardSmallImageBackColor"), Some("none"));
    let sidebar = [(202, 386), (269, 515), (336, 643), (403, 772), (430, 824), (498, 953), (534, 1022)];
    let header = [58, 77, 97, 116, 124, 143, 159].map(|side| (side, side));
    let installer = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../installer");
    for (directive, name, sizes) in [
        ("WizardImageFile", "sidebar", sidebar),
        ("WizardSmallImageFile", "header", header),
    ] {
        let files: Vec<_> = setup(directive).unwrap().split(',').collect();
        let expected = [100, 125, 150, 175, 200, 225, 250];
        assert_eq!(files, expected.map(|scale| format!(r"branding\{name}-{scale}.png")));
        let found: Vec<_> =
            files.iter().map(|file| png_size(&installer.join(file.replace('\\', "/")))).collect();
        assert_eq!(found, sizes, "{directive}");
        assert!(BUILD.contains(&format!("\"{name}-$scale.png\"")));
    }
    assert!(BUILD.contains("foreach ($scale in 100, 125, 150, 175, 200, 225, 250)"));
}

const PROGRAM: &str = r#""{app}\{#MyAppExeName}""#;

#[test]
fn each_protocol_is_a_task_of_its_own() {
    let protocols = [
        ("register_open", "creatorcrate-open://", r#""--register-open-protocol""#),
        ("register_social", "creatorcrate-social://", r#""--register-social-protocol""#),
    ];
    assert_eq!(section("Tasks").unwrap().len(), protocols.len() + 1);
    let run = section("Run").unwrap();
    assert_eq!(run.len(), protocols.len() + 1);
    for (index, (task, scheme, argument)) in protocols.into_iter().enumerate() {
        let offered = entry("Tasks", &format!("Name: \"{task}\""));
        assert!(parameter(offered, "Description").unwrap().contains(scheme));
        // Without flags it is checked.
        assert_eq!(parameter(offered, "Flags"), None);

        // Companion refuses more than one argument. Without `nowait`, Setup waits for each.
        assert_eq!(parameter(run[index], "Filename"), Some(PROGRAM));
        assert_eq!(parameter(run[index], "Parameters"), Some(argument));
        assert_eq!(parameter(run[index], "Flags"), Some("runhidden"));
        assert_eq!(parameter(run[index], "Tasks"), Some(task));
        assert_eq!(parameter(run[index], "Check"), None);
    }
}

#[test]
fn only_companion_itself_changes_the_registrations() {
    let uninstall = section("UninstallRun").unwrap();
    assert_eq!(uninstall.len(), 1);
    assert_eq!(parameter(uninstall[0], "Filename"), Some(PROGRAM));
    assert_eq!(parameter(uninstall[0], "Parameters"), Some(r#""--unregister-protocols""#));
    assert_eq!(parameter(uninstall[0], "Flags"), Some("runhidden"));
    // Whatever was checked: Companion only removes what is its own.
    assert_eq!(parameter(uninstall[0], "Tasks"), None);

    for name in ["Registry", "INI", "InstallDelete", "UninstallDelete", "Dirs"] {
        assert_eq!(section(name), None, "{name}");
    }
    let code = section("Code").unwrap().join("\n");
    for forbidden in [
        "RegWrite",
        "RegDelete",
        "SetPreviousData",
        "DeleteFile",
        "DelTree",
        "SaveString",
        "SocialPreparation",
        "OpenLocally",
    ] {
        assert!(!code.contains(forbidden), "{forbidden}");
    }
    assert_eq!(code.matches(r"Software\Classes").count(), 1);
    assert!(routine("HasOtherHandler").contains(r"'Software\Classes\' + Scheme + '\shell\open\command'"));
}

/// Versions without the two tasks registered both protocols unasked. Setup records every task it
/// offered in one of two lists, so a version with them is recognized even if neither was checked,
/// and nothing else has to be stored for that.
#[test]
fn the_first_update_with_these_tasks_leaves_other_handlers_alone() {
    assert_eq!(setup("UsePreviousTasks"), Some("yes"));
    let offered = routine("WasTaskOffered");
    for list in ["'Inno Setup: Selected Tasks'", "'Inno Setup: Deselected Tasks'"] {
        assert!(offered.contains(&format!("HKCU, GetCompanionUninstallKey, {list}")), "{list}");
    }

    // Once, when the page is shown for the first time. Going back to it changes nothing.
    let page = routine("CurPageChanged");
    let (once, rest) = page.split_once("AreTasksAdjusted := True;").unwrap();
    assert!(once.contains("if (CurPageID <> wpSelectTasks) or AreTasksAdjusted then\n    Exit;"));
    // Not when nothing is installed, and not when /TASKS says everything.
    let (fresh, rest) = rest.split_once("if not RegKeyExists(HKCU, GetCompanionUninstallKey) then\n    Exit;").unwrap();
    let (explicit, rest) = rest.split_once("if ExpandConstant('{param:TASKS|?}') <> '?' then\n    Exit;").unwrap();
    assert!(!fresh.contains("LeaveOtherHandler") && !explicit.contains("LeaveOtherHandler"));
    assert!(rest.contains("LeaveOtherHandler('register_open', 'creatorcrate-open');"));
    assert!(rest.contains("LeaveOtherHandler('register_social', 'creatorcrate-social');"));
    // Silent setups are treated alike.
    assert!(!page.contains("WizardSilent"));

    // It only ever unchecks, and only what neither the user nor /MERGETASKS has decided.
    let leave = routine("LeaveOtherHandler");
    let (decided, rest) = leave.split_once("Exit;").unwrap();
    assert!(decided.contains(
        "if WasTaskOffered(Task) or ListsTask(ExpandConstant('{param:MERGETASKS|}'), Task) then"
    ));
    assert!(rest.contains("if HasOtherHandler(Scheme) then"));
    assert!(rest.contains("WizardSelectTasks('!' + Task);"));
    assert_eq!(SCRIPT.matches("WizardSelectTasks(").count(), 1);

    let other = routine("HasOtherHandler");
    assert!(other.contains("(Trim(Command) = '')"));
    for folder in ["WizardDirValue", "Folder"] {
        let own = format!("CommandStarts(Command, AddBackslash({folder}) + '{{#MyAppExeName}}')");
        assert!(other.contains(&own), "{folder}");
    }
    assert!(other.contains("GetCompanionUninstallKey, 'InstallLocation', Folder"));
    let starts = routine("CommandStarts");
    assert_eq!(starts.matches("CompareText(").count(), 2);
}

#[test]
fn companion_is_offered_after_an_installation_or_update_only() {
    assert_eq!(setup("RestartApplications"), Some("no"));
    let run = section("Run").unwrap();
    // After the registrations.
    let launch = *run.last().unwrap();
    assert_eq!(parameter(launch, "Filename"), Some(PROGRAM));
    assert_eq!(parameter(launch, "Parameters"), None);
    assert_eq!(parameter(launch, "Flags"), Some("nowait postinstall skipifsilent"));
    assert_eq!(parameter(launch, "Check"), Some("ShouldOfferLaunch"));
    assert_eq!(parameter(launch, "Tasks"), None);
    assert!(routine("ShouldOfferLaunch").contains(
        "Result := not WizardSilent and not IsSameVersionRepair and IsWebView2Installed;"
    ));
    // Before the installation, because Setup then records its own version.
    let same = "IsSameVersionRepair := ComparePackedVersion(InstalledVersion, CandidateVersion) = 0;";
    assert!(routine("CheckInstalledVersion").contains(same));
    assert_eq!(SCRIPT.matches("IsSameVersionRepair :=").count(), 1);
}

#[test]
fn only_a_recognized_newer_version_stops_setup() {
    let check = routine("CheckInstalledVersion");
    let blocks = |text: &str| text.contains("Result := False;");
    // First its own version, then a missing and a malformed one, then the comparison.
    let (own, rest) = check.split_once("if not RegQueryStringValue(HKCU, GetCompanionUninstallKey, 'DisplayVersion'").unwrap();
    let (missing, rest) = rest.split_once("if not StrToVersion(Trim(InstalledText), InstalledVersion)").unwrap();
    let (malformed, rest) = rest.split_once("if ComparePackedVersion(InstalledVersion, CandidateVersion) > 0 then").unwrap();
    let (newer, same) = rest.split_once("  end;").unwrap();
    assert!(blocks(own) && blocks(newer));
    assert!(!blocks(missing) && !blocks(malformed) && !blocks(same));
    assert!(missing.contains("Exit;") && malformed.contains("Exit;"));
    assert!(routine("InitializeSetup").contains("Result := CheckInstalledVersion;"));
    assert!(routine("GetCompanionUninstallKey").contains("{#MyAppId}"));
}

#[test]
fn a_missing_webview2_runtime_is_explained_without_stopping_setup() {
    assert!(SCRIPT.contains(r"Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"));
    let check = routine("IsWebView2Installed");
    assert!(check.contains("HKLM32") && check.contains("HKCU"));
    assert!(routine("HasWebView2Version").contains("'0.0.0.0'"));
    assert!(SCRIPT.contains("https://developer.microsoft.com/microsoft-edge/webview2/"));
    let start = routine("InitializeSetup");
    assert!(start.contains("CheckWebView2;") && !start.contains(":= CheckWebView2"));
}

#[test]
fn a_running_companion_is_closed_by_setup_and_noticed_by_uninstall() {
    assert_eq!(setup("CloseApplications"), Some("yes"));
    assert_eq!(setup("CloseApplicationsFilter"), Some("{#MyAppExeName}"));
    assert_eq!(setup("AppMutex"), None);
    // `tauri-plugin-single-instance` names it like this.
    let identifier = tauri()["identifier"].as_str().unwrap().to_owned();
    assert_eq!(define("CompanionMutex"), format!("{identifier}-sim"));
    assert!(routine("InitializeUninstall").contains("CheckForMutexes('{#CompanionMutex}')"));
}

#[test]
fn nothing_depends_on_the_computer_it_was_written_on() {
    for (name, text) in [("script", SCRIPT), ("build", BUILD)] {
        assert!(text.is_ascii(), "{name}: Windows PowerShell would misread it");
        let bytes = text.as_bytes();
        for drive in bytes.windows(3).filter(|it| it[1..] == *b":\\") {
            assert!(!drive[0].is_ascii_alphabetic(), "{name} has an absolute path");
        }
        for forbidden in [r"Users\", "test-results", "_toolchain"] {
            assert!(!text.contains(forbidden), "{name}: {forbidden}");
        }
    }
    for (directive, value) in [
        ("OutputDir", "{#InstallerOutputDir}"),
        ("SetupIconFile", r"..\src-tauri\icons\icon.ico"),
    ] {
        assert_eq!(setup(directive), Some(value));
    }
    let files = section("Files").unwrap();
    assert_eq!(
        files,
        [r#"Source: "{#StagingDir}\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion"#]
    );
}

#[test]
fn what_is_built_stays_out_of_git_and_the_published_downloads() {
    let ignored: Vec<_> = IGNORED.lines().collect();
    for entry in ["dist/", "installer/Output/", "installer/*.exe", "*.deb", "target/"] {
        assert!(ignored.contains(&entry), "{entry}");
    }
    for folder in [r"'dist\installer'", r"'dist\staging'"] {
        assert!(BUILD.contains(&format!("(Join-Path $companionRoot {folder})")), "{folder}");
    }
    assert!(BUILD.contains("Join-Path $repositoryRoot 'downloads'"));
    for flag in ["'--locked'", "'--offline'", "'--release'"] {
        assert!(BUILD.contains(flag), "{flag}");
    }
}
