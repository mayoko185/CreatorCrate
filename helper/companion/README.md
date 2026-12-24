# CreatorCrate Companion

A desktop window for a CreatorCrate server, built with Rust and Tauri 2. It is a separate
product from the Windows helper in `helper/windows`.

## Build and test

Requires stable Rust and the [Tauri 2 system dependencies](https://v2.tauri.app/start/prerequisites/).
There is no JavaScript build step: `ui/` is bundled as it is.

```sh
cd helper/companion/src-tauri
cargo test
cargo run
```

## Install URL

On first launch Companion asks for the address of the CreatorCrate server. It accepts
`http://` and `https://` addresses without a user name, path, query or fragment, and stores
them as `scheme://host[:port]`.

If the server can't be reached, or its certificate can't be verified, Companion offers
**Retry** and **Change Install URL**. Certificate errors can't be bypassed. A server with a
private certificate authority works once the operating system trusts that authority.

## Companion Settings

A window of Companion's own that shows the install URL and version, and links to the
**Open locally** and **Social prep** settings of CreatorCrate. The links open in the
CreatorCrate window. **Reset app** isn't available yet.

There are three ways to open it once an install URL is set:

- **Settings > Companion Settings** in CreatorCrate's navigation. Companion adds this entry
  to pages on exactly the configured install URL, including scheme and port.
- `Ctrl+,` in any page or on the recovery screen.
- **Companion Settings** on the recovery screen.

`Escape` closes it.

## Protocol links

Companion receives `creatorcrate-open://` and `creatorcrate-social://` links from pages in
its own window, from its start arguments, and from a second launch. It records them but
doesn't act on them yet, and it doesn't register itself for them with the operating system.

- A link in a page counts only while that page is on exactly the configured install URL,
  including scheme and port. Links from other sites and from server redirects are refused.
- The same link again within one second is ignored.
- Links that arrive before setup is complete wait for up to five minutes. They are dropped
  when Companion closes.

Diagnostics on standard error never include a link's parameters.

## Logging in

The WebView's own password saving and form autofill are off in the CreatorCrate window.
Companion can't save logins yet. It only observes whether a login succeeds, without reading
the password or the session cookie.

For tests against a fixture server, a debug build submits
`CREATORCRATE_COMPANION_LOGIN_PROBE=username:password` on the login page. This needs
`CREATORCRATE_COMPANION_DATA_DIR` and an already configured `https://` install URL on this
computer. Never put real credentials there.

## Stored data

Everything is kept in one directory:

- Windows: `%LOCALAPPDATA%\app.creatorcrate.companion`
- Linux: `$XDG_DATA_HOME/app.creatorcrate.companion`, by default under `~/.local/share`

| Path | Content |
| --- | --- |
| `config/companion.json` | The install URL |
| `webview/main` | Cookies, storage and cache of CreatorCrate's pages |
| `webview/local` | WebView data of Companion's own windows |

Set `CREATORCRATE_COMPANION_DATA_DIR` to an absolute path to use another directory, for
example in tests. Companion refuses to start if the value isn't an absolute path. Only one
Companion runs per user session, even with different data directories.

## Security boundary

- `main` shows the CreatorCrate server and is not listed in any Tauri capability, so its
  pages can't call Companion commands or Tauri APIs. Never add it to one.
- Companion learns about `main` only through native WebView events. Nothing is exposed to the
  page for protocol links or logins.
- The **Companion Settings** entry in CreatorCrate's navigation only starts a navigation to
  a reserved address, `creatorcrate-companion:settings` with a key that changes on every
  start. Companion cancels it and opens the settings window. It ignores the address without
  the key, from other origins, from frames and after redirects. The address is never sent to
  a server or registered with the operating system.
- `setup` shows the bundled setup and recovery UI, and `settings` the bundled settings.
  Neither can navigate to other origins or open windows. Each has a capability for its own
  commands only, and every command checks the calling window and its address again in Rust.
