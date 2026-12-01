# Configuration reference

Everything Cue reads lives in one config directory (`--config DIR`, `$CUE_CONFIG`, default `/etc/cue`):

```
<config>/
  server.toml          # server settings (optional: every key has a default)
  access.toml          # who may do what (optional: default is to deny)
  scripts/
    deploy.toml        # one script per file  → id "deploy"
    backups/nightly.toml                      → id "backups.nightly"
```

- Unknown keys are errors, everywhere, so typos don't silently do nothing.
- Script files are reloaded within about 2 seconds of a change. If an edited file is invalid, Cue reports the error on
  the Admin page and in the log, and keeps using the last valid version. `server.toml` and `access.toml` are read at
  startup.
- Relative paths in `server.toml` (`data_dir`, `*_file`) are relative to the config directory.
- Check everything with `cue validate --config DIR`. It exits with code 1 on any error, and `--json` gives
  machine-readable output for CI.

**Units.** Durations are a number and a unit: `500ms`, `30s`, `15m`, `2h`, `7d`. Sizes are a number and an optional
unit: `512`, `64kb`, `100mb`, `1gb` (binary multiples; `k`, `m`, `g` also work).

---

## Script files (`scripts/*.toml`)

### Top-level keys

| Key | Type | Default | Meaning |
|---|---|---|---|
| `name` | string | **required** | Display name. |
| `command` | array of strings | **required** | The argv, with [templates](#templates). Not passed through a shell: to use one, write `["sh", "-c", "…", "_", "{x}"]`. |
| `id` | string | from the file path | Stable id used in URLs, the API and history. Set it if you might rename the file. |
| `description` | string | | Shown in the catalog and on the form. |
| `tags` | array of strings | `[]` | Used for filtering, grants (`access.toml`) and notification rules. |
| `group` | string | | Catalog section heading. |
| `cwd` | path | Cue's working directory | Working directory for the script and its `command` option sources. |
| `env` | table of strings | `{}` | Extra environment variables. Values are templates (no `{x...}`). |
| `interactive` | bool | `false` | Run on a PTY with a terminal in the browser. See [Interactive scripts](#interactive-scripts). |
| `timeout` | duration | none | Stop the run after this long. It ends as `timed_out`. |
| `stop_grace` | duration | `10s` | After **Stop** (SIGTERM to the process group), wait this long before SIGKILL. |
| `max_concurrent` | integer | none | At most this many runs of this script at once (per `concurrency_key`). |
| `on_limit` | `"queue"` \| `"reject"` | `"queue"` | What happens to a run over `max_concurrent`: wait for a slot, or fail with HTTP 409. |
| `concurrency_key` | template | | Count `max_concurrent` per rendered key, e.g. `"{env}"` = one run per environment. |
| `max_output` | size | `[runner] max_output` (100 MB) | Stop recording output past this size. The run carries on, and is marked truncated. |
| `max_artifacts` | size | `[runner] max_artifacts` (1 GB) | If `$RUN_ARTIFACTS_DIR` grows past this, the run is killed, marked failed and its artifacts deleted. Checked every second and when the run ends. |
| `os_user` | string | `[runner] os_user` | Run the script as this Unix user: a name from `/etc/passwd`, a uid, or `"uid:gid"`. See [Running scripts as another user](#running-scripts-as-another-user). |
| `artifacts` | array of globs | `[]` | Files the script is expected to write to `$RUN_ARTIFACTS_DIR`. The run page shows them. |
| `collect` | array of templates | `[]` | Files to copy into the artifacts when the run ends. See [collect](#collect). |
| `allow_secret_inputs` | bool | `false` | Let `command` option sources use `secret` parameters. |
| `retention` | table | server defaults | `{ keep_days = N, keep_runs = N }` overrides `[retention]` for this script. |
| `[[params]]` | | | Form fields. See [Parameters](#parameters). |
| `[[schedules]]` | | | See [Schedules](#schedules). |
| `[[notify]]` | | | `on = [events]`, `channel = "name"`: script-specific notification rules. See [Notifications](#notifications). |

### Templates

Templates appear in `command`, `env`, `concurrency_key`, `collect`, and in the `command` and `files.root` of option
sources.

| Syntax | Meaning |
|---|---|
| `{x}` | The value of `x`, as one argument (or part of one: `"--env={env}"`). Never split, never interpreted by a shell. |
| `{x...}` | A whole argument only. Expands a list (`multi_choice`) into one argument per item, or none. |
| `{?x:text}` | A whole argument only. `text` (which may contain `{y}`) is included when `x` is true or set, and left out otherwise. |
| `{{`, `}}` | Literal `{` and `}`. |

Every reference must name a real parameter, `{x...}` only works on lists, and plain `{x}` doesn't work on lists.
A parameter hidden by `visible_if` counts as unset.

Every run also gets these environment variables:

| Variable | Contents |
|---|---|
| `RUN_ID` | The run's id. |
| `RUN_PARAMS_JSON` | Path to a JSON file (mode 0600) with all parameter values, secrets included. It is deleted when the run ends. |
| `RUN_ARTIFACTS_DIR` | Directory whose files are kept as the run's artifacts. |
| `RUN_RESULT_JSON` | Path the script may write a [result card](#results) to. |
| `CUE_USER` | Who started the run. |
| `CUE_TRIGGER` | `manual`, `api` (API token), `retry_of:<run>`, or `schedule:file:<script>:<schedule>` / `schedule:user:<id>`. |

Scripts don't inherit Cue's own environment. They get only `PATH`, `HOME`, `USER`, `LOGNAME`, `SHELL`, `LANG`,
`LANGUAGE`, `TZ`, `TMPDIR` and `LC_*` from it, plus the variables above and their own `env`. So a secret you pass to
Cue (an OIDC secret in an environment variable, say) doesn't reach scripts that way. `command` option sources get the
same clean environment.

> **Without `os_user`, scripts are as trusted as Cue itself.** They run as the same OS user, so a script that runs
> arbitrary commands (an interactive shell, or one that passes text to `sh -c`) can read Cue's data directory: the
> database, other runs' output and the secret files `server.toml` points at. Set `os_user` (below), or only give such
> scripts to people you'd trust with the host.

### Running scripts as another user

With `os_user`, a script runs as a separate Unix user, so it can't read Cue's database, secrets or other runs. Set
a default for every script in `server.toml` and override it per script:

```toml
# server.toml
[runner]
os_user = "cue-scripts"            # e.g. useradd --system --no-create-home cue-scripts

# scripts/backup.toml
os_user = "backup"                 # this one needs the backup user's files
```

- **Cue must run as root** to switch users. A script whose `os_user` is Cue's own user needs no privileges. When Cue
  runs as root, set `[runner] os_user`, or scripts without their own run as root (Cue logs a warning at startup).
- For the run, the script's user owns `$RUN_ARTIFACTS_DIR`, `$RUN_RESULT_JSON`, `$RUN_PARAMS_JSON` and uploaded files.
  Afterwards Cue takes them back. It doesn't follow symlinks while doing that, and changes only files that user owns.
- Cue's data directory becomes passable but not listable (mode 0711). Every file in it stays private to Cue except
  the run's own files above.
- The script gets the account's `HOME`, `USER`, `LOGNAME` and `SHELL`. It gets only the account's primary group,
  not its supplementary groups.
- `command` option sources run as the same user.
- `cwd`, the script itself and anything it reads must be accessible to that user.
- Names are looked up in `/etc/passwd`. For users from LDAP or SSSD, use the numeric `"uid:gid"` form.
- Without root, a run that needs to switch users fails, and its error says Cue must run as root.

### Parameters

```toml
[[params]]
name = "env"                 # required; letters, digits, _ ; used in templates
type = "choice"              # required, see below
label = "Environment"        # default: the name
description = "Where to deploy"
required = true              # default false
default = "staging"
group = "Target"             # form section
visible_if = { mode = "advanced" }   # shown (and used) only when another parameter has this value
options = ["staging", "prod"]
```

| `type` | Extra keys | Value |
|---|---|---|
| `text` | `multiline`, `pattern` (regex, whole value), `min_len`, `max_len`, `validate` (`ipv4`, `ipv6`, `cidr`, `email`, `url`, `hostname`) | string |
| `secret` | | string. Masked in output, the API, history and the audit log, and not kept after the run ends. Can't be scheduled. |
| `int` | `min`, `max` | integer |
| `float` | `min`, `max` | number |
| `bool` | | true/false. Use it with `{?x:--flag}`. |
| `choice` | `options` (required), `allow_custom` (accept values not in the list) | one of the options |
| `multi_choice` | `options` (required), `min`, `max` (number of selections) | list. Use it with `{x...}`. |
| `date` | | `2026-01-31` |
| `datetime` | | `2026-01-31T14:30` (seconds optional) |
| `path` | `options` (usually a `files` source) | one of the listed paths |
| `file` | `accept` (extensions, e.g. `[".csv", ".txt"]`; default any), `max_size` (default `10mb`) | the absolute path of the uploaded file. Can't be scheduled or have a default. |

**Uploads.** For a `file` parameter, the form uploads the file as soon as it's picked. The run gets its own copy at
`<run dir>/inputs/<file name>`. The name is reduced to letters, digits, `.`, `_` and `-`, so `my data.csv` becomes
`my_data.csv`. History shows the file name. Uploaded inputs are deleted together with the run's artifacts
(`keep_artifacts_days`). Uploads that no run used are deleted after 24 hours, and each user can have at most 50 of
those waiting.

From the API, upload first, then pass the returned id as the parameter's value:

```sh
id=$(curl -s --data-binary @data.csv -H "Authorization: Bearer $TOKEN" \
  "https://cue.example.com/api/v1/scripts/import/uploads?param=data&filename=data.csv" | jq -r .id)
curl -s -H "Authorization: Bearer $TOKEN" https://cue.example.com/api/v1/runs \
  -d "{\"script\": \"import\", \"params\": {\"data\": \"$id\"}}"
```

Only the uploader can use an upload, only for the script and parameter it was uploaded for, and only once.

**Options.** `options` is either a list, or a table with one source:

```toml
options = ["a", "b", { value = "c", label = "Option C" }]
options = { static = ["a", "b"] }
options = { command = ["./list-services.sh", "{env}"], ttl = "60s", timeout = "5s", max_bytes = "1mb" }
options = { files = { root = "/srv/backups/{env}", glob = "*.tar.zst", dirs = false } }
```

- **`command`** runs in the script's `cwd` and prints one option per line, or a JSON array of strings or
  `{"value": …, "label": …}` objects. `timeout` defaults to `5s`, `max_bytes` to `1mb`, and `ttl` (how long results are
  cached) to `0`, meaning no cache. A failing command shows as an error on that field only.
- **`files`** lists the entries of `root` that match `glob` (default `*`, no `/`; hidden files are skipped). With
  `dirs = true` it lists directories instead of files. Values are absolute paths, and labels are file names.
- A source that references other parameters is refreshed when they change. Dependency cycles are rejected when the
  config loads.
- A `command` source can't reference a `secret` parameter unless the script sets `allow_secret_inputs = true`.

Cue checks every value again when a run is submitted, including that a `choice` value is still among the options (unless `allow_custom`).

### Schedules

```toml
[[schedules]]
name = "nightly"              # default: its position, "1", "2", ...
when = "0 2 * * *"            # 5-field cron, @hourly/@daily/@weekly/@monthly/@yearly, "every 15m", "at 2026-12-24T18:00"
timezone = "Europe/Berlin"    # IANA name (needs the system tz database), "UTC" (default) or "+05:30"
params = { env = "staging" }  # missing ones use their defaults; secret parameters aren't allowed
on_missed = "skip"            # or "run_once": if Cue was down at the time, run once on startup
enabled = true
run_as = "schedule"           # name recorded as the run's user (default "schedule")
```

Schedules in files are trusted like the file itself and don't need permissions. Users can also create schedules in the
UI (**Schedule this**), which need the `schedule` permission and run as their owner. Each firing checks the owner's
permissions and the parameters again, and records a `skipped` run if either check fails.

On DST changes, times that don't exist are skipped, and repeated times fire once.

### collect

`collect` copies files that a script writes elsewhere into its artifacts:

```toml
collect = ["/var/reports/{env}/*.pdf", "/var/log/deploy/{env}.log"]
```

- Each pattern must be an absolute path. Wildcards (`*`, `?`) are allowed only in the last part, and secret
  parameters can't be used.
- Only files inside a directory in `allowed_collect_roots` (`server.toml`) are copied. Paths are checked after
  resolving symlinks and `..`, so parameter values can't escape a root. Nothing is copied while that list is empty.
- If two files have the same name, the later ones get `-1`, `-2`, … suffixes. Limits: 200 files and 1 GB per run.
  Anything skipped is explained in a `_cue_collect.log` artifact.

### Results

A script can write JSON to `$RUN_RESULT_JSON`, which shows as a card above the output:

```json
{"summary": "Deployed 3 services", "status": "ok", "fields": {"version": "1.4.2"}, "links": [{"label": "Grafana", "url": "https://…"}]}
```

`status` is `ok`, `info`, `warning` or `error`. An invalid file shows a result error, but doesn't change the run's state.

### Interactive scripts

With `interactive = true`, the script runs on a real terminal (PTY), with `TERM=xterm-256color`, which starts at 80×24
and follows the browser window's size. The run page shows the terminal in place of the log. Output is recorded like
any other run's.

Only the run's owner, with the `run_interactive` permission, or an admin can type into it. Anyone who can see the run
can watch the recording.

---

## `server.toml`

All keys are optional. The defaults are shown.

```toml
listen = "127.0.0.1:7070"          # overridden by --listen / $CUE_LISTEN
public_url = "https://cue.example.com"   # needed for OIDC; https:// makes cookies Secure
data_dir = "data"                  # SQLite database and run directories
allowed_collect_roots = []         # directories `collect` may copy from

[runner]
max_concurrent = 16                # runs at once across all scripts; more are queued
max_output = "100mb"               # output limit for scripts without their own max_output ("0": none)
min_free_space = "1gb"             # refuse new runs (HTTP 507) when the data disk has less free ("0": no check)
max_artifacts = "1gb"              # artifact limit per run for scripts without their own ("0": none)
# os_user = "cue-scripts"          # Unix user for scripts without their own os_user (Cue must run as root)

[auth]
mode = "none"                      # none | local | proxy | oidc
session_idle = "7d"                # log out after this long without a request
session_max = "30d"                # log out this long after login, regardless
token_default_days = 90            # API token lifetime when none is given
token_max_days = 365
token_inactivity_days = 30         # proxy/oidc: a user's tokens stop working after this long without a login

[auth.proxy]
trusted_proxies = []               # required for mode = "proxy", e.g. ["10.0.0.0/8", "127.0.0.1/32"]
user_header = "X-Forwarded-User"
groups_header = "X-Forwarded-Groups"   # comma-separated

[auth.oidc]
issuer = ""                        # required; https (plain http only on loopback)
client_id = ""                     # required
client_secret_file = ""            # required (or client_secret, for quick tests only)
scopes = ["openid", "profile", "email", "groups"]
username_claim = "preferred_username"  # falls back to `sub`
groups_claim = "groups"            # array or comma-separated; read from userinfo if the ID token lacks it
display_name = "single sign-on"    # "Log in with …"
token_auth = "basic"               # or "post" (client_secret_post)
# ca_file = "internal-ca.pem"      # extra CA certificates for the IdP
# logout_url = "https://auth.example.com/logout?rd=…"   # for IdPs without end_session_endpoint
# allow_insecure_http = false      # plain-http issuer off loopback; never in production

[retention]
keep_days = 90                     # delete runs older than this (0 = no limit)
keep_runs = 1000                   # and keep at most this many per script (0 = no limit)
keep_artifacts_days = 30           # artifacts go sooner; the run record stays
audit_keep_days = 365

[metrics]
enabled = false                    # Prometheus text format at /metrics
# token_file = "metrics-token"     # require Authorization: Bearer <contents>

[subscriptions]
url_prefixes = ["https://ntfy.sh/"]  # where users may send personal notifications; [] turns them off

[channels.ops]                     # any number of named channels
type = "webhook"                   # webhook | ntfy | apprise
url = "https://hooks.example.com/cue"
# secret_file = "webhook-secret"   # webhook: HMAC key; ntfy/apprise: sent as a bearer token

[[notify]]                         # any number of rules
on = ["failed", "timed_out", "lost"]
channel = "ops"
# tags = ["prod"]                  # only scripts with one of these tags
# scripts = ["deploy"]             # only these scripts
```

### Auth modes

| `mode` | Behaviour |
|---|---|
| `none` | No login. Everyone is an admin, so Cue refuses to listen on anything but a loopback address. |
| `local` | Users with passwords in Cue's database, managed with `cue user`. |
| `proxy` | Trust identity headers, but only from `trusted_proxies`. For oauth2-proxy or Authelia/Authentik forward-auth. |
| `oidc` | Log in through an OpenID Connect provider. Needs a binary with the `oidc` feature (release binaries, Docker and Nix builds include it). Register `<public_url>/api/v1/auth/oidc/callback` as the redirect URI, and `<public_url>/login` as the post-logout redirect URI. |

### Notifications

Events: `started`, `succeeded`, `failed`, `stopped`, `killed`, `timed_out`, `lost`, `cancelled`, `skipped`.

| Channel `type` | What Cue sends |
|---|---|
| `webhook` | A JSON POST describing the run. With `secret_file`, it carries `X-Cue-Signature: sha256=<hex HMAC-SHA256 of the body>`. |
| `ntfy` | A message to the topic URL (ntfy.sh or self-hosted), linking to the run when `public_url` is set. |
| `apprise` | A POST to an Apprise API endpoint (email, Slack, Matrix, …). |

Failed deliveries are retried after 1s, 5s and 30s, and the Admin page lists recent deliveries. `https://` URLs need a
binary with the `tls` feature (included in every packaged build).

Users can subscribe themselves on their Profile page, but only to URLs starting with one of
`[subscriptions] url_prefixes`. Each prefix must be an http(s) URL ending in `/`. Subscribers only hear about runs
they're allowed to see.

---

## `access.toml`

The default is to deny: a user can do nothing unless a grant says so. Admins can do everything, including the Admin
page. (With `auth.mode = "none"` this file is ignored.)

```toml
[groups]                           # local groups, in addition to groups from proxy headers or OIDC
ops = ["alice", "bob"]

[[grant]]
groups = ["ops"]                   # who: groups and/or users
users = ["carol"]
tags = ["deploy"]                  # what: scripts with these tags and/or these script ids ("*" = all)
scripts = ["backup"]
permissions = ["view", "run", "view_runs:all", "stop_runs:own"]

[admins]
groups = ["cue-admins"]
users = ["alice"]
```

Grants add up: a user gets every permission from every grant that matches both them and the script.

| Permission | Allows |
|---|---|
| `view` | See the script in the catalog and open its form. |
| `run` | Start runs. |
| `run_interactive` | Type into their own runs of an interactive script. |
| `view_runs:own` / `view_runs:all` | See their own runs, or everyone's. |
| `stop_runs:own` / `stop_runs:all` | Stop or kill their own runs, or everyone's. |
| `schedule` | Create schedules that run as themselves. |

Service tokens (`cue token create --service`) carry their own scope (`--scripts`, `--tags`, `--perms`) instead of
using grants.

---

## Command line

```
cue serve    [--config DIR] [--listen ADDR] [--log-format text|json] [--debug]
cue validate [--config DIR] [--json]
cue user add <name> [--display-name NAME]     # password from the terminal, or one line on stdin
cue user passwd <name>
cue user disable|enable <name>
cue user list [--json]
cue token create --user <name> --name <label> [--days N]
cue token create --service --name <label> --perms view,run [--scripts a,b] [--tags t] [--days N]
cue token list [--json]
cue token revoke <id>
cue backup <file>                             # consistent copy of the database, safe while running
cue --version
```

`cue user` and `cue token` open the database directly, so they work while the server is stopped. Every command
accepts `--config` and `-h`/`--help`.

| Environment variable | Meaning |
|---|---|
| `CUE_CONFIG` | Default for `--config`. |
| `CUE_LISTEN` | Default for `--listen`. |
| `CUE_LOG_FORMAT` | Default for `--log-format`: `text`, or `json` for one `{"ts", "level", "msg"}` object per line. |
| `CUE_ADMIN_USER`, `CUE_ADMIN_PASSWORD` | Docker image only: create this local admin on first start if there are no users. |
| `CUE_WAIT_FOR_FILE` | Docker image only: wait for this file before starting (e.g. a secret written by another container). |
