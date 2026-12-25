# CreatorCrate Companion

A desktop application for a CreatorCrate server, version 0.10.0. It shows CreatorCrate in a
window of its own and adds what a browser can't do: opening project folders on this computer,
handing files and texts of a post to other applications, and signing in with a saved login.

Companion is built with Rust and Tauri 2 and uses the WebView of the operating system:

| System | WebView | Package |
| --- | --- | --- |
| Windows x64 | WebView2 | Installer for the current user |
| Linux x64 | WebKitGTK 4.1 | `.deb` for up-to-date Debian 12, Ubuntu 22.04 or later |

macOS isn't supported yet. Companion is a separate product from the older Windows helper in
`helper/windows`, called OpenLocally below.

## Setup and connection

On first launch Companion asks for the install URL, the address of the CreatorCrate server. It
accepts `http://` and `https://` addresses without a user name, path, query or fragment, and
stores them as `scheme://host[:port]`.

If the server can't be reached, or its certificate can't be verified, Companion offers
**Retry** and **Change Install URL**. Certificate errors can't be bypassed. A server with a
private certificate authority works once the operating system trusts that authority.

CreatorCrate's cookies and cache are kept in a WebView profile that only Companion uses.

## Companion Settings

Companion adds **Settings > Companion Settings** to CreatorCrate's own navigation, in both the
desktop and the mobile layout. It opens in the same window. `Ctrl+,` opens it too, also on pages
without that navigation, such as the login page. If the server can't be reached, the recovery
screen shows the install URL, the version and **Reset app**.

Companion Settings shows the install URL and the installed version, and contains the settings for
the features below. Companion doesn't look for updates yet, because CreatorCrate servers don't
offer the necessary information.

## Open locally

Companion opens `creatorcrate-open://` links (version 2) in the file manager: a project folder,
or the folder of a file with that file selected.

- **Windows:** the link names the folder or file. Companion opens it through the Windows Shell.
- **Linux:** add a mapping from the Windows folder in CreatorCrate, such as `D:\Projects`, to
  the folder where the same files are mounted, such as `/mnt/projects`. The file manager has to
  support the D-Bus interface `org.freedesktop.FileManager1`.

## Social Poster

Companion opens `creatorcrate-social://` links (version 2) in a window for each post. There you
publish the post by hand:

- Copy texts to the clipboard, and drag files into the browser or another application.
- Load and save the release link that all platforms of the post share.
- Confirm with **Mark as posted** what you have published. Companion never does so by itself.

Companion asks before it connects to a server for the first time, and before it reads original
files from a folder for that server. If you don't allow the folder, it downloads copies. You
can withdraw both permissions in Companion Settings. Companion never changes original files.

On Windows, Companion imports the permissions of OpenLocally once. It leaves those registry
entries as they are, so that you can go back to OpenLocally.

## Saved login

If the install URL begins with `https://`, Companion offers to save your login after you have
signed in by hand. It never saves one without asking. The login is kept in Windows Credential
Manager or, on Linux, in the Secret Service of your desktop, for example GNOME Keyring. If that
is locked or missing, you sign in by hand as usual.

Companion submits a saved login only once until a login has succeeded, also if you go to other
pages in between. A wrong password is therefore never sent repeatedly. **Forget saved login** in
Companion Settings deletes the login.

After you sign out, automatic sign-in stays off until you have signed in by hand, even if you
restart Companion right away. If `companion.json` can't be replaced at that moment, Companion
notes the logout in a file of its own next to it. It can't remember the logout after a restart if
the whole `config` folder is read-only. The saved login itself stays until you delete it.

How the login is handled:

- Companion reads it natively from the form that you submit on the server's `https://` login
  page, and keeps it in memory until the sign-in has failed or you have decided whether to save it.
- It is saved only in the password storage of the operating system. It never appears in Companion
  Settings, in messages between Companion and its pages, in its files or in diagnostics.
