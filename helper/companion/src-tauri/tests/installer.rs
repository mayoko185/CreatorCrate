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

/// The part of `[Code]` that belongs to one function.
fn routine(name: &str) -> &'static str {
    let start = SCRIPT.find(&format!("function {name}")).unwrap();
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
    assert!(section("Tasks").unwrap()[0].ends_with("Flags: unchecked"));
}

#[test]
fn only_companion_itself_changes_the_registrations() {
    let own = r#"Filename: "{app}\{#MyAppExeName}"; Parameters: "#;
    let run = section("Run").unwrap();
    assert_eq!(run.len(), 1);
    assert!(run[0].starts_with(&format!(r#"{own}"--register-protocols"; Flags: runhidden;"#)));
    let uninstall = section("UninstallRun").unwrap();
    assert_eq!(uninstall.len(), 1);
    assert!(uninstall[0].starts_with(&format!(r#"{own}"--unregister-protocols"; Flags: runhidden; RunOnceId: "#)));

    for name in ["Registry", "INI", "InstallDelete", "UninstallDelete", "Dirs"] {
        assert_eq!(section(name), None, "{name}");
    }
    let code = section("Code").unwrap().join("\n");
    for forbidden in [
        "RegWrite",
        "RegDelete",
        "DeleteFile",
        "DelTree",
        "SaveString",
        "creatorcrate-open",
        "creatorcrate-social",
        "SocialPreparation",
        "OpenLocally",
        r"Software\Classes",
    ] {
        assert!(!code.contains(forbidden), "{forbidden}");
    }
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
    assert_eq!(setup("RestartApplications"), Some("no"));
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
