# CreatorCrate Companion

A desktop application for a CreatorCrate server, version 0.11.1. It shows CreatorCrate in windows
of its own and adds what a browser can't do: opening project folders on this computer, handing
files and texts of a post to other applications, and signing in with a saved login.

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

Two more sections of Setup work without a server:

- **Browser links** shows which application opens Companion's two kinds of links, and can
  register Companion, repair its registration, or reclaim the links from another application.
- **Reset app** appears if an earlier use left data that a reset would delete.

If the server can't be reached, or its certificate can't be verified, Companion offers
**Retry** and **Change Install URL**. Certificate errors can't be bypassed. A server with a
private certificate authority works once the operating system trusts that authority.

CreatorCrate's cookies and cache are kept in a WebView profile that only Companion uses.

## Windows and menus

### CreatorCrate

Companion's windows have no title bar of the system. CreatorCrate's own header takes its place:
drag it to move the window, double-click it to maximize. It contains the buttons to minimize,
maximize and close. The name of Companion is in the sidebar, or in the open menu of a window that
is less than 1024 pixels wide. The login page and other pages without that header, such as error
pages of the server, get a lower bar. If a page can't have one at all, the window gets the title
bar of the system.

Up to 12 windows can show CreatorCrate at the same time. They share the login and Companion's
settings, and the taskbar shows the page of each. Another one opens with:

- `Ctrl`+click, `Shift`+click or a click with the middle button on a link to a page of
  CreatorCrate, and with links that open a new tab in a browser,
- **Open in new window** in the menu of a right click,
- `Ctrl+N`.

It opens next to the window that it comes from, a little further down and to the right. On
Wayland the desktop decides where. A change in Companion Settings shows in all windows at once.

Companion remembers the size of these windows, and whether the one that you used last was
maximized. The first window of the next launch opens like that, and further ones in the size of the
window that they come from, but never maximized. A size that doesn't fit on the screen is reduced.
The position isn't remembered, and neither are the sizes of any other windows. A reset goes back to
1280 by 860 pixels.

Links to other sites and `mailto:` links open in the default applications of the system.

### Dialogs, videos and pictures

- **Manage Categories** opens in a window that belongs to its page. It closes together with that.
- **Videos, pictures and comics** open in independent windows, up to eight at a time, which can be
  minimized and maximized. They stay open when the page changes or its window closes. **View
  details** opens the page in another window of CreatorCrate and closes the one with the video or
  picture. With `Ctrl`, `Shift` or the middle button, both stay open. Logging out, a reset and
  another install URL close these windows.

All other dialogs, and these if there can't be a window, open in the page as in a browser.

If you prefer all of them in the page, turn off **Open dialogs in separate windows** in Companion
Settings. It is on at first, and applies to Manage Categories, Video Preview and the Unified Viewer,
which shows pictures and comics. A change counts for all windows of CreatorCrate from the next
dialog on, without a restart. Dialogs that are already open in a window stay there. A reset turns it on
again.

On Windows, dialogs, Setup and Social Poster are cards with rounded corners that float in a
transparent window. On Linux, their windows are opaque and are moved by their header. The header of
Social Poster has the same buttons to minimize, maximize and close as that of a video or picture.
Setup only has the one to close. The scroll bars look like those of CreatorCrate's dialogs everywhere.

### Menu of a right click

Companion leaves only what is useful in an application: editing in text fields, copying selected
text, opening links or copying their address, and Back, Forward and **Refresh** (Windows) or
**Reload** (Linux). Passwords can't be copied. Links of Companion's own can be opened but not
copied, because their address can contain a secret. Files in Social Poster have no menu, because
they are there to be dragged. The developer tools of the WebView are only available in debug builds.

## Companion Settings

Companion adds **Settings > Companion Settings** to CreatorCrate's own navigation, in both the
desktop and the mobile layout. It opens in the same window. `Ctrl+,` opens it too, also on pages
without that navigation, such as the login page. If the server can't be reached, the recovery
screen shows the install URL, the version and **Reset app**.