- To sign in, a script fills in and submits CreatorCrate's own form at `/login`, only on exactly
  the configured `https://` address. The CSRF token and the `HttpOnly` session cookie stay with
  the WebView. While this happens, the script and the fields of the form contain the login, so
  the server's login page could read it, as it can when you type it.

## Reset

**Reset app** in Companion Settings:

1. notes that a reset has begun, and stops accepting links,
2. tries to sign you out on the server,
3. closes Social Poster and the CreatorCrate window,
4. deletes the saved logins, including those for earlier install URLs,
5. deletes the settings, permissions, folder mappings, downloads, and CreatorCrate's cookies
   and cache.

If anything can't be deleted, Companion shows **Reset incomplete**, says what is left and doesn't
open CreatorCrate or links until **Retry reset** succeeds, even after a restart. Then setup starts
again. The same applies if:

- a post in Social Poster doesn't end, or one of its windows doesn't close, within a few seconds.
- the list of saved logins that an interrupted reset has to delete can't be read or is damaged.
  Companion then keeps that file, `config/reset-unfinished`, as it is. If retrying doesn't help,
  delete the logins of CreatorCrate Companion in the password storage yourself, then the file, and
  retry.

Of the settings, only the note that the permissions of OpenLocally were imported stays. Without
it, the next launch would import them again. A reset doesn't change which application opens the
links, the server's data or your project files.

## Which application opens the links

Each of the two protocols has a registration of its own for the current user. Companion Settings
shows which application opens the links, and can repair Companion's registration or reclaim the
links from another application. Companion itself never changes that unless you ask for it there.

The Windows installer uses the following commands, which also work by hand. They open no window,
work while Companion is running, and must be the only argument.

| Argument | Effect on both protocols |
| --- | --- |
| `--register-protocols` | Companion opens the links, whatever did so before. |
| `--unregister-protocols` | Ends the registrations of this copy of Companion. Those of other applications, or of Companion in another folder, stay. Whatever opened the links before Companion is only restored in the case described below. |

The exit code is `0` for success, `1` if at least one protocol couldn't be changed, and `2` for
invalid arguments, which change nothing.

### Together with OpenLocally on Windows

Companion and OpenLocally 1.3.1 can be installed side by side. They have different AppIds and
folders, and neither installer removes the other application.

- Installing or repairing Companion makes it open the links.
- Installing or repairing OpenLocally makes that open the links again. Companion Settings shows
  this and offers to reclaim them.
- Uninstalling Companion gives the links it opens back to OpenLocally if that is still
  installed, and otherwise removes the registrations. Links that another application opens
  aren't touched.
- Uninstalling OpenLocally leaves Companion's registrations alone.

## Install and uninstall

### Windows

The installer needs no administrator rights and installs to
`%LOCALAPPDATA%\Programs\CreatorCrate\Companion`. It refuses to replace a newer version. If the
WebView2 Runtime is missing, it says where to get it.

### Debian and Ubuntu

```sh
sudo apt install ./creatorcrate-companion_0.10.0_amd64.deb
```

The package registers Companion for `creatorcrate-open://` and `creatorcrate-social://` with
`/usr/share/applications/creatorcrate-companion.desktop` and changes nothing in your home folder.
Companion Settings recognizes this registration right away.

If another application opens the links, reclaim them in Companion Settings, or run
`creatorcrate-companion --register-protocols` as yourself, without `sudo`. This only makes the
package's desktop entry the default in your `mimeapps.list`, by default in `~/.config`. The
application menu still shows Companion once.

```sh
sudo apt remove creatorcrate-companion
```

This removes Companion from the menu and ends its registration. A default that is left in your
`mimeapps.list` then has no effect. To remove it as well, run
`creatorcrate-companion --unregister-protocols` before you remove the package. As long as the
package is installed, Companion still opens the links after that if no other application does.

A Companion that you built yourself and didn't install from the package has no registration until
you ask for one. It then adds desktop entries to `~/.local/share/applications` that the menu
doesn't show. Run `--unregister-protocols` before you delete that program.

On both systems, uninstalling keeps the data below and saved logins. To delete them, use
**Reset app** first.

