; Inno Setup script for CreatorCrate Companion on Windows x64.
;
; Installs for the current user only: files go to
; %LOCALAPPDATA%\Programs\CreatorCrate\Companion, and nothing needs administrator rights.
;
; Compile it with build-installer.ps1, which builds and checks the program and passes the
; version and the folders below.
;
; Companion itself decides what happens to the creatorcrate-open:// and
; creatorcrate-social:// registrations, see maintenance.rs. This script must not touch them.
; It also has nothing to do with the older "CreatorCrate Open Locally" helper, which has an
; AppId and a folder of its own and may stay installed.

#if Ver < EncodeVer(6, 3, 0)
  #error Inno Setup 6.3 or later is required.
#endif
#ifndef MyAppVersion
  #error MyAppVersion is missing. Use build-installer.ps1.
#endif
#ifndef StagingDir
  #error StagingDir is missing. Use build-installer.ps1.
#endif
#ifndef InstallerOutputDir
  #error InstallerOutputDir is missing. Use build-installer.ps1.
#endif

#define MyAppName "CreatorCrate Companion"
#define MyAppPublisher "CreatorCrate"
#define MyAppExeName "creatorcrate-companion.exe"
; Never change this: it is how a later version finds this one.
#define MyAppId "{{CA4A10B4-166B-4012-B63B-32FC00819D40}"
; tauri-plugin-single-instance holds it while Companion is running. The first part is the
; identifier in tauri.conf.json.
#define CompanionMutex "app.creatorcrate.companion-sim"

[Setup]
AppId={#MyAppId}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
VersionInfoVersion={#MyAppVersion}
DefaultDirName={localappdata}\Programs\CreatorCrate\Companion
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.14393
OutputDir={#InstallerOutputDir}
OutputBaseFilename=CreatorCrate.Companion-{#MyAppVersion}-x64-Setup
Compression=lzma2
SolidCompression=yes
; Otherwise the time zone of the computer that compiles this would make a difference.
TimeStampsInUTC=yes
SetupIconFile=..\src-tauri\icons\icon.ico
UninstallDisplayName={#MyAppName}
UninstallDisplayIcon={app}\{#MyAppExeName}
; Closes only Companion before replacing it. It isn't started again, because the link that it
; was started with may only be used once. There is no AppMutex, because Setup would then ask
; the user to close Companion instead of doing it. InitializeUninstall uses the mutex.
CloseApplications=yes
CloseApplicationsFilter={#MyAppExeName}
RestartApplications=no

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#StagingDir}\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

; Also runs when the same version is repaired. The log of Setup has the exit code.
[Run]
Filename: "{app}\{#MyAppExeName}"; Parameters: "--register-protocols"; Flags: runhidden; StatusMsg: "Registering CreatorCrate links..."

; Runs before the program is deleted. Leaves the registrations of other programs alone and gives
; the links back to the older helper if that is still installed.
[UninstallRun]
Filename: "{app}\{#MyAppExeName}"; Parameters: "--unregister-protocols"; Flags: runhidden; RunOnceId: "UnregisterCompanionProtocols"

[Code]
const
  UninstallRegistryPath = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\';
  WebView2ClientKey = 'Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}';
  WebView2DownloadPage = 'https://developer.microsoft.com/microsoft-edge/webview2/#download';

function GetCompanionUninstallKey: String;
begin
  { MyAppId starts with "{{" so ExpandConstant returns the literal braced AppId. }
  Result := UninstallRegistryPath + ExpandConstant('{#MyAppId}') + '_is1';
end;

{ Whether Setup may go on. Only a newer version that is certainly recognized stops it, so that
  damaged version information can be repaired. }
function CheckInstalledVersion: Boolean;
var
  CandidateVersion: Int64;
  InstalledVersion: Int64;
  InstalledText: String;
begin
  Result := True;

  if not StrToVersion('{#MyAppVersion}', CandidateVersion) then
  begin
    Log('The version of this setup is malformed; setup cannot continue.');
    SuppressibleMsgBox(
      'This CreatorCrate Companion setup has invalid version information and cannot continue.',
      mbCriticalError, MB_OK, IDOK);
    Result := False;
    Exit;
  end;

  if not RegQueryStringValue(HKCU, GetCompanionUninstallKey, 'DisplayVersion', InstalledText) then
  begin
    Log('No installed version of CreatorCrate Companion was found; allowing setup.');
    Exit;
  end;

  if not StrToVersion(Trim(InstalledText), InstalledVersion) then
  begin
    Log(Format('The installed version "%s" is malformed; allowing repair.', [InstalledText]));
    Exit;
  end;

  if ComparePackedVersion(InstalledVersion, CandidateVersion) > 0 then
  begin
    Log(Format('Blocking downgrade from version %s to %s.', [InstalledText, '{#MyAppVersion}']));
    SuppressibleMsgBox(
      'A newer version of CreatorCrate Companion is already installed. This older setup cannot continue.',
      mbCriticalError, MB_OK, IDOK);
    Result := False;
    Exit;
  end;

  Log(Format('Installed version %s is not newer than %s; allowing setup.', [InstalledText, '{#MyAppVersion}']));
end;

function HasWebView2Version(const RootKey: Integer; const KeyPrefix: String): Boolean;
var
  Version: String;
begin
  Result := RegQueryStringValue(RootKey, KeyPrefix + WebView2ClientKey, 'pv', Version) and
    (Version <> '') and (Version <> '0.0.0.0');
end;

{ The Evergreen runtime is installed for all users, in the 32-bit part of the registry, or for
  the current user. }
function IsWebView2Installed: Boolean;
begin
  Result := HasWebView2Version(HKLM32, 'SOFTWARE\') or HasWebView2Version(HKCU, 'Software\');
end;

procedure CheckWebView2;
var
  ErrorCode: Integer;
begin
  if IsWebView2Installed then
    Exit;

  Log('The WebView2 Evergreen Runtime was not found.');
  if SuppressibleMsgBox(
    'CreatorCrate Companion needs the Microsoft Edge WebView2 Runtime, which is not installed on this computer.' + #13#10#13#10 +
    'Setup can continue, but Companion will not start until you have installed the "Evergreen" version from:' + #13#10 +
    WebView2DownloadPage + #13#10#13#10 +
    'Do you want to open that page now?',
    mbError, MB_YESNO, IDNO) = IDYES then
  begin
    if not ShellExec('open', WebView2DownloadPage, '', '', SW_SHOWNORMAL, ewNoWait, ErrorCode) then
      Log(Format('The download page could not be opened: %d', [ErrorCode]));
  end;
end;

function InitializeSetup: Boolean;
begin
  Result := CheckInstalledVersion;
  if Result then
    CheckWebView2;
end;

{ Uninstalling can't close Companion as Setup does, and Windows can't delete a running program. }
function InitializeUninstall: Boolean;
begin
  Result := True;
  while CheckForMutexes('{#CompanionMutex}') do
  begin
    if SuppressibleMsgBox(
      'CreatorCrate Companion is still running. Close all of its windows, then choose Retry.',
      mbError, MB_RETRYCANCEL, IDCANCEL) <> IDRETRY then
    begin
      Log('CreatorCrate Companion is still running; uninstall cancelled.');
      Result := False;
      Exit;
    end;
  end;
end;