Companion Settings shows the install URL and the installed version, and contains the settings for
the features below. Companion doesn't look for updates yet, because CreatorCrate servers don't
offer the necessary information.

## Links from the browser

Companion opens two kinds of links that CreatorCrate shows in any browser: `creatorcrate-open://`
for Open locally and `creatorcrate-social://` for Social Poster. It doesn't have to be running, and
an install URL isn't necessary: a link opens neither CreatorCrate nor Setup, only what it is for.
Links are refused while a reset is unfinished.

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
Every post has a session of its own, and its window can only reach that one.

On Windows, Companion imports the permissions of OpenLocally once. It leaves those registry
entries as they are, so that you can go back to OpenLocally.

## Saved login

This is optional, and only offered if the install URL begins with `https://`. After you have signed
in by hand, Companion asks whether to save your login. It never saves one without asking. The
login is kept in Windows Credential Manager or, on Linux, in the Secret Service of your desktop,
for example GNOME Keyring. If that is locked or missing, you sign in by hand as usual.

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
3. closes Social Poster and all windows of CreatorCrate,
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
and Setup show which application opens the links, and can repair Companion's registration or
reclaim the links from another application. Companion itself never changes that unless you ask
for it there.

The Windows installer uses the following commands, which also work by hand. They open no window,
work while Companion is running, and must be the only argument.

| Argument | Effect |
| --- | --- |
| `--register-open-protocol` | Companion opens `creatorcrate-open://` links, whatever did so before. The other protocol stays as it is. |
| `--register-social-protocol` | The same for `creatorcrate-social://`. |
| `--register-protocols` | The same for both protocols. |
| `--unregister-protocols` | Ends both registrations of this copy of Companion. Those of other applications, or of Companion in another folder, stay. Whatever opened the links before Companion is only restored in the case described below. |

The exit code is `0` for success, `1` if at least one protocol couldn't be changed, and `2` for
invalid arguments, which change nothing.

### Together with OpenLocally on Windows

Companion and OpenLocally 1.3.1 can be installed side by side. They have different AppIds and
folders, and neither installer removes the other application.