## Stored data

Everything except saved logins is kept in one directory:

- Windows: `%LOCALAPPDATA%\app.creatorcrate.companion`
- Linux: `$XDG_DATA_HOME/app.creatorcrate.companion`, by default under `~/.local/share`

| Path | Content |
| --- | --- |
| `config/companion.json` | The install URL, for which servers a login is saved, and whether automatic sign-in is paused |
| `config/auto-login-paused` | Exists if you signed out and `companion.json` couldn't be changed |
| `config/open-locally-mappings.json` | Folder mappings on Linux |
| `config/social-trust.json` | Servers and folders that Social Poster may use |
| `config/legacy-windows-trust-import-completed` | Exists once the permissions of OpenLocally were imported |
| `config/reset-unfinished` | Exists while a reset is unfinished, and lists the servers whose saved login it has to delete |
| `social-staging` | Files that Social Poster downloaded. Finished ones are kept for 24 hours |
| `webview/main` | Cookies, storage and cache of CreatorCrate's pages |
| `webview/local` | WebView data of Companion's own windows. A reset keeps it |

## Security boundary

- `main` shows the CreatorCrate server and is not listed in any Tauri capability, so its pages
  can't call Companion commands or Tauri APIs. Never add it to one.
- Companion Settings is a script that Companion adds to pages on exactly the configured install
  URL, including scheme and port. It can only ask for something by navigating to a reserved
  address, `creatorcrate-companion:`, with a key that changes on every start. Companion cancels
  that navigation. The address is never sent to a server or registered with the operating
  system.
- `setup` and the windows of Social Poster show bundled pages and can't navigate elsewhere. Each
  kind has a capability for its own commands only, and Rust checks the caller again.
- A link in a page counts only while that page is on the configured install URL. Links from
  other sites and from server redirects are refused.
- Diagnostics on standard error never include a login or the parameters of a link.

## Development

Building requires stable Rust and the
[Tauri 2 system dependencies](https://v2.tauri.app/start/prerequisites/). On Debian and Ubuntu,
these are enough:

```sh
sudo apt install build-essential pkg-config libgtk-3-dev libwebkit2gtk-4.1-dev
```

There is no JavaScript build step: `ui/` is bundled as it is.

```sh
cd helper/companion/src-tauri
cargo check --all-targets --locked
cargo test --locked
cargo run --locked
```

The tests never change the registrations or saved logins of the computer they run on. One that
does so in Windows Credential Manager is ignored by default.

Set `CREATORCRATE_COMPANION_DATA_DIR` to an absolute path to keep the data elsewhere. Only one
Companion runs per user session, even with different data directories. In a debug build with that
variable, two more replace the real registrations and password storage for tests:
`CREATORCRATE_COMPANION_TEST_HANDLER_STORE`, a directory, and
`CREATORCRATE_COMPANION_TEST_VAULT`, a file. Both must be absolute paths.

## Packages

Both scripts build a release program from the locked dependencies and take the version from
`src-tauri/Cargo.toml`. They never install or register anything. The packages aren't signed.
Their output goes to `dist/`, which Git ignores.

### Windows installer

Requires Rust with the MSVC toolchain and [Inno Setup](https://jrsoftware.org/isdl.php) 6.3 or
later. From the root of the repository, in PowerShell:

```powershell
.\helper\companion\installer\build-installer.ps1
```

This creates `dist\installer\CreatorCrate.Companion-0.10.0-x64-Setup.exe`. The parameters
`-Offline`, `-OutputDirectory` and others are described at the top of the script.

### Debian package

Requires Debian or Ubuntu on x64 with the packages above. From the root of the repository:

```sh
sh helper/companion/installer/linux/build-deb.sh
```

This creates `dist/linux/creatorcrate-companion_0.10.0_amd64.deb`. `--offline`, `--binary` and
`--output-dir` are described by `--help`.

The program needs at least the glibc of the system that it was built on, and the package says
so. Build it on the oldest release that you want to support.
