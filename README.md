<p align="center">
  <img src="src/static/logo.png" width="96" alt="CreatorCrate logo">
</p>

# CreatorCrate

CreatorCrate is a self-hosted workspace for one creator to organize art projects, their files, and the releases built from them. It keeps project media on your own filesystem, well suited to a server that also exposes those files through SMB, while CreatorCrate stores searchable metadata and workflow state in SQLite.

## What it does

- Manage projects with statuses, dates, notes, search, sorting, pagination, and archiving.
- Create and maintain a canonical project directory and atomic `project.json` manifest for every project.
- Scan project files into an asset index, organize them with categories, and browse supported media through generated previews and original files.
- Build releases from project assets, choose asset roles and ordering, publish completed work, and view releases on a calendar.
- Protect a self-hosted instance with optional single-operator authentication, server-side sessions, CSRF protection, security headers, and login throttling.
- Create, retain, restore, and delete managed SQLite backups from Settings.
- Send server-driven release reminders by Email, ntfy, Gotify, or Webhook (see [Release Notifications](#release-notifications)).

In Notes, click a chapter title or its arrow in **Book contents** to expand or collapse its Pages. Page links open their Pages. New/Edit Page dialogs start with their outer **Book contents** disclosure collapsed; use its compact Expand/Collapse tab to reveal the polished navigator, which has no **View Chapter** links.

Book, Chapter, and Page create/edit dialogs open on their host pages, including through the direct URLs below. They use native form POSTs; validation errors return the host with the dialog open, submitted values preserved, and errors shown (422). With JavaScript enabled, X, Escape, and backdrop dismissal use the shared dialog lifecycle.

- **New Book**: hosted on the Books index; direct URL `/notes/books/new`. Success opens the created Book.
- **Book cover uploads**: Covers are optional. New/Edit Book accepts PNG, JPEG, or WebP images; leaving the file input untouched creates a Book without a cover or preserves its existing cover on Edit. Replacing an existing cover asks for confirmation; the previous image or Asset is not deleted. After a validation error, select the file again.
- **Edit Page (Note)**: hosted on Note detail; `/notes/:id/edit` opens the same dialog directly. The single-column order is Book contents, Page contents, Connections, separate Move/Delete actions, then Save. Validation preserves Note-specific Project/Asset selections; success returns to Note detail. Move/Delete retain their independent forms and confirmation behavior.
- **Page revision history**: Note detail has a collapsed Revision history section beneath Details. `/notes/:id/revisions/:revisionId` shows sanitized historical content and retained Project/Asset references, including unavailable deleted targets. Restore uses the shared confirmation dialog and posts to `/notes/:id/revisions/:revisionId/restore`; unavailable associations leave the current Page unchanged.
- **New Page (Note)**: hosted on Book detail for `/notes/new?bookId=:bookId`, or Chapter detail for `/notes/new?chapterId=:chapterId`. Exactly one valid container is required; bare, invalid, missing, or ambiguous containers return 404. The single-column form orders Book contents, Page contents, then Connections and Create. Validation preserves text and Project/Asset selections; success opens the created Page.
  In New/Edit Page **Connections → Assets**, enhanced option rows show decorative thumbnails (or neutral fallback boxes), respecting the existing NSFW blur preference. Selected summaries and the no-JavaScript native multiple select remain text-only.
- **New Chapter**: hosted on Book detail; direct URL `/notes/books/:bookId/chapters/new`. Success opens the new Chapter.
- **Edit Book**: hosted on Book detail; direct URL `/notes/books/:bookId/edit`. Success returns to Book detail. Delete Book remains a separate, collapsed form.
- **Books shelf order**: Change order on Notes opens a hosted dialog; `/notes/books/order` opens the same dialog directly. Save preserves Book ordering; X and Escape close without saving. Invalid submissions reopen with canonical order.
- **Chapter Page order**: Change order on Chapter detail uses the same hosted dialog lifecycle, including the direct `/notes/chapters/:chapterId/notes/order` fallback and canonical-order validation rerender.
- **Book hierarchy**: hosted on Book detail; `/notes/books/:bookId/order` opens the Change order dialog directly. Page and Chapter titles in the Book hierarchy section are plain text. Drag the Page and Chapter cards to reorder them or move Pages between the Book root and any Chapter, including empty Chapters; Chapters remain root-only and carry their nested Pages. Keyboard users can reorder within the current container with Up, Down, Home, and End through the existing handle. Drag and keyboard edits update only the draft `hierarchy` field, while Save performs one aggregate, atomic submission guarded by the loaded expected hierarchy. X and Escape discard the unsaved DOM draft and restore the hierarchy loaded by the current response, including a safe 422 draft where `target` differs from `expected`; backdrop clicking does not dismiss this dialog. Invalid safe submissions return 422, stale submissions return 409 with the current hierarchy refreshed, and no schema migration is required. The existing flat Books-shelf and Chapter-Page reorder consumers remain separate; the legacy root-only Book endpoint is available for compatibility.
- **Book Defaults**: the existing Book-detail Defaults dialog keeps expanded/collapsed Chapter navigation as a global preference and stores Random/Selected Page-preview configuration per Book. Choose Selected Pages from the searchable multi-select dropdown, including direct and Chapter-contained Pages; the shared Save is atomic across both scopes.
- **Page previews**: Book detail replaces the redundant main Book outline with Page previews. Configure its Book-scoped Random/Selected settings in the existing **Book Defaults** dialog; Random defaults to 5 and draws without replacement on each request, while Selected follows saved Page membership. Every valid Page in the Book is eligible and previews remain in authoritative Book order—there is no current-Page exclusion because Book detail has no current Page.
- **Edit Chapter**: hosted on Chapter detail; direct URL `/notes/chapters/:chapterId/edit`. Success returns to Chapter detail. Delete Chapter remains a separate, collapsed form and requires an empty Chapter.

## Quick start

CreatorCrate runs under **CreatorCrate Core**, a native program that owns the installation and starts the web application. There is no way to run the web application without it. Run CreatorCrate with [Docker Compose](#docker-compose) on any host, including Windows, or directly on Linux as below.

### Local development

**Requirements:** Linux on AMD64 (x86-64), Node.js 24.19.0, pnpm 11.21.0 (via Corepack), and the CreatorCrate Core executable that matches this checkout in `native/bin/`. The command below builds it with Docker; to install one built elsewhere, see [Direct installation](docs/native/DEPLOYMENT.md#direct-installation). On Windows, run the application with Docker Compose. Tests that use a database run Core themselves, so they need the supported Linux AMD64 environment with a matching Core executable; individual repository tools and tests that do not need Core may still run directly on Windows.

```bash
corepack enable
pnpm install
docker build --platform linux/amd64 --target native-artifact --output type=local,dest=native/bin .
mkdir -p data/projects
cp .env.example .env
pnpm dev
```

The first start creates a new installation in `./data/app`. Browser code and styles update as you edit them. After a server or configuration change, press Ctrl+C, wait for `installation released`, and run `pnpm dev` again. Rebuild Core after a change under `native/`.

To run the production build directly on Linux:

```bash
pnpm build
pnpm start
```

If Core, the production build, the dependencies or the projects folder is missing, the command says so and exits without starting anything. Only one CreatorCrate can use an application data folder at a time.

Open <http://localhost:3000>. Run the test suite with:

```bash
pnpm test
```

For real-browser frontend smoke coverage, install the dedicated Chromium binary explicitly and run the separate Playwright suite:

```bash
pnpm test:browser:install
pnpm test:browser
```

The browser suite uses temporary application data, projects, and SQLite state; it does not use the local `data/` directories. The application smoke tests start CreatorCrate itself, so they need Linux and Core in `native/bin/`; elsewhere they are skipped.

Run the focused Project Assets scope/reload regression with
`pnpm test:browser tests/browser/project-assets-defaults-scope.spec.js`.
To test a deployed runtime instead, set `CREATORCRATE_BROWSER_BASE_URL` and
explicit, distinct `CREATORCRATE_BROWSER_PROJECT_A` / `CREATORCRATE_BROWSER_PROJECT_B`
IDs. This opt-in run changes shared Global defaults and those projects' defaults;
use suitable test projects with visible image assets.

### Docker Compose

Application data lives on the Docker volume `creatorcrate-application`, which the first start creates. Project files live in a host folder. Both settings are optional; put them in `.env` to change them:

```text
CREATORCRATE_PROJECTS_PATH=./data/projects
CREATORCRATE_PORT=3000
```

Start the service and verify it:

```bash
docker compose up -d --build
curl http://localhost:3000/health
```

Stop it with `docker compose down`. The container can be recreated without losing data. Never add `--volumes` (`-v`): that deletes the application volume and the installation with it.

### Updating an older installation

An installation last used by a version without CreatorCrate Core must be migrated and converted once before its first start, with the old deployment stopped and its data kept intact.

- **Docker:** application data formerly in a host folder (`CREATORCRATE_APP_DATA_PATH`) is no longer mounted. **Migrate before `docker compose up`**; starting first creates a new, empty installation on the volume. Follow [Migrating an existing installation's application data](docs/native/DEPLOYMENT.md#migrating-an-existing-installations-application-data).
- **Direct Linux:** `pnpm start` and `pnpm dev` refuse the old data and leave it unchanged. Follow [Starting directly](docs/native/DEPLOYMENT.md#starting-directly).

## Configuration

Copy `.env.example` for local runs; variables already set in the environment take precedence. The Compose file supplies the in-container paths, and publishes `${CREATORCRATE_PORT:-3000}` to container port `3000`.

| Setting | Purpose | Default |
| --- | --- | --- |
| `NODE_ENV` | Application environment | Set by the command: `production` for `pnpm start` and Docker, `development` for `pnpm dev` |
| `PORT` | Local server port | `3000` |
| `APP_NAME` | Display name | `CreatorCrate` |
| `APP_DATA_ROOT` | SQLite database, backups, previews, and managed application state | `./data/app` |
| `PROJECTS_ROOT` | Project directories and original media | `./data/projects` |
| `DATABASE_PATH` | SQLite database location | `./data/app/creatorcrate.db` |
| `BACKUP_RETENTION_COUNT` | Managed database backups to retain; `0` disables pruning | `10` when unset |
| `AUTO_SCAN_INTERVAL_MINUTES` | Optional deployment environment variable controlling the recurring scan interval for eligible projects; must be a positive whole number from `1` to `35791` minutes | Automatic scanning disabled when unset or empty; no default automatic scan interval |
| `PERSIST_DEBUG_LOGS` | Persist internal `debug` application-log records | `false` when unset; accepts `true` and `false` case-insensitively with surrounding whitespace ignored |
| `SESSION_TTL_HOURS` | Fixed server-side session lifetime | `24` when unset |
| `COOKIE_SECURE` | Require HTTPS cookies | `false` when unset |
| `TRUST_PROXY` | Trust forwarded client addresses for login throttling | `false` when unset |
| `HSTS_ENABLED` | Send HSTS headers | `false` when unset |

`AUTO_SCAN_INTERVAL_MINUTES` controls how often CreatorCrate automatically scans eligible projects. Automatic scans use the same normal project-scanning behavior as manual scans and begin on the configured recurring interval, not immediately at startup. Malformed values or values outside the supported `1`-to-`35791` minute range fail configuration validation. For example:

```text
AUTO_SCAN_INTERVAL_MINUTES=60
```

`TZ` is also accepted by the Compose service and defaults to `UTC`. If you need the optional auth, session, backup, or automatic-scanning settings inside Docker, add them explicitly to the service environment.

### Release Notifications

Release Notifications are server-driven. The CreatorCrate server detects due releases and delivers notifications itself, so the browser does not need to stay open, but CreatorCrate must be running for detection and delivery to happen.

Configuration is split in two:

- **Settings > Release Notifications** turns notifications on, chooses the enabled channels, sets the timing rules and date-only release time, holds the Email recipient address, and offers **Send test** for each channel.
- **Deployment environment variables** hold every transport credential and endpoint. They are never stored in the database. Settings shows only sanitized summaries, such as the SMTP host, port, security mode, and sender; the ntfy, Gotify, and Webhook origins (scheme, host, and port); and whether credentials are configured. Secret values (the SMTP password and access, application, or bearer tokens) and full secret-bearing URL paths or queries are never shown. A channel whose variables are missing or invalid shows as **Not ready** in Settings and does not send.

All variables below are optional. The Compose file already forwards each of them from `.env`. They are read only at startup. With Docker Compose, apply changes by recreating the container with `docker compose up -d`; `docker compose restart` keeps the old environment. When running directly (for example `pnpm start`), restart the process.

#### Shared

```dotenv
RELEASE_NOTIFICATIONS_BASE_URL=
```

The externally reachable CreatorCrate URL, for example `https://creatorcrate.example.com`. It is used to put Release links into external notifications. It must be `http` or `https` without credentials, a query string, or a fragment. When it is unset or invalid, notifications are sent without links. CreatorCrate never infers this URL from request headers.

#### Email (SMTP)

```dotenv
RELEASE_NOTIFICATIONS_SMTP_HOST=
RELEASE_NOTIFICATIONS_SMTP_PORT=
RELEASE_NOTIFICATIONS_SMTP_SECURITY=
RELEASE_NOTIFICATIONS_SMTP_USERNAME=
RELEASE_NOTIFICATIONS_SMTP_PASSWORD=
RELEASE_NOTIFICATIONS_SMTP_FROM=
```

| `SMTP_SECURITY` | Behavior | Default port |
| --- | --- | --- |
| `starttls` (default when unset) | Connects in plain text and requires a STARTTLS upgrade; it never falls back to an unencrypted session | `587` |
| `tls` | Implicit TLS from the start of the connection | `465` |
| `plain` | No TLS; only for a trusted local relay | None: `SMTP_PORT` is required |

`SMTP_USERNAME` and `SMTP_PASSWORD` must be set together or both left unset (for an unauthenticated relay); setting only one leaves Email not ready. `SMTP_FROM` is the sender address. The recipient address is not an environment variable; enter it in **Settings > Release Notifications**. Many mail providers require an application password or an SMTP-specific credential instead of your normal account password. CreatorCrate supports only username/password SMTP authentication, not OAuth.

#### ntfy

```dotenv
RELEASE_NOTIFICATIONS_NTFY_URL=
RELEASE_NOTIFICATIONS_NTFY_TOPIC=
RELEASE_NOTIFICATIONS_NTFY_TOKEN=
```

Use the hosted service (`https://ntfy.sh`) or a self-hosted ntfy server URL, plus a topic name. The token is optional. Leave it unset when the server permits anonymous publishing to that topic; when set, it is sent as a Bearer access token. Subscribe to the same topic in your ntfy client to receive notifications.

#### Gotify

```dotenv
RELEASE_NOTIFICATIONS_GOTIFY_URL=
RELEASE_NOTIFICATIONS_GOTIFY_TOKEN=
```

Set the Gotify server URL and a Gotify **application** token (create an application in Gotify for CreatorCrate). Messages arrive through your Gotify clients.

#### Webhook

```dotenv
RELEASE_NOTIFICATIONS_WEBHOOK_URL=
RELEASE_NOTIFICATIONS_WEBHOOK_TOKEN=
```

CreatorCrate sends a fixed JSON contract to the configured URL with an HTTP `POST`. Treat the URL as a secret, because it may embed a signature or path secret. The token is optional; when set, it is sent as `Authorization: Bearer <token>`. CreatorCrate does not support templates or custom headers. Your receiver or automation decides what action to take for each event.

Request:

```text
POST <RELEASE_NOTIFICATIONS_WEBHOOK_URL>
Content-Type: application/json
Idempotency-Key: <deliveryId>
Authorization: Bearer <token>   # only when RELEASE_NOTIFICATIONS_WEBHOOK_TOKEN is set
```

Release event body (`schemaVersion` 1):

```json
{
  "schemaVersion": 1,
  "eventId": "2b0c6f4e-5a0e-4a53-9a57-2f1d0c7e9b11",
  "deliveryId": "8d3f1a27-6c4b-4f0e-b1d2-93a7e5c4f608",
  "type": "release.scheduled",
  "createdAt": "2026-10-01T14:00:03.120Z",
  "dueAt": "2026-10-01T14:00:00.000Z",
  "release": {
    "id": 42,
    "title": "October sketchbook",
    "url": "https://creatorcrate.example.com/releases/42"
  },
  "project": {
    "id": 17,
    "title": "Sketchbook 2026"
  },
  "schedule": {
    "plannedDate": "2026-10-01",
    "plannedTime": null,
    "effectiveTime": "09:00",
    "usedDefaultTime": true,
    "timeZone": "America/Chicago",
    "scheduledAt": "2026-10-01T14:00:00.000Z"
  }
}
```

- `release.url` is `null` when `RELEASE_NOTIFICATIONS_BASE_URL` is not configured.
- `schedule.plannedTime` is `null` for date-only releases. In that case `usedDefaultTime` is `true` and `effectiveTime` is the date-only release time from Settings.
- Timestamps (`createdAt`, `dueAt`, `scheduledAt`) are UTC ISO-8601 instants. `plannedDate`, `plannedTime`, and `effectiveTime` are local values in `timeZone`.

Event `type` values:

| Type | Meaning |
| --- | --- |
| `release.advance` | Advance reminder before the scheduled time |
| `release.scheduled` | The release reached its scheduled time |
| `release.overdue` | The release is still unpublished after the grace period |
| `release.overdue_repeat` | Repeated overdue reminder |
| `notification.test` | Sent by **Send test** in Settings |

A `notification.test` body has the same top-level fields, with `dueAt`, `release`, `project`, and `schedule` all set to `null`.

Delivery and idempotency:

- `eventId` identifies the logical CreatorCrate notification occurrence, which is shared by every channel it is sent to. `deliveryId` identifies this Webhook delivery of that occurrence.
- Retries reuse the same `eventId`, `deliveryId`, and body, including `createdAt`. The `Idempotency-Key` header carries the `deliveryId`.
- CreatorCrate does not assume that your receiver honors `Idempotency-Key`. Consumers that need exactly-once handling should deduplicate on `deliveryId` (or on `eventId` across channels).
- Any `2xx` response counts as accepted. `408`, `429`, and `5xx` responses are retried later; for `429` and `5xx`, a valid `Retry-After` header sets the retry delay (`408` uses the normal retry schedule). Redirects are not followed, and other responses fail the delivery without a retry.

## Data and workflows

### Persistent storage

| Location | Contents |
| --- | --- |
| `APP_DATA_ROOT` | SQLite database and WAL files, managed database backups, generated previews, and managed authentication state |
| `PROJECTS_ROOT` | Project directories, `project.json` manifests, and original project files |

Project directories live directly under `PROJECTS_ROOT`; each is named with its zero-padded ID and slug, for example `000042-summer-illustration/`. Project status is application metadata only — it is not represented by filesystem parent folders, and status changes or archiving never move project files. CreatorCrate does not create or use an `inbox` folder under `PROJECTS_ROOT`.

Each project receives a `project.json` manifest plus standard working folders: `final/`, `wip/`, `krz/`, `wm/`, and `wm-lq/`. CreatorCrate updates the manifest atomically as project metadata changes.

### Projects and assets

Create a project in the web app, then place its working files in its project directory. Use the project asset screen to scan the filesystem and refresh indexed metadata. Categories help organize indexed assets; previewable media is served through generated derivatives while original files remain filesystem-backed.

**Project Assets defaults** offers shared **Global** values and independent
**Project only** values. Each project remembers its active scope across reloads.
Clicking either scope saves immediately and refreshes the assets without closing
the dialog. Switching to Global keeps saved Project-only values for later; when
Project only is active, unset fields fall back to Global.

Manage Project Status and Project Type options under **Settings > Defaults**.
You can add, reorder, recolor, and delete options, but existing names cannot be
renamed. When Projects use an option, deletion can reassign them to another option
from the same catalogue. If a saved default uses the option, change that default
before deleting it.

New Project has configurable default Status and Type values. Their initial values
are `tbd` and `images`; these are seeded defaults rather than permanently protected
options, so either can be deleted after its saved default is changed and any Project
references are resolved. Archived is system-managed and remains available in
Projects filtering and Dashboard rather than as an editable workflow Status.

The filesystem is authoritative for media contents. SQLite stores project, asset, release, and workflow metadata; it is not a replacement for the project-file directory.

### Releases, publishing, and calendar

Create releases from project work, select and order the included assets, and assign their release roles. When a release is ready, use the publishing workflow to record published work. The calendar shows compact planned and published events in a desktop month grid or list, with an agenda on narrow screens. Hover over an event to preview its details, or activate it to pin the information card. The card shows the project primary image when available, the release's selected social platforms, and release and project actions above the details. Unpublished releases in active projects also offer Edit release, which returns to the same Calendar state after saving. Activate the same event again, press Escape, or click outside to dismiss a pinned card. Choose **Filters & Defaults** beside the month controls. Under **Filters**, use **Projects** and **Project Types** to narrow results. Both controls allow multiple selections. Choose a **Release status** (All releases, Planned, or Published). Under **Miscellaneous**, choose **Desktop view** (Calendar or List) and **Week starts** (Monday or Sunday). Changes update the displayed Calendar as you make them. Project and type selections are temporary filters that carry across filter changes and month navigation, and browser Back and Forward restore the selected state. The displayed month is navigation context. Choose **Save new defaults** to explicitly save the current desktop view, release status, and week start. Only those three settings are saved, and changing a control alone leaves saved defaults untouched. **Reset defaults** removes only the saved Calendar preferences, restoring the built-in view, status, and week start while keeping the displayed month and Project and Project Type selections. **Reset filters** keeps the displayed month, clears both selections, and reapplies saved Calendar defaults or built-in values without changing what is saved. Calendar URLs accept `month=YYYY-MM`, `status=all|planned|published`, `view=grid|list`, `weekStart=monday|sunday`, and repeatable `project` and `type` parameters. When omitted from the URL, view, status, and week start use saved defaults or built-in values.

New and Edit Release offer a Platforms dropdown between Scheduling and Links.
Choose any configured Social Preparation platforms, or leave the selection empty.
Edit also shows saved selected platforms that are no longer configured, so they
can be retained or removed. The selection is saved with the release. Review &
Publish shows the shared preparation details once with a compact summary of the
saved selected platforms, and publication uses that saved selection.

Release Description signatures can be managed through authenticated JSON settings
endpoints at `/settings/release-signatures`. `GET` reads the ordered catalogue;
`POST` adds `{ "name", "body" }`; `PATCH /:id` edits those fields; and
`DELETE /:id` removes an entry. `PUT /order` accepts `{ "orderedIds": [...] }`
with every current ID exactly once. `PUT /default` accepts `{ "id": "..." }`
or `{ "id": null }` to clear the default. Mutations require the normal
`X-CSRF-Token` header and return the saved `{ "version": 1, "entries": [...],
"defaultId": null | "..." }` document. New and Edit Release surfaces render a
Manage signatures dialog with the saved catalogue and default. Its management
controls add, edit, delete, reorder, and set or clear the default immediately.
Successful manager mutations emit `release-signatures-configuration-updated` from
the manager with the saved document in `event.detail.configuration`.
New and Edit Release forms offer a Signature selector beside Manage signatures.
Choosing one appends its body to Description, and choosing another replaces the
untouched insertion. Clearing the selector removes only text inserted by this
control. A configured default is inserted once into an empty, fresh New Release
draft; existing and validation-returned descriptions remain user-owned. Changes
to the catalogue update selector options without rewriting an open draft.

### Application logs

**Settings > Logs** shows CreatorCrate's operational and activity records.
Entries are newest first and can be filtered by level, kind (activity or
diagnostic), subsystem, and bounded time presets (last hour, 24 hours, 7 days,
or 30 days). Choose 25, 50, 75, or 100 items per page; this setting and a
Logs display timezone (Local / Browser, UTC, Eastern, Central, Mountain, or
Pacific) can be saved in **Logs defaults**. Timestamps initially render as UTC
without JavaScript, then format in the selected timezone when JavaScript is
available. The page supports pagination and a per-entry context/details
disclosure. With JavaScript, filter changes and **Refresh** update the results
in place while preserving the URL; the normal server-rendered GET form remains
the fallback.

Auto-refresh is enabled by default and is available only on page 1. When
enabled, it refreshes every 30 seconds, pauses while the tab is hidden, and
uses the current filters through the same request-ownership path.

Use **Clear Logs** to open a confirmation page. On confirmation, existing log
records are cleared and a new `logging.cleared` marker remains. This is an
operational log, not an immutable or tamper-proof audit history.

CreatorCrate retains application logs for 90 days and keeps at most 50,000
records. `info`, `warn`, `error`, and `fatal` records persist by default.
To persist internal `debug` records too, set `PERSIST_DEBUG_LOGS=true`; when
unset it is `false`. The configuration accepts `true` and `false`
case-insensitively and ignores surrounding whitespace; other values are rejected.

The log intentionally avoids sensitive request/authentication information,
absolute local paths, raw processing options, and stack traces. It uses bounded
context for practical operations and diagnostics, but is not a compliance or
immutable-audit facility.

## Authentication and security

Authentication is **disabled by default**. Enable it in **Settings > Security** to create the one supported operator account; no password hash or session secret needs to be added to `.env` for the normal browser-managed setup.

- Credentials, sessions, and secrets are kept by CreatorCrate Core in its own store under `APP_DATA_ROOT/authentication`, not in the application database.
- Password rotation and disabling authentication are available in Settings. If you are locked out, use the [emergency credential reset](#locked-out).
- The app uses server-side sessions, CSRF protection, security headers, no-store policies for sensitive pages, and bounded in-memory login throttling.
- Use TLS and a controlled reverse proxy, VPN, or network ACLs for every network-accessible deployment. An instance with authentication disabled is accessible to anyone who can reach it.

Set `COOKIE_SECURE=true` only when HTTPS is enforced. Set `TRUST_PROXY=true` only behind a proxy you control. Enable `HSTS_ENABLED=true` only after HTTPS is correctly configured for the hostname.

### Locked out

The emergency credential reset sets a new operator password from the host. The username is kept, every session is ended, and **authentication stays enabled**. Stop CreatorCrate, and run it from an interactive terminal:

```bash
docker compose stop
docker compose run --rm --no-deps creatorcrate native/bin/creatorcrate-native-worker --examine-authentication-reset /data/application/app
docker compose run --rm --no-deps creatorcrate native/bin/creatorcrate-native-worker --reset-authentication-credentials /data/application/app --acknowledge-session-invalidation <reference> --confirm-credential-reset <reference>
docker compose up -d
```

The first command changes nothing and prints the `reference` the second one needs. For a direct Linux installation, run the same two commands with `native/bin/creatorcrate-native-worker` as described in [Starting directly](docs/native/DEPLOYMENT.md#starting-directly). For every outcome, and for damaged authentication data, see [DEPLOYMENT.md](docs/native/DEPLOYMENT.md#database-lifecycle-and-maintenance-approved-l4-target).

## Backups and restore

Settings can create, list, restore, and delete managed SQLite backups. Restore runs in maintenance mode, replaces the database, and invalidates active sessions.

> **Important:** Managed backups contain database data only. They do **not** include project files, generated previews, or the authentication store. Back up both `APP_DATA_ROOT` and `PROJECTS_ROOT` at the host/filesystem level, preferably off-host, for disaster recovery.

Restoring a database does not change the current authentication enablement or operator password, because they are kept outside the database. It also does not modify project files.

## Operations

| Task | Command or endpoint |
| --- | --- |
| Start the production build directly (Linux) | `pnpm start` |
| Start the development server (Linux) | `pnpm dev` |
| Run tests once | `pnpm test` |
| Run tests interactively | `pnpm test:watch` |
| Run Chromium browser smoke tests | `pnpm test:browser` |
| Install the Chromium browser for smoke tests | `pnpm test:browser:install` |
| Run the project check | `pnpm check` |
| Recover from an authentication lockout | [Emergency credential reset](#locked-out) |
| Health check | `GET /health` |

The Compose service has a built-in health check against `http://localhost:3000/health`.

## Limitations and non-goals

- CreatorCrate is designed for one self-hosted operator, not multi-user collaboration or public sharing.
- It indexes files that you manage on disk; it is not a cloud storage or synchronization service.
- Authentication does not replace network controls or TLS.
- Managed SQLite backups are not full-system backups.
- CreatorCrate does not synchronize with external publishing platforms.

## Contributing

Use pnpm 11.21.0 and Node.js 24.19.0. Before submitting a change, run the narrowest relevant tests; the full suite is:

```bash
pnpm test
```

Keep application data and project files out of Git, and preserve the separation between filesystem media and SQLite metadata when changing workflows.