- Installing or repairing Companion makes it open the links whose task is checked, see
  [Windows](#windows).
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
WebView2 Runtime is missing, it says where to get it. Its AppId is
`{CA4A10B4-166B-4012-B63B-32FC00819D40}`.

Two tasks, both checked at first, decide which links Companion opens from then on: **Open
locally** and **Social Poster**. An unchecked one leaves the registration of its protocol as it
is. The next update starts with the same choice.

To update, run the new installer. It closes Companion if necessary. Early 0.10.0 installers had no
such tasks and always registered both protocols. When one of those is updated, a task starts
unchecked if another application has taken over its links since, so that application keeps them.
`/TASKS` and `/MERGETASKS` on the command line take precedence.

At the end, the installer offers to start Companion, except when it is silent, repairs the same
version, or WebView2 is missing. Close Companion before you uninstall it.

### Debian and Ubuntu

```sh
sudo apt install ./creatorcrate-companion_0.11.1_amd64.deb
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
| `config/companion.json` | The install URL, for which servers a login is saved, whether automatic sign-in is paused, the size of CreatorCrate's windows, and whether dialogs open in separate windows |
| `config/auto-login-paused` | Exists if you signed out and `companion.json` couldn't be changed |
| `config/open-locally-mappings.json` | Folder mappings on Linux |
| `config/social-trust.json` | Servers and folders that Social Poster may use |
| `config/legacy-windows-trust-import-completed` | Exists once the permissions of OpenLocally were imported |
| `config/reset-unfinished` | Exists while a reset is unfinished, and lists the servers whose saved login it has to delete |
| `social-staging` | Files that Social Poster downloaded. Finished ones are kept for 24 hours |
| `webview/main` | Cookies, storage and cache of CreatorCrate's pages |
| `webview/local` | WebView data of Companion's own windows. A reset keeps it |

## Security boundary

- `main` and `main-2` to `main-12` show the CreatorCrate server. They are not listed in any Tauri
  capability, so their pages can't call Companion commands or Tauri APIs, and `window.__TAURI__`
  doesn't exist there. The same applies to `dialog-*` (Manage Categories) and `media-*` (videos,
  pictures and comics). Never add any of them to one.
- Companion Settings and the title bar are drawn by a script that Companion adds to pages on
  exactly the configured install URL, including scheme and port. It can only ask for something by
  navigating to a reserved address, `creatorcrate-companion:`, or by trying to open a popup with
  it. The address contains a key that differs for each window and changes on every start. Companion
  cancels both. The address is never sent to a server or registered with the operating system.
- No script of a page can open a window by itself. `dialog-*` and `media-*` never load a page.
- `setup` and the windows of Social Poster show bundled pages and can't navigate elsewhere. Each
  kind has a capability for its own commands only, and Rust checks the caller again.
- A link in a page counts only while that page is on the configured install URL. Links from
  other sites and from server redirects are refused.
- Diagnostics on standard error never include a login or the parameters of a link.

## Known limits

- **Saved login:** Companion relies on the login page that the server sends over `https://`. Whoever
  controls that page can read a login that is filled in there, as with any browser.
- **Reset:** `webview/local` stays, see [Stored data](#stored-data). It belongs to Companion's own
  pages and contains nothing of the server. To delete it as well, close Companion and delete the
  folder.
- **Floating cards on Windows:** the shadow is part of the window, which therefore is 16 to 32 pixels
  larger than the card on every side. Snapping a window to an edge of the screen leaves that space
  free. Maximizing removes it.
- **Video on Linux:** tested with Debian 12, WebKitGTK 2.50 and GStreamer 1.22, without a display
  or a GPU. There, playback stalls when a video with **Loop** starts again after quick seeking.
  CreatorCrate's page has the same problem in WebKitGTK without Companion's windows. A window that
  hangs can still be closed from the desktop.
- **Wayland:** applications can neither choose where their windows open nor bring one to the front.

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
variable, three more replace the real registrations, password storage and browser for tests:
`CREATORCRATE_COMPANION_TEST_HANDLER_STORE`, a directory, `CREATORCRATE_COMPANION_TEST_VAULT`, a
file, and `CREATORCRATE_COMPANION_TEST_BROWSER`, a file that lists the links that would have been
opened. All must be absolute paths.

Release builds never use these replacements. With `CREATORCRATE_COMPANION_TEST_HANDLER_STORE`, they
refuse to read or change any registration, and with `CREATORCRATE_COMPANION_TEST_VAULT`, they have
no password storage. A test that starts a release build by mistake therefore can't reach the real
ones. Only `CREATORCRATE_COMPANION_TEST_BROWSER` is ignored: links open in the real browser.

## Packages

Both scripts build a release program from the locked dependencies and take the version from
`src-tauri/Cargo.toml`. They never install or register anything. The same source and tools always
result in the same package. The packages aren't signed. Their output goes to `dist/`, which Git
ignores.

### Windows installer

Requires Rust with the MSVC toolchain and [Inno Setup](https://jrsoftware.org/isdl.php) 6.7.3 or
later. The script refuses versions before 6.7. From the root of the repository, in PowerShell:

```powershell
.\helper\companion\installer\build-installer.ps1
```

This creates `dist\installer\CreatorCrate.Companion-0.11.1-x64-Setup.exe`. The parameters
`-Offline`, `-OutputDirectory`, `-ToolchainBin`, `-IsccPath` and others are described at the top of
the script.

### Debian package

Requires Debian or Ubuntu on x64 with the packages above. From the root of the repository:

```sh
sh helper/companion/installer/linux/build-deb.sh
```

This creates `dist/linux/creatorcrate-companion_0.11.1_amd64.deb`. `--offline`, `--binary` and
`--output-dir` are described by `--help`.

The program needs at least the glibc of the system that it was built on, and the package says
so. Build it on the oldest release that you want to support.
