# Cue — Design Document

> Status: **Draft v0.1** · 2026-11-29
> Cue is a self-hosted web UI and API for running scripts: define a script and its parameters in a file, and Cue gives it a form, access control, live output, history, artifacts, schedules and an API.
> It is a clean-break redesign inspired by [bugy/script-server](https://github.com/bugy/script-server). It does not share code with it and is not API- or config-compatible with it.

---

## 1. Goals and non-goals

### Goals
- **Single binary, zero-config start.** `cue serve` with a directory of script definitions gives you a working instance.
- **Runs survive the server.** Restarting or upgrading the server never kills or orphans a running script.
- **Config as code.** Script definitions, access grants and file-defined schedules live in reviewable TOML files, and `cue validate` checks them in CI.
- **A designed API, not a UI backend.** A versioned REST API with an OpenAPI spec, usable on its own from CI, other services or the CLI.
- **Predictable execution.** The exact argv is visible before a run starts. Parameters are never split or passed through a shell unless the script opts in.
- **Secure by default.** Access is denied unless granted, secrets are masked before output reaches disk, and the server refuses to run without auth on a public interface.

### Non-goals for v1
These are deferred, with the extension points noted:

| Deferred | Extension point kept in v1 |
|---|---|
| Remote runners | Server↔runner protocol trait (§4.3) |
| Postgres, HA, multiple server processes | Repository trait over storage (§9) |
| Windows runner | `Platform` trait in supervisor (§4.2) |
| Approval gates | `pending` run state (§7.1) |
| UI editing of script definitions | File-backed config with stable IDs (§5) |
| `http` value sources | `Source` enum (§6.3) |
| LDAP, TOTP, IdP-issued bearer tokens | Auth `Mode` / token verifier traits (§10) |
| script-server config import | — |
| Multi-tenancy (orgs/workspaces) | — |

### Platforms
The runner supports **Linux and macOS** (POSIX). The server, API and UI are platform-neutral.

---

## 2. Glossary

| Term | Meaning |
|---|---|
| **Script** | A definition (TOML) describing a command, its parameters, limits and access. Identified by a stable `id`. |
| **Run** | One execution of a script with a set of parameter values. |
| **Supervisor** | A small detached process that owns exactly one run's child process. |
| **Runner** | The component that accepts runs, enforces concurrency, and spawns and talks to supervisors. It runs in-process in v1. |
| **Run dir** | On-disk directory for one run, written by its supervisor. |
| **Source** | Where a parameter's options or default come from (static, command, files). |
| **Artifact** | A file produced by a run and kept for download. |
| **Result** | Optional structured JSON a script emits to summarize the run. |

---

## 3. Architecture overview

```
                ┌─────────────────────────── cue (single binary) ──────────────────────────┐
 Browser ──────►│  server (axum)                                                            │
 (SvelteKit SPA,│   ├─ REST /api/v1 + SSE /api/v1/events                                   │
  embedded)     │   ├─ auth (none|local|oidc|proxy), sessions, tokens, authz               │
 CLI / CI ─────►│   ├─ config loader (TOML, hot reload, validation, param graph)           │
                │   ├─ resolver (sources, cache)                                            │
                │   ├─ scheduler, notifier, retention, audit                                │
                │   └─ storage (SQLite via repository traits)                               │
                │            │  RunnerApi (versioned protocol)                              │
                │            ▼                                                              │
                │  runner (in-process in v1)                                                │
                │   ├─ queue + concurrency (global, per-script, concurrency_key)           │
                │   └─ supervisor client (unix sockets)                                     │
                └────────────┼──────────────────────────────────────────────────────────────┘
                             │ spawn `cue supervise <run-dir>` (setsid, detached)
                             ▼
                   supervisor ── owns ──► script process group (pipes or PTY)
                     │  writes run dir: meta.json, output.frames, output.log, exit.json, artifacts/
                     └─ listens on run-dir/control.sock (stream output, stdin, resize, stop, kill)
```

**Key properties**
- The supervisor never touches the database. The run dir is its only durable output, which keeps it simple and avoids database write contention.
- On startup the server **reconciles**. It scans run dirs for runs that are still active, reconnects to live `control.sock`s, records exits that happened while it was down, and marks runs whose supervisor vanished without an exit record as `lost`.
- In remote mode later, the runner moves to another host and the `RunnerApi` is carried over the network. Supervisors don't change.

---

## 4. Execution

### 4.1 Run directory layout

```
<data_dir>/runs/<yyyy>/<mm>/<run-id>/
  meta.json          # immutable: run id, script id + config hash, resolved argv/env (secrets masked), cwd, user, trigger, timestamps
  control.sock       # present while supervisor is alive
  supervisor.pid
  output.frames      # source of truth: framed chunks
  output.frames.idx  # sparse index: (byte_offset, timestamp) every N KB
  output.log         # plain concatenated output for humans/grep (masked)
  exit.json          # written last, atomically: {state, exit_code, signal, ended_at, truncated}
  result.json        # optional, copied from $RUN_RESULT_JSON
  params.json        # $RUN_PARAMS_JSON (secret values included; mode 0600, deleted at exit)
  artifacts/         # $RUN_ARTIFACTS_DIR
  inputs/            # uploaded files for `file` params
```

`exit.json` is written via a temp file and rename, so its presence is the commit point for "run finished." Compression of finished output is deferred (it would add a C dependency). Use filesystem compression (btrfs/zfs) if needed.

**Output path.** The server streams output by *tailing `output.frames` from disk*, not over the control socket. Live output, replay and resume after a server restart all use the same code path. The control socket carries only control messages (stop, kill, stdin, resize, status).

**Run IDs** are ULIDs: sortable, unique without coordination, and safe in URLs.

### 4.2 Supervisor

`cue supervise <run-dir>` is a hidden subcommand of the same binary.

1. It double-forks / `setsid()` to detach from the server's session and process group.
2. It reads `meta.json` and starts the script in a **new process group**:
   - **pipes mode** (default): stdout and stderr are captured separately, and stdin is `/dev/null` unless `stdin` is enabled.
   - **pty mode** (`interactive = true`): a single PTY stream with a window size.
3. It writes frames as output arrives. **Masking** (secret parameter values, and environment values marked secret) is applied before bytes reach disk or any client.
4. It serves `control.sock` with a small length-prefixed protocol carrying `Attach{from_offset}`, `Stdin{bytes}`, `Resize{cols,rows}`, `Stop`, `Kill` and `Status`.
5. **Stop** sends SIGTERM to the process group, waits `stop_grace` (default 10s), then sends SIGKILL. **Kill** sends SIGKILL immediately. **Timeout** runs the stop sequence and records `timed_out`.
6. It enforces `max_output`. Past the limit, output is dropped, a truncation marker is written, the run continues, and `exit.json.truncated = true`.
7. On exit it collects artifacts (`collect` globs, §8), writes `exit.json`, removes `control.sock` and exits.

Platform specifics (process groups, PTY, signals, later cgroups on Linux) sit behind a `Platform` trait.

**Frame format** (`output.frames`):

```
u8  stream   (0=stdout, 1=stderr, 2=pty, 3=system)
u64 ts_us    (unix micros)
u32 len
[len] bytes
```

The SSE `id` is the byte offset into the *logical output*, the concatenation of payloads, so clients resume exactly where they left off.

### 4.3 Runner and protocol

```rust
#[async_trait]
trait RunnerApi {
    async fn hello(&self, proto: ProtoVersion) -> Result<RunnerInfo>;
    async fn submit(&self, spec: RunSpec) -> Result<RunHandle>;        // queued or starting
    async fn attach(&self, run: RunId, from: u64) -> Result<OutputStream>;
    async fn input(&self, run: RunId, ev: InputEvent) -> Result<()>;  // stdin / resize
    async fn stop(&self, run: RunId, mode: StopMode) -> Result<()>;
    async fn events(&self) -> Result<RunnerEventStream>;              // state transitions
    async fn reconcile(&self) -> Result<Vec<RunStatus>>;
}
```

The protocol is versioned from the first commit (a `hello` handshake). The v1 runner is an in-process implementation. A remote runner later implements the same trait over a network transport (e.g. gRPC or WebSocket with mTLS).

**Concurrency** is enforced by the runner:
- global `runner.max_concurrent`
- per-script `max_concurrent`, `on_limit = "queue" | "reject"`
- per-script `concurrency_key` (a template, e.g. `"{env}"`), which limits concurrency per distinct key value

---

## 5. Script definitions (config as code)

### 5.1 Layout

```
<config_dir>/
  server.toml                # server settings (§12)
  access.toml                # groups, grants
  scripts/
    deploy.toml              # one script per file (subdirectories allowed)
    backups/nightly.toml
```

- Files are the **source of truth**. They are hot-reloaded on change, detected by polling mtimes every 2s (no file-watcher dependency). An invalid file is reported, and the **last valid version stays active**.
- The script `id` comes from an explicit `id` field, or from the file path (`backups/nightly`). IDs are stable across edits so history stays linked.
- Each run records the **config hash** of the definition it ran with.
- The UI is read-only for definitions in v1.

### 5.2 Example

```toml
id = "deploy"
name = "Deploy service"
description = "Roll out a service to an environment."
tags = ["prod", "deploy"]
group = "Deployments"              # catalog section

command = ["./deploy.sh", "--env", "{env}", "{?dry_run:--dry-run}", "{services...}"]
cwd = "/opt/ops"
env = { DEPLOY_TOKEN = "{token}", LOG_FORMAT = "plain" }
shell = false                       # default; true = command is a single string run via /bin/sh -c (explicit opt-in)

timeout = "30m"
stop_grace = "15s"
max_concurrent = 1
on_limit = "queue"
concurrency_key = "{env}"
max_output = "100MB"
interactive = false

artifacts = ["report.html", "*.csv"]
collect = ["/var/reports/{env}/*.pdf"]

[[params]]
name = "env"
type = "choice"
label = "Environment"
required = true
options = { static = ["staging", "prod"] }
default = "staging"

[[params]]
name = "services"
type = "multi_choice"
label = "Services"
options = { command = ["./list-services.sh", "{env}"], ttl = "60s", timeout = "5s" }

[[params]]
name = "dry_run"
type = "bool"
default = true

[[params]]
name = "token"
type = "secret"
required = true
visible_if = { env = "prod" }

[[schedules]]
id = "nightly-staging"
cron = "0 2 * * *"
timezone = "Europe/Berlin"
params = { env = "staging", services = ["api", "web"], dry_run = false }
run_as = "service:scheduler"

[[notify]]
on = ["failed", "timed_out"]
channel = "ops"
```

### 5.3 Validation (`cue validate`)
- TOML schema (also published as JSON Schema, generated from the serde types)
- template references point at real parameters, and `...` is used only on lists
- the parameter dependency graph has no cycles
- `command` sources don't reference `secret` params unless `allow_secret_inputs = true`
- `collect` paths are inside the configured `allowed_collect_roots`
- grants reference known groups, tags and scripts
- exit code is non-zero on any error, and output can be JSON for CI annotations

---

## 6. Parameters

### 6.1 Types

| Type | Options | Template value |
|---|---|---|
| `text` | `multiline`, `pattern`, `min_len`, `max_len`, `validate` (`ipv4`, `ipv6`, `cidr`, `email`, `url`, `hostname`) | the string |
| `secret` | `pattern`, `min_len`; always masked, never cached or logged | the string |
| `int`, `float` | `min`, `max`, `step` | decimal |
| `bool` | — | used with `{?name:...}` |
| `choice` | `options`, `allow_custom` | the value |
| `multi_choice` | `options`, `min`, `max` | list (`{name...}`) |
| `date`, `datetime` | `format` (strftime), `min`, `max` | formatted |
| `file` | `max_size`, `accept` | path to uploaded file in `inputs/` |
| `path` | `options = { files = {...} }`, `kind = file\|dir`, `multiple` | absolute path(s) |

Common fields: `name`, `label`, `description`, `required`, `default`, `group` (form section), `visible_if`. A parameter hidden by `visible_if` is omitted from argv and env, and from `$RUN_PARAMS_JSON`.

### 6.2 Templates
Templates are used in `command`, `env`, `concurrency_key`, `collect` and `command` sources.

| Syntax | Meaning |
|---|---|
| `{x}` | Exactly one argv element (or a substring of one) holding the value of `x`. Never split or shell-interpreted. |
| `{x...}` | Must be a whole argv element. Expands a list into N elements (zero if empty). |
| `{?x:text}` | Whole element. Included as `text` (which may itself contain `{y}`) when `x` is truthy or set, otherwise omitted. |
| `{{` / `}}` | Literal braces. |

Every run also gets these environment variables:

| Variable | Contents |
|---|---|
| `RUN_ID` | the run's ULID |
| `RUN_PARAMS_JSON` | path to a 0600 JSON file with all visible values (secrets included) |
| `RUN_ARTIFACTS_DIR` | directory whose contents become artifacts |
| `RUN_RESULT_JSON` | path the script may write a result to (§8.2) |
| `CUE_USER` | audit name of the triggering identity |
| `CUE_TRIGGER` | `manual`, `schedule:<id>`, `api_token:<id>` or `retry_of:<run>` |

The API and UI show a **resolved command preview** (secrets masked) before submitting, and store it in `meta.json`.

### 6.3 Sources and dependencies

```toml
options = { static = ["a", "b"] }
options = { command = ["./list.sh", "{env}"], ttl = "60s", timeout = "5s", max_bytes = "1MB" }
options = { files = { root = "/srv/backups/{env}", glob = "*.tar.zst", recursive = false } }
```

- **Dependencies** are inferred from the template references in a source. The graph is built and checked for cycles at load time.
- A `command` source prints one value per line, or a JSON array of strings or `{value, label}` objects.
- Sources run through the runner with the same OS identity as runs, under the `timeout`, `max_bytes` and concurrency limits. They don't create run records.
- **Cache key** = (script id, config hash, param name, values of its dependencies). TTL comes from the config, defaulting to 0 (no cache).
- A source failure becomes a **field-level error**. The rest of the form keeps working.
- `default` may also be a source, which uses the first value.

### 6.4 Resolution API

`POST /api/v1/scripts/{id}/resolve`

```json
// request
{ "values": { "env": "prod" }, "changed": ["env"] }
// response
{
  "fields": {
    "services": { "visible": true, "options": [{"value":"api"},{"value":"web"}], "error": null },
    "token":    { "visible": true, "required": true }
  },
  "errors": { "token": "required" },
  "preview": { "argv": ["./deploy.sh","--env","prod","--dry-run"], "env": {"DEPLOY_TOKEN":"••••"} }
}
```

It is stateless, and the client debounces calls. On `POST /runs` the server **resolves and validates everything again**. Client-side validation is a convenience only.

---

## 7. Runs

### 7.1 State machine

```
pending ──► queued ──► starting ──► running ──► succeeded
   │           │           │            ├────► failed       (non-zero exit)
   │           │           │            ├────► stopped      (user stop)
   │           │           │            ├────► killed       (user kill)
   │           │           │            ├────► timed_out
   │           │           └────────────┴────► lost         (supervisor vanished, no exit.json)
   └───────────┴─────────────────────────────► cancelled    (removed before start)
skipped  (schedule fired but permission/param check failed; terminal, never ran)
```

`pending` is reserved for approval gates and unused in v1.

### 7.2 Output streaming
- `GET /api/v1/runs/{id}/output`
  - `Accept: text/event-stream`: SSE. Replays from disk, then switches to the live stream. `id:` is the byte offset, and `Last-Event-ID` resumes. Query parameters: `streams=stdout,stderr` and `timestamps=1`.
  - `Accept: text/plain`: a download, with an optional `?from=&to=` byte range.
- `GET /api/v1/runs/{id}/terminal`: a **WebSocket**, only for `interactive` runs. It carries output, stdin and resize events, and needs the `run_interactive` permission.

---

## 8. Artifacts and results

### 8.1 Artifacts
- Anything in `$RUN_ARTIFACTS_DIR` at exit is kept.
- `artifacts = [globs]` declares expected outputs, so the UI shows placeholders and marks missing ones.
- `collect = [templated globs]` copies files from outside the run dir at exit. They must be inside `allowed_collect_roots`.
- Downloads use **short-lived signed URLs** (`/a/{token}`) so they work in `<img>` tags and curl. Access follows `view_runs`.
- **Previews:** images, text, CSV, JSON, and Markdown rendered with sanitization. **HTML** is served from `/a/...` with `Content-Security-Policy: sandbox` and shown in a sandboxed iframe, so a malicious report can't read the session.

### 8.2 Result

The script may write `$RUN_RESULT_JSON`:

```json
{
  "summary": "Deployed 3 services to prod",
  "status": "warning",
  "fields": { "version": "1.4.2", "hosts": 3 },
  "links": [{ "label": "Grafana", "url": "https://..." }]
}
```

It's validated and size-capped (64KB). The UI shows it as a result card above the output. It's stored in SQLite, so `fields` can be filtered in history.

---

## 9. Storage

- **SQLite** in WAL mode via `rusqlite` (bundled SQLite, few dependencies), with embedded SQL migrations tracked in `PRAGMA user_version` (`cue migrate`, also run automatically on `serve`). Queries are covered by tests rather than compile-time checks.
- All access goes through **repository traits** (`RunRepo`, `UserRepo`, `ScheduleRepo`, `AuditRepo`, …) so Postgres can be added later.
- Exactly **one server process** owns the database in v1. Startup takes a lock file.

**Core tables (sketch)**

| Table | Purpose |
|---|---|
| `runs` | id, script_id, config_hash, state, trigger, user_id, token_id, schedule_id, retry_of, concurrency_key, queued_at, started_at, ended_at, exit_code, signal, truncated, result_summary, result_status |
| `run_params` | run_id, name, value_json (secrets stored as a redacted marker only) |
| `run_result_fields` | run_id, key, value (for filtering) |
| `artifacts` | run_id, path, size, mime, sha256 |
| `users` | id, kind (local/oidc/proxy/service), subject, display_name, email, password_hash, disabled, last_interactive_login_at |
| `groups`, `user_groups` | local groups, and memberships snapshotted from IdP claims |
| `sessions` | id_hash, user_id, created_at, last_seen_at, expires_at, ip, user_agent |
| `api_tokens` | id, kind (personal/service), owner_user_id, name, hash, scopes_json, expires_at, last_used_at, revoked_at |
| `schedules` | user-created schedules (file-defined ones live in config and are mirrored for history linking) |
| `subscriptions` | user notification subscriptions |
| `audit_events` | append-only (§11) |

Run dirs hold output and artifacts. SQLite holds everything that needs querying.

---

## 10. Identity, auth and authorization

### 10.1 Auth modes (one per deployment)

| Mode | Behaviour |
|---|---|
| `none` | Everyone is an anonymous admin. **Refuses non-loopback binds** unless `--insecure-no-auth`. |
| `local` | Users in SQLite with argon2id hashes. Managed via `cue user ...` and the admin UI. `cue import-htpasswd` imports existing users. |
| `oidc` | *Cargo feature `oidc`, off in the minimal build.* `proxy` mode with oauth2-proxy or Authelia forward-auth covers the same IdPs with no OIDC code in Cue. Generic OIDC (tested against Keycloak, Authelia and Authentik). Authorization code + PKCE. The user is created or updated on login from `sub`, email, name and a configurable groups claim. |
| `proxy` | Trusts `X-Forwarded-User` / `X-Forwarded-Groups` (configurable names) **only from `trusted_proxies` CIDRs**. |

### 10.2 Sessions
Sessions are **server-side rows**, sent as an `HttpOnly; Secure; SameSite=Lax` cookie holding a random ID (only its hash is stored). Requests that change state need a CSRF token (double-submit or header check). Users and admins can list and revoke sessions.

### 10.3 API tokens
- `Authorization: Bearer cue_<prefix>_<secret>`. Stored as hashes and shown once.
- **Personal tokens** act as their owner, with permissions from the owner's **group snapshot at their last interactive login**.
- **Service tokens** are owned by the system and created by admins, limited to specific scripts or tags and permissions. They don't depend on any person's account.
- Tokens **expire** (default 90 days, with a configurable maximum) and can be revoked.
- **Inactivity cutoff:** in `oidc` and `proxy` modes a personal token stops working if its owner hasn't logged in interactively for `token_inactivity_days` (default 30). This bounds the offboarding gap without integrating with the IdP.
- Roadmap: accept IdP-issued JWT access tokens (validated against the IdP's JWKS) for machine identities.

### 10.4 Authorization

```toml
# access.toml
[groups]                       # local groups (merged with IdP/proxy groups by name)
ops = ["alice", "bob"]

[[grant]]
groups = ["ops"]
tags = ["prod"]
permissions = ["view", "run", "view_runs:all", "stop_runs:own", "schedule"]

[[grant]]
groups = ["dev"]
scripts = ["deploy"]
permissions = ["view", "run", "view_runs:own"]

[admins]
groups = ["platform-admins"]
```

- **Script permissions:** `view`, `run`, `run_interactive`, `view_runs:own|all`, `stop_runs:own|all`, `schedule`.
- **Global permissions:** `admin`, `audit:read`.
- **Deny by default.** A script with no grants is visible to admins only.
- Grants can also go inline in a script file as `[[access]]`.
- Permissions are evaluated **on every request and every time a schedule fires**.

---

## 11. Scheduling, notifications, audit, retention

### 11.1 Scheduling
- **File-defined** (`[[schedules]]` in the script's TOML): read-only in the UI and run as `run_as` (a service identity).
- **User-created** (SQLite): need `schedule`. They run **as the owner** and can be paused or deleted by the owner or an admin.
- Cron (5 fields) plus shorthands (`@daily`, `every 15m`), with a `timezone` per schedule and one-off `at` times.
- `on_missed = "skip" | "run_once"` (default `skip`), with no flood of catch-up runs.
- When a schedule fires: check the owner is active and has `run`, then **re-validate the stored params** against the current config. On failure, record a `skipped` run with the reason and notify the owner and admins.
- Overlap is handled by the script's concurrency settings.

### 11.2 Notifications
Channels are defined in `server.toml`:

```toml
[channels.ops]
type = "apprise"               # also: "webhook" (HMAC-SHA256 signed JSON), "ntfy". Email goes via Apprise (no SMTP client in Cue).
url  = "http://apprise:8000/notify/ops"
```

- Rules are set per script or per tag with `[[notify]] on = [...] channel = "..."`. Events: `started`, `succeeded`, `failed`, `stopped`, `killed`, `timed_out`, `lost`, `skipped`.
- Users can subscribe to scripts in the UI (email or a personal webhook).
- Delivery is async with retry and backoff. Failures are logged and surfaced in the admin UI.

### 11.3 Audit
`audit_events` is append-only: `ts, actor_user_id, actor_token_id, ip, action, target_kind, target_id, details_json`. It covers logins and logouts, run start/stop/kill, schedule changes, token creation and revocation, user, group and session changes, and config reloads (with the content hash). Viewable with `audit:read`. It can optionally be mirrored as JSON lines to stdout or a file.

### 11.4 Retention
- Global defaults, overridable per script: `keep_days = 90`, `keep_runs = 1000` (whichever limit hits first), `keep_artifacts_days = 30`.
- Audit events are kept for `audit_keep_days = 365`.
- A background job deletes database rows and run dirs together. Disk usage is shown in the admin UI.

---

## 12. API (v1)

Conventions:
- JSON, under `/api/v1`, with resource nouns
- Errors as **RFC 9457** `application/problem+json`
- **Cursor pagination** (`?cursor=&limit=`)
- `Idempotency-Key` on `POST /runs`
- **OpenAPI 3.1**, hand-written (`docs/openapi.yaml`, spec-first), served at `/api/v1/openapi.json`. A test checks that every route is documented.
- Frontend API types are hand-written TypeScript in v1 (a generator would add npm dependencies)

| Method & path | Purpose |
|---|---|
| `GET /scripts` | Catalog (filtered by `view`), with search, tags and groups |
| `GET /scripts/{id}` | Definition: params, schedules, permissions for the caller |
| `POST /scripts/{id}/resolve` | Resolve form state (§6.4) |
| `POST /runs` | Start a run `{script, params}` (multipart if there are `file` params) |
| `GET /runs` | History: filter by script, user, state, trigger, time range, result fields |
| `GET /runs/{id}` | Run detail, including result and artifacts |
| `POST /runs/{id}/stop`, `/kill`, `/retry` | Lifecycle actions |
| `GET /runs/{id}/output` | SSE or plain text (§7.2) |
| `GET /runs/{id}/terminal` | WebSocket for interactive runs |
| `GET /runs/{id}/artifacts`, `POST /runs/{id}/artifacts/{path}/link` | List artifacts, or create a signed link |
| `GET/POST /schedules`, `GET/PATCH/DELETE /schedules/{id}` | User schedules, plus read-only file schedules |
| `GET /events` | SSE: run state changes and queue updates the caller can see |
| `GET /me`, `GET/POST/DELETE /me/tokens`, `GET/DELETE /me/sessions`, `GET/PUT /me/subscriptions` | Self-service |
| `GET/POST/PATCH /admin/users`, `/admin/groups`, `/admin/tokens`, `/admin/sessions` | Admin |
| `GET /admin/audit`, `GET /admin/config/status`, `GET /admin/storage` | Admin |
| `GET /auth/info`, `POST /auth/login`, `POST /auth/logout`, `GET /auth/oidc/callback` | Auth |

Not versioned: `/healthz`, `/readyz`, `/metrics`.

---

## 13. Frontend

- **SvelteKit** (static adapter, SPA) + TypeScript + **plain CSS** (design tokens as custom properties, no Tailwind). Output is rendered by our own ANSI-to-HTML renderer. **xterm.js** is added only with interactive PTY mode.
- Built assets are **embedded in the binary** by a `build.rs` that generates `include_bytes!` tables, and served with long-cache hashed filenames.
- **v1 screens:**
  1. **Catalog**: search, tag and group filters, favorites, recent runs per script.
  2. **Run form**: live resolution, field groups, `visible_if`, field-level source errors, a resolved-command preview, and prefill from the URL (`/scripts/deploy?env=prod`).
  3. **Run view**: live terminal, stdout/stderr filter, timestamps toggle, result card, artifacts with previews, stop, kill, and re-run with the same params.
  4. **History**: filters (script, user, state, trigger, date range, result fields) and cursor pagination.
  5. **Schedules**: list, create from the run form ("schedule this"), pause, delete.
  6. **Profile**: tokens, sessions, subscriptions.
  7. **Admin**: users, groups, tokens, sessions, audit log, config validation status, storage.
- Dark mode, mobile-friendly layouts, keyboard navigation, and live updates via `/api/v1/events`.

---

## 14. Server config and CLI

```toml
# server.toml  (any key overridable via env: CUE__AUTH__MODE=oidc)
listen = "127.0.0.1:7070"
public_url = "https://cue.example.com"
config_dir = "/etc/cue"
data_dir = "/var/lib/cue"
allowed_collect_roots = ["/var/reports"]

[auth]
mode = "oidc"
token_inactivity_days = 30
[auth.oidc]
issuer = "https://auth.example.com/realms/ops"
client_id = "cue"
client_secret_file = "/run/secrets/cue-oidc"
groups_claim = "groups"

[runner]
max_concurrent = 16

[retention]
keep_days = 90
keep_runs = 1000
keep_artifacts_days = 30
audit_keep_days = 365

[log]
format = "json"   # or "pretty"
```

**CLI** (`cue`):

| Command | Purpose |
|---|---|
| `serve` | Run the server |
| `validate [--json]` | Validate the config dir (for CI) |
| `migrate` | Apply database migrations |
| `user add\|disable\|enable\|reset-password\|list` | Manage local users |
| `token create\|list\|revoke` | Manage API tokens |
| `run <script> -p k=v [--follow]` | Start a run on a server via the API |
| `import-htpasswd <file>` | Import local users |
| `supervise <run-dir>` | Internal; hidden |

---

## 15. Observability
- `/healthz` (the process is alive) and `/readyz` (database is writable, runner is responding, config is loaded).
- Prometheus `/metrics`: `cue_runs_total{script,state}`, `cue_run_duration_seconds`, `cue_runs_active`, `cue_queue_depth`, `cue_source_resolve_seconds`, `cue_config_reload_errors_total`.
- `tracing` logs in JSON or pretty format, with request and run IDs in spans. Optional OpenTelemetry export (cargo feature `otel`).

---

## 16. Security notes
- No shell by default. `shell = true` is explicit, flagged in the UI, and rejected for scripts that use `secret` params unless `allow_secret_inputs = true`.
- Secrets are masked in the supervisor before output reaches disk. They're never written to SQLite, never in the cache, and never in `meta.json`. `params.json` is 0600 and deleted at exit.
- `collect` and `path` sources are confined to the configured roots, with symlinks resolved before the check.
- HTML artifacts are sandboxed. Signed artifact links are short-lived and bound to a run and path.
- `none` auth refuses public binds. `proxy` auth trusts headers only from configured CIDRs.
- Cue does not sandbox scripts. They run as the Cue service user, so run Cue as a dedicated low-privilege user. (Linux cgroup and namespace limits are a possible later addition behind the `Platform` trait.)

---

## 17. Workspace layout

```
cue/
  Cargo.toml              # workspace
  flake.nix               # dev shell (rust, node, pnpm, sqlite)
  crates/
    cue-core/             # domain types, config model + loader, templates, param graph, validation (no I/O beyond fs reads)
    cue-supervisor/       # supervisor process: spawn, frames, masking, control socket
    cue-runner/           # RunnerApi trait + in-process impl, queue, concurrency, supervisor client
    cue-server/           # axum app: API, auth, storage (sqlx), scheduler, notifier, retention, embedded web
    cue-cli/              # the `cue` binary: clap subcommands wiring everything together
  web/                    # SvelteKit app
  examples/config/        # example server.toml, access.toml, scripts/
  docs/DESIGN.md
```

Allowed runtime crates (see §21 before adding anything): `tokio`, `axum`/`hyper`, `serde`, `serde_json`, `toml`, `rusqlite` (bundled), `rustix`, `tracing` (core only), RustCrypto (`argon2`, `sha2`, `hmac`), `getrandom`. Feature-gated: `oidc` (`openidconnect`), `otel`.

---

## 18. Testing
- **cue-core:** unit tests plus randomized tests (in-tree PRNG, §20) for the template engine (round-trips, no splitting, list expansion) and the parameter graph (cycle detection, resolution order).
- **cue-supervisor / cue-runner:** integration tests running real shell scripts in temp dirs. They cover the stop/kill/timeout sequence, process-group cleanup (grandchildren die), masking, output caps, PTY mode, and **a server restart mid-run** (reconcile reconnects and records the exit).
- **cue-server:** API tests against a temporary SQLite database, plus contract tests validating responses against the generated OpenAPI spec. Auth flows are tested against a Keycloak container in CI (optional job).
- **web:** Playwright end-to-end tests for the catalog, run form, run view, history and schedules.
- **CI:** `cargo fmt`, `clippy -D warnings`, tests, `cue validate examples/config`, the web build, and Playwright.

---

## 19. Build plan

| Phase | Scope | Exit criteria |
|---|---|---|
| **0. Skeleton** | Workspace, flake, CI, the `cue` CLI with stub subcommands, axum `/healthz`, an empty SvelteKit app embedded | `cargo build` produces one binary serving a placeholder UI |
| **1. Core** | Config model and loader, templates, param types, validators, the dependency graph, `cue validate` | Example config validates, and bad configs give clear errors |
| **2. Execution** | Supervisor (pipes), run dirs, frames, masking, stop/kill/timeout, in-process runner, reconcile | Runs survive a server restart in an integration test |
| **3. API v1 (no auth)** | SQLite, `/scripts`, `/resolve`, `/runs`, SSE output, `/events`, OpenAPI, CLI `run` | End-to-end run via curl and the CLI |
| **4. Frontend v1** | Catalog, run form, run view, history | Usable for a single user |
| **5. Auth & authz** | local, oidc, proxy, sessions, CSRF, tokens, access.toml, audit | Keycloak and Authelia login works, and permissions are enforced |
| **6. Ops features** | Artifacts and results, schedules, notifications, retention, PTY mode, metrics | Feature-complete v1 |
| **7. Hardening & release** (built) | Playwright tests, docs ([config reference](config.md)), packaging (static musl binary, Docker, Nix, systemd). macOS/arm64 builds, Homebrew and `cargo-dist` are deferred. | 1.0 |

---

## 20. Dependency policy (supply chain)

**Principle: minimal, not zero.** Depend on large, heavily reviewed projects for the hard, security-critical parts (async runtime, HTTP, serialization, SQLite, crypto, TLS). Write the easy convenience parts ourselves.

**Rust**
- New runtime dependencies need a justification in the PR: what it does, its transitive count (`cargo tree -p <crate> -e normal`), who maintains it, and why our own code would be worse.
- Prefer crates from tokio-rs, serde-rs, rust-lang, RustCrypto, rustls and bytecodealliance.
- Disable default features. Enable only what is used.
- Optional heavy integrations (`oidc`, `otel`) are cargo features, off by default.
- Dev-dependencies count too, because they run on developer and CI machines. Randomized tests use a small in-tree PRNG instead of `proptest`.
- `cargo deny check` (advisories, licenses, sources, duplicate bans) in CI. `cargo vet` once the graph is small enough to audit.
- `Cargo.lock` committed. CI and releases build with `--locked`. Releases use `cargo auditable`.
- Dependencies are updated on a schedule (monthly), not as soon as releases appear.

**npm (build-time only; nothing from npm runs on the server)**
- `minimumReleaseAge` of 7 days in `pnpm-workspace.yaml`, so freshly published (possibly compromised) versions are never installed.
- Install scripts are blocked (pnpm default), with an explicit allowlist (currently empty).
- `--frozen-lockfile` in CI.
- Code that ships to users is limited to Svelte's runtime plus our own code.

**CI**
- GitHub Actions pinned to commit SHAs. `permissions: contents: read` by default.
- Release builds run in the Nix sandbox (hermetic, no network after fetch).

## 21. Open questions
- Exact control-socket wire format (a hand-rolled length-prefixed protocol vs `postcard`/`bincode` framing).
- Whether `float` needs a decimal mode (exact representation for money-like values).
- Whether to ship a JSON Schema for editors (TOML LSP via `taplo`) in v1 or v1.1.
- Final decision on compressing `output.frames` vs keeping it uncompressed for fast seeking (zstd seekable format is an option).

---

## 22. Implementation notes (MVP, 2026-11-30)

What phases 0–4 actually built, and where it differs from the sections above:

| Area | As built |
|---|---|
| Crates | `cue-core`, `cue-supervisor`, `cue-server`, `cue-cli`. The runner is a module in `cue-server` (`runner.rs`) rather than its own crate. The protocol boundary is the run dir plus the control socket, which is what a remote runner would carry. |
| Run dir | Flat: `<data_dir>/runs/<run-id>/` (no year/month nesting; retention keeps it bounded). A relative `data_dir` resolves against the config dir. |
| Control socket | `<run-dir>/control.sock`, or a short deterministic fallback in the temp dir when that path exceeds the OS limit for Unix sockets (`spec::socket_path`). |
| Supervisor failures | If the supervisor can't start (bad spec, bind failure), it still writes a `failed` `exit.json` with the reason. `lost` is reserved for a supervisor that vanished. |
| States | `starting` is not persisted. Runs go `queued → running` when the supervisor is spawned. |
| Run IDs | ULIDs, monotonic within a process, so the FIFO queue order is exact. |
| Shell | There is no `shell = true` field. Use the explicit `["sh", "-c", "<script>", "_", "{param}"]` pattern, which keeps values out of the script text. Literal `{`/`}` in templates are written `{{`/`}}`. |
| Sources | Command sources run in the server process with timeout, output cap and TTL cache. Moving them behind the runner protocol is future work. |
| Logging | Our own minimal stderr logger. `tracing` was dropped to keep dependencies down. |
| Auth (phase 5) | Built: `none`, `local` and `proxy` modes. Passwords are argon2id. Session ids and API tokens are random secrets stored only as BLAKE2b hashes. Sessions end after `session_idle` (7d) without use, or `session_max` (30d) after login. CSRF protection has two parts. Session requests need a per-session token in `X-CSRF-Token`. Every non-token request also gets a same-origin check on `Origin` and `Sec-Fetch-Site`; this includes `none` mode, so a website can't trigger runs on a loopback Cue. Failed logins are limited to 5 per username per 15 minutes. API tokens can't create tokens. Service tokens come from the CLI (`cue token create --service`) and get exactly their scope. The audit log records logins, failed logins, token changes and run create, stop and kill. |
| OIDC | Cargo feature `oidc` (`just build` enables it; `just build-minimal` leaves it out). Uses the authorization code flow with PKCE S256. `state` is single-use, expires after 10 minutes, and is tied to the browser by an HttpOnly `cue_oidc` cookie, which prevents login CSRF. `nonce`, `iss`, `aud`/`azp` and `exp` are checked. **The ID token's signature is not checked.** The token arrives directly from the token endpoint over TLS, which OIDC Core §3.1.3.7 allows in place of a signature check. This avoids JWKS and JWT crypto; IdP JWT bearer tokens would need it, and they stay on the roadmap. If the ID token has no groups claim, groups come from userinfo, and userinfo's `sub` must match. Discovery is fetched lazily and cached for an hour, so an unreachable IdP doesn't stop startup. The outbound client is hyper's client over rustls (ring) with compiled-in Mozilla roots plus an optional `ca_file`, with a 10s timeout and a 1 MB response limit. Plain-http issuers are allowed only on loopback unless `allow_insecure_http`. OIDC users are stored with kind `oidc`, keyed by username. A local user with the same name is the same account. Failures go back to `/login?error=…` and are audited. Logout is RP-initiated: if discovery advertises `end_session_endpoint`, `POST /auth/logout` returns `{"logout_url"}` with `id_token_hint` (the ID token is kept on the session row, server-side only), `client_id` and `post_logout_redirect_uri = <public_url>/login`. The UI follows it. Register that URI as a valid post-logout redirect at the IdP. TLS is covered by `cue-server/tests/tls.rs`, which runs a local rustls server with a test CA: trusted, unknown CA, wrong hostname, and discovery over TLS. |
| Auth gaps | Grants live only in `access.toml`; inline `[[access]]` in script files is not supported yet. Groups come from `access.toml` and proxy headers. There are no database groups and no user-admin UI; users are managed with `cue user`. A broken `access.toml` stops startup. On hot reload, a broken file keeps the previous grants and shows a config error. |
| Phase 6 (built) | **Retention:** an hourly job plus `POST /admin/retention`. Run dirs are derived from the run id under the runs dir, never taken from the database row. Artifacts expire before run records (`artifacts_pruned`). `keep_*` = 0 disables that limit. **Metrics:** hand-written Prometheus text format, off by default, optional bearer token. Counters come from run events; gauges are read at scrape time. `cue_source_resolve_seconds` isn't built. **Artifacts:** listing, streamed downloads that follow run visibility, `..` and symlink escapes refused (canonicalized). HTML and SVG get `Content-Security-Policy: sandbox`. Signed links are a keyed BLAKE2b MAC over (run, path, expiry), last 10 minutes, and use a per-process key, so they die on restart. **Result cards:** strictly validated and stored on the run. **Schedules:** in-tree cron and `every`/`at` parsing (`cron.rs`), and in-tree TZif plus POSIX-footer time zones (`tz.rs`); DST gaps are skipped and overlaps fire once. Firing state lives in `schedule_state`, so restarts don't repeat or lose firings. The tick runs every second, with a 60s grace before a firing counts as missed. User schedules must be at least 60s apart; file ones have no limit. **Notifications:** webhook (HMAC-SHA256 via `sha2` plus in-tree HMAC), ntfy and Apprise, with retries at 1s, 5s and 30s. Recent deliveries are kept in memory (`GET /admin/notifications`). User subscriptions aren't built. **UI:** result card, artifact list with previews and share links, Schedules page, "Schedule this", Admin page (storage, deliveries, audit). |
| Outbound HTTP | `httpc.rs` is always built (plain http). HTTPS needs the `tls` feature, which `oidc` and `just build` enable. Without it, `https://` channels fail with a clear message. |
| collect | Templated absolute globs (wildcards only in the last segment, no secret parameters) are rendered at submit into `collect.json`. When the run ends they are copied into the artifacts, before the end event. Only files inside `allowed_collect_roots` qualify, checked after canonicalizing, so `..` in parameter values and escaping symlinks are refused. Name clashes get `-1` suffixes; limits are 200 files and 1 GB. Problems go to a `_cue_collect.log` artifact. |
| Subscriptions | Personal subscriptions (`/me/subscriptions`, Profile page): script, events, `ntfy` or `webhook`, URL. URLs must match an admin-set prefix list (`[subscriptions] url_prefixes`, default `https://ntfy.sh/`, empty disables), which stops users pointing the server at internal addresses. The list is checked when a subscription is created and again at delivery. At delivery, a subscriber only gets runs they could see (`view_runs:all`, or `:own` for their own runs); disabled users get nothing. Email isn't built (use ntfy's email forwarding or an Apprise channel). |
| Not yet built | Nothing from the v1 plan. (`file` parameters were the last item; see "File uploads" below.) |
| Dependencies | 85 third-party crates in the default `cue` binary (Linux, normal deps); 96 with `tls`/`oidc` (what `just build` and the Docker image ship). Phase 6 added `sha2` and hyper's client half (`try-lock`, `want`). Before that: 82. The auth phase added 13 RustCrypto crates (argon2, BLAKE2b), and moving to rusqlite 0.41 for RUSTSEC-2026-0459 removed 3. The `oidc` feature adds 13 more (95): rustls, rustls-webpki, rustls-pki-types, ring, untrusted, getrandom 0.2 (pulled by ring, alongside our 0.3), tokio-rustls, webpki-roots, zeroize, subtle, once_cell, try-lock and want. webpki-roots' CA data is CDLA-Permissive-2.0, allowed in `deny.toml` for that crate only. 56 npm packages at build time, all published at least 7 days before install. `cargo deny` passes. Minimum Rust is 1.89 (rusqlite 0.41). |

### Containers (2026-11-30)

- `Dockerfile` has three stages. Node builds the UI (build-time only); Rust builds a static musl binary with `--features oidc`; the runtime is Alpine with `tini`, a non-root uid 10001 and busybox `sh` for scripts. The image is about 29 MB. Base images are pinned by digest, and `--locked` / `--frozen-lockfile` keep the build reproducible.
- **Image entrypoint:** it bootstraps an `admin` user in `local` mode when no users exist, and can wait for a file (`CUE_WAIT_FOR_FILE`).
- `deploy/compose` runs Cue, Authelia (OIDC provider) and Caddy (TLS) on `cue.localhost` / `auth.cue.localhost`.
  - A one-shot `setup` container uses the Authelia image's `authelia crypto` commands to generate every secret, a local CA and a certificate, and the users. Nothing secret lives in the repository.
  - Caddy carries network aliases for both hostnames, so Cue talks to the IdP over the same TLS path as the browser.
  - Verified end to end with curl as the browser: Cue to Authelia login, then the code exchange, a session, groups from the ID token (Authelia `claims_policy`), permission filtering, a script run in the container, logout through `logout_url`, and restarts reusing secrets.
- `auth.oidc.logout_url` was added for IdPs without an `end_session_endpoint` (Authelia 4.39).
- Stopping the container stops the runs inside it: they are reported as `lost`.

### Packaging (phase 7, 2026-11-30)

- **Nix:** `flake.nix` has `packages.default`, a `buildRustPackage` with `--features oidc`. The UI is a separate derivation whose pnpm dependencies are a fixed-output fetch (`fetchPnpmDeps`, `fetcherVersion = 5`); update its `hash` when `web/pnpm-lock.yaml` changes. In the Nix build, libsqlite3-sys links nixpkgs' SQLite instead of its bundled copy. Tests aren't run in the Nix build (CI runs them).
- **Static binary:** the Dockerfile's `binary` stage exports the musl `static-pie` binary from the same pinned build (`just release-binary`). `.github/workflows/release.yml` builds it on `v*` tags and publishes a GitHub release with `SHA256SUMS`. Only x86-64 is built for now; arm64 and macOS are not.
- **systemd:** `deploy/systemd/cue.service` uses `KillMode=process` so supervisors (and their runs) survive service restarts. This was verified with a transient user unit restarted mid-run. Light hardening (`ProtectSystem=full`, `NoNewPrivileges`, …) keeps scripts usable.

### Interactive runs and browser tests (2026-11-30)

- **PTY.**
  - `interactive = true` gives the script a PTY (rustix `pty` and `termios` features, no new crates).
  - The supervisor starts it through `cue pty-exec -- argv…`. That helper calls `setsid()` and `TIOCSCTTY` on stdin through rustix's safe wrappers, then execs the script. So the PTY is the controlling terminal: Ctrl-C reaches the foreground process group as SIGINT, and `/dev/tty` and job control work, with no `unsafe` code.
  - The slave side is opened with `O_NOCTTY` so it never becomes the supervisor's own terminal.
  - Output is the `pty` stream, masked like the others.
  - The control socket gains `input` and `resize` commands and no longer times out idle connections.
- **WebSocket.**
  - `GET /api/v1/runs/{id}/terminal` is served by `ws.rs`, an in-tree RFC 6455 server of about 200 lines on top of hyper's connection upgrade. axum's `ws` feature (tungstenite) would have added about 17 crates, including duplicate `digest` and `crypto-common` versions, `rand` and `zerocopy`. The in-tree version adds only RustCrypto `sha1` for the handshake key.
  - Output is replayed from the start and then followed, as binary frames. JSON `input` and `resize` text frames go to the supervisor.
  - Because browsers send cookies on cross-site WebSocket upgrades, the endpoint checks `Origin` against `Host`.
  - Only the run's owner with `run_interactive`, or an admin, may connect.
- **UI.** xterm.js (`@xterm/xterm` and `@xterm/addon-fit`, pinned, with no transitive dependencies) shows the terminal on the run page in place of the log view.
- **Browser tests.**
  - Playwright (`@playwright/test`, pinned to nixpkgs' `playwright-driver` version, 3 packages, dev-only).
  - `web/e2e/serve.sh` starts the release binary with a throwaway config and two users.
  - Six tests: login and logout, permission filtering, running a script with live output, the interactive terminal (typing into xterm.js), "Schedule this", and API tokens.
  - The dev shell provides nixpkgs' browsers; CI uses `playwright install --with-deps chromium`. Run locally with `just e2e`.

### Docs and hardening (phase 7, 2026-11-30)

- [docs/config.md](config.md) is the user reference: script files, templates, parameters, sources, schedules, `collect`, results, `server.toml`, `access.toml`, the CLI and environment variables. It was written from the serde types and validation code, not from §5–§6, which describe some things differently (`shell`, schedule `id`/`cron`, `files.recursive`, `step`, `date` `format`) that weren't built.
- Unknown keys in `[[params]]` are now errors, like everywhere else. Serde can't `deny_unknown_fields` on a struct with a flattened enum, so `ParamDef` keeps a catch-all map, which is checked against the keys each type accepts. A key valid for another type (`multiline` on an `int`) is an error too.
- Every CLI command accepts `-h`/`--help`.

### File uploads (2026-11-30)

- `type = "file"` with `accept` (extensions) and `max_size` (default 10 MB).
- **Two steps, no multipart.** `POST /scripts/{id}/uploads?param=&filename=` takes the raw body and returns `{id, name, size}`; `POST /runs` passes that id as the value. Multipart would have meant axum's `multipart` feature (`multer` and friends) or a hand-written parser; a raw body needs neither, and `curl --data-binary` and `fetch(url, {body: file})` both send it directly. The form uploads as soon as a file is picked, so the Run button stays a plain JSON request.
- **Limits while streaming.** A declared `Content-Length` over the limit is refused up front; otherwise the body is streamed to `<data_dir>/uploads/<id>.part` and cut off at the limit (413), so chunked uploads can't get round it. Upload needs `run` on the script, and sessions need the CSRF header like any other POST. At most 50 unused uploads per user.
- **Claiming.** `create_run` picks the run id first, then claims each upload with one `DELETE … RETURNING` (same user, script and parameter), so an upload is used at most once even with concurrent submits. The value becomes `<run_dir>/inputs/<name>` before the command is rendered; the runner moves the file there before the supervisor starts. If the run is then refused (`on_limit = "reject"`), the claim is put back. History shows the file name, not the path.
- **Names.** Basename only, `[A-Za-z0-9._-]` (anything else becomes `_`), no leading dots, at most 100 characters (keeping the extension). Two file parameters with the same name get `<param>-<name>`.
- **Cleanup.** The hourly retention pass deletes unused uploads after 24 hours (and stray `.part` files), and removes `inputs/` together with a run's artifacts.
- Not scheduled (in files or from the UI), not prefilled from links, and no default.
- **Fix found by the browser tests:** the SSE `end` event sent the bare run row, without `interactive` and `can_stop`. The run page replaces its run with that event, so when an interactive run ended, the live terminal was swapped for the log view (and the Stop button state was lost). It now sends the same view as `GET /runs/{id}`. This showed up as a ~1-in-4 flake in the interactive Playwright test.

### 0.2 work (2026-12-01)

- **`/readyz`** checks the database (`BEGIN IMMEDIATE; ROLLBACK`, which proves the file and journal are writable without changing anything), the runs dir (create and remove a probe file) and that the config has loaded. 503 lists which check failed, without details (it's unauthenticated); the details go to the log. `/healthz` stays a liveness check, and the Docker healthcheck still uses it.
- **`Idempotency-Key`** on `POST /runs`: an `idempotency` table keyed by (owner, key) stores a hash of the canonicalized JSON body and, once created, the run id. The key is reserved with `INSERT … ON CONFLICT DO NOTHING` before the run is started, so concurrent duplicates get 409 rather than a second run; a replay gets 200 and `Idempotent-Replayed: true`; a different body with the same key is 422. A failed request releases the key. Keys expire after 24 hours (hourly cleanup). Keys are 1–255 printable ASCII characters.
- **OpenAPI coverage test** (`openapi_tests.rs`): reads every `.route("…")` in the `api*.rs` sources (axum can't list routes) and compares them with `docs/openapi.json` in both directions. It caught the undocumented terminal endpoint, and then the new retry route.
- **`POST /runs/{id}/retry`** goes through the same path as `POST /runs` (re-resolved against the current config, permissions checked again, trigger `retry_of:<id>`). It needs `run` on the script and visibility of the original. Runs with secret or file values are refused with 422, since those values aren't kept. The run page has a Retry button next to "Run again" (which opens the prefilled form).
- **History filters**: `trigger` (a kind, `manual`/`api`/`schedule`/`retry_of`, or a full trigger), `since`/`until` on creation time (ms, or an ISO date/time in UTC; `until` is exclusive), and `result` (the result card's status, via `json_extract`). The History page has trigger, result and since filters.
- **JSON logs**: `--log-format json` / `CUE_LOG_FORMAT`. The in-tree logger writes `{"ts","level","msg"}`. Request and run IDs as structured fields (spans) and OpenTelemetry are still not built.

### Hardening (2026-12-01)

- **Clean environments.** Supervisors, scripts and `command` option sources start from an empty environment plus an allowlist (`PATH`, `HOME`, `USER`, `LOGNAME`, `SHELL`, `LANG`, `LANGUAGE`, `TZ`, `TMPDIR`, `LC_*`; `spec::inherited_env`), then the `RUN_*`/`CUE_*` variables and the script's `env`. Before, scripts inherited everything Cue was started with. The supervisor's own environment is cleaned too, because a same-user script can read `/proc/<pid>/environ`. The Docker entrypoint unsets `CUE_ADMIN_PASSWORD`/`CUE_ADMIN_USER` before exec'ing Cue, for the same reason.
- **Private data dir.** Startup (and every CLI command that opens the database) sets the data dir to 0700 and `cue.db*` to 0600, tightening existing installs. A failure is a warning, not fatal (Cue might not own a directory an admin made for it).
- **`os_user`** (script key, default `[runner] os_user`; named so it isn't confused with a schedule's Cue-level `run_as`). It is a passwd name, a uid or `uid:gid` (`cue_core::account`; `/etc/passwd` only, no NSS). The server resolves it at submit; a failure is `SubmitError::OsUser` (500 "Script misconfigured", or a skipped schedule run). The supervisor stays as Cue's user. Before spawning, it chmods the run dir to 0711 and chowns `artifacts/`, `inputs/*`, `params.json` and a pre-created `result.json` to the account. The child gets std `uid()`/`gid()`: `unsafe_code` is forbidden, so there's no `pre_exec`. When called as root, std drops supplementary groups. The child also gets the account's `HOME`/`USER`/`LOGNAME`/`SHELL`, and an interactive run's PTY slave is fchowned to it. Afterwards, `owner::take_back` walks by fd with `O_NOFOLLOW` and chowns back only the entries the account owns, so planted symlinks and hard links are inert. The server makes the data dir and `runs/` 0711 (passable, not listable) when a run switches users. Run dirs are created 0700, and run files (meta, output, exit) are 0600. `uploads/` is forced to 0700. **Root only:** an ambient-capability setup was rejected, because a script that isn't switched, or is switched between two non-root uids, keeps `CAP_SETUID`. Cue warns at startup when it runs as root without `[runner] os_user`. Option-source commands run as the same account. Verified in the Docker image as root with `os_user = "nobody"`: the script can't read `cue.db` or list the data dir; its result and artifacts come back root-owned; a planted `→ /etc/shadow` symlink is left alone and returns 404.
- **`max_artifacts`** (script key, default `[runner] max_artifacts` 1 GB, `0` = none). The supervisor measures `artifacts/` every second (`lstat`, no symlink following) and once more after exit. Over the limit, it SIGKILLs the group, deletes the artifacts, and records `failed` with the reason. It's a polling cap, not a quota: one write burst can briefly overshoot.
- **`cue backup <file>`** uses `VACUUM INTO` on a fresh 0600 file (refuses to overwrite). Run dirs aren't included; they're plain files. README has backup, restore and upgrade steps (back up before upgrading: migrations are forward-only).
- **Disk.** `[runner] max_output` (default 100 MB, `0` = none) applies to scripts without their own limit; before, output was unlimited by default. `[runner] min_free_space` (default 1 GB, `0` = off): `statvfs` on the runs dir before each submit; below it, `POST /runs` is 507, scheduled firings are recorded as skipped with the reason, `/readyz` fails `disk`, and the Admin page shows free space with a warning.
