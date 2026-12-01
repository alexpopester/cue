# cue

A self-hosted web UI and API for your scripts. Describe a script and its
parameters in a TOML file, and Cue gives it a form, live output, history,
stop/kill, concurrency limits and a versioned REST API. Scripts run under
their own detached supervisor, so **restarting or upgrading Cue never kills a
running script**.

> **Status:** pre-alpha. All build-plan phases (0–7) are built: runs, the API and UI, auth, schedules,
> notifications, interactive terminals and packaging. See
> [DESIGN.md §19](docs/DESIGN.md#19-build-plan) and [§22](docs/DESIGN.md#22-implementation-notes-mvp-2026-11-30).

## Quick start

```sh
nix develop            # or install Rust ≥ 1.89, Node ≥ 22.18 and pnpm yourself
just build             # builds web/ then target/release/cue with the UI embedded
./target/release/cue serve --config examples/config
# open http://127.0.0.1:7070
```

## Installing

| How | Command |
|---|---|
| **Nix** | `nix build github:alexpopester/cue` (or add it as a flake input; the package is `packages.<system>.default`) |
| **Static Linux binary** | Download from the GitHub releases, or build it: `just release-binary` writes `dist/cue` (x86-64, statically linked, OIDC included) |
| **Docker** | See [deploy/README.md](deploy/README.md): a single container, or Cue + Authelia + Caddy |
| **systemd** | [deploy/systemd/cue.service](deploy/systemd/cue.service) has install steps in its header |

Under systemd, keep `KillMode=process`. Each run has its own supervisor process, and the default
(`control-group`) would kill every running script whenever the service restarts. With `process`, runs carry on
and the restarted server picks them back up. This was tested by restarting the service mid-run.

## Defining a script

```toml
# <config>/scripts/deploy.toml  →  script id "deploy"
name = "Deploy"
command = ["./deploy.sh", "--env", "{env}", "{?dry_run:--dry-run}", "{services...}"]
env = { DEPLOY_TOKEN = "{token}" }
timeout = "30m"
concurrency_key = "{env}"          # one deploy per environment at a time

[[params]]
name = "env"
type = "choice"
options = ["staging", "prod"]
required = true

[[params]]
name = "services"
type = "multi_choice"
options = { command = ["./list-services.sh", "{env}"], ttl = "60s" }

[[params]]
name = "dry_run"
type = "bool"
default = true

[[params]]
name = "token"
type = "secret"                    # masked in output, history and the API; not kept after the run
visible_if = { env = "prod" }
```

- `{x}` is always exactly one argument. It is never split or passed through a shell.
- `{x...}` expands a list into several arguments.
- `{?x:text}` includes `text` only when `x` is set or true.
- `type = "file"` gives an upload field, and `{x}` is the path of the run's copy of the file.
- Every run also gets `$RUN_ID`, `$RUN_PARAMS_JSON` (path to a JSON file of all values, deleted when the run ends) and `$RUN_ARTIFACTS_DIR`.

Check config in CI with `cue validate --config <dir>` (exit code 1 on errors, `--json` available).

**Every option** for script files, `server.toml`, `access.toml` and the CLI is in the [configuration reference](docs/config.md).

## API

`/api/v1`. The spec is in [docs/openapi.json](docs/openapi.json) and served at `/api/v1/openapi.json`.

```sh
curl -X POST localhost:7070/api/v1/runs -d '{"script":"deploy","params":{"env":"staging"}}'
curl -N -H 'Accept: text/event-stream' localhost:7070/api/v1/runs/<id>/output   # live, resumable
curl -X POST localhost:7070/api/v1/runs/<id>/retry                             # same parameters again
curl 'localhost:7070/api/v1/runs?trigger=schedule&result=error&since=2026-11-01' # history filters
```

Send `Idempotency-Key: <unique id>` with `POST /runs` to make retries safe: repeating the request (after a timeout,
say) returns the run the first one created instead of starting another.

## Authentication

Set `auth.mode` in `server.toml`:

| Mode | Use it when |
|---|---|
| `none` (default) | Single user on your own machine. Everyone is admin, and Cue refuses to listen on anything but loopback. |
| `local` | Users and passwords managed by Cue: `cue user add alice`. |
| `oidc` | Log in through an OpenID Connect provider (Keycloak, Authelia, Authentik…). Needs a binary built with `--features oidc` (`just build` includes it). |
| `proxy` | Behind oauth2-proxy or Authelia forward-auth. Cue trusts `X-Forwarded-User` / `X-Forwarded-Groups` only from `auth.proxy.trusted_proxies`. |

```toml
# server.toml
public_url = "https://cue.example.com"   # https => Secure cookies
[auth]
mode = "local"
```

Who can do what lives in `access.toml`, and the default is to deny:

```toml
[groups]
ops = ["alice", "bob"]

[[grant]]
groups = ["ops"]
tags = ["deploy"]                  # or scripts = ["deploy"], or scripts = ["*"]
permissions = ["view", "run", "view_runs:all", "stop_runs:own"]

[admins]
users = ["alice"]
```

### OIDC (Keycloak, Authelia, Authentik)

Register Cue with your IdP as a **confidential client** using the authorization code flow, with the redirect URI
`<public_url>/api/v1/auth/oidc/callback`. Then:

```toml
# server.toml
public_url = "https://cue.example.com"
[auth]
mode = "oidc"
[auth.oidc]
issuer = "https://sso.example.com/realms/ops"   # Keycloak: …/realms/<realm>; Authelia: https://auth.example.com
client_id = "cue"
client_secret_file = "/run/secrets/cue-oidc"
display_name = "Keycloak"                       # "Log in with Keycloak"
# groups_claim = "groups"                       # array or comma-separated; read from userinfo if not in the ID token
# username_claim = "preferred_username"         # falls back to `sub`
# token_auth = "basic"                          # or "post" (client_secret_post)
# ca_file = "/etc/cue/internal-ca.pem"          # IdP with a private CA
# logout_url = "https://auth.example.com/logout?rd=https%3A%2F%2Fcue.example.com%2Flogin"  # Authelia 4.39 (no end_session_endpoint)
```

Also register `<public_url>/login` as a post-logout redirect URI: logging out of Cue then ends the IdP session too.

Group names from the IdP feed `access.toml` grants, and Keycloak's leading `/` is stripped. In Keycloak, add a
"Group Membership" mapper (claim `groups`, full path off) to the client. In Authelia, include the `groups` scope.

API tokens: create personal tokens on the Profile page, or service tokens for CI with
`cue token create --service --name ci --scripts deploy --perms view,run`. Send them as
`Authorization: Bearer cue_…`.

## Results and artifacts

Files a script writes to `$RUN_ARTIFACTS_DIR` are kept and downloadable from the run page. Images and text
preview inline; HTML and SVG open sandboxed. **Share link** gives a 10-minute link that works without logging
in. A script can also write `$RUN_RESULT_JSON`, which shows as a card above the output:

```json
{"summary": "Deployed 3 services", "status": "ok", "fields": {"version": "1.4.2"}, "links": [{"label": "Grafana", "url": "https://…"}]}
```

## Interactive scripts

Set `interactive = true` and the script runs on a real terminal (PTY). The run page shows it live in the browser,
where you can type, resize, and press Ctrl-C to interrupt. Prompts, `read`, full-screen programs and `/dev/tty`
all work. The session is recorded like any other output. Typing into a run needs the `run_interactive`
permission, and only the run's owner (or an admin) can do it.

```toml
name = "Maintenance shell"
interactive = true
timeout = "30m"
command = ["bash", "-l"]
```

## Schedules

Use **Schedule this** on a script's page, or define schedules in the script file:

```toml
[[schedules]]
name = "nightly"
when = "0 2 * * *"            # cron, @daily, "every 15m", or "at 2026-12-24T18:00"
timezone = "Europe/Berlin"    # IANA name (needs tzdata), "UTC" or "+05:30"
params = { env = "staging" }
on_missed = "skip"            # or "run_once" if Cue was down at the time
```

User schedules run as their owner. Each time one fires, Cue checks the owner's permissions and the parameters
again. If either check fails, Cue records a `skipped` run with the reason. Secret parameters can't be scheduled,
because Cue never stores secrets.

## Notifications

```toml
# server.toml
[channels.ops]
type = "webhook"                     # JSON, signed: X-Cue-Signature: sha256=HMAC(secret, body)
url = "https://hooks.example.com/cue"
secret_file = "webhook-secret"
[channels.phone]
type = "ntfy"                        # or "apprise" for email, Slack, Matrix, ...
url = "https://ntfy.sh/my-cue-topic"

[[notify]]
on = ["failed", "timed_out", "lost"]
channel = "ops"
tags = ["prod"]                      # optional: only these tags / scripts
```

A script file can also have its own rules, e.g. `[[notify]] on = ["succeeded"] channel = "phone"`. Failed
deliveries are retried after 1s, 5s and 30s. The Admin page shows recent deliveries. Sending to an `https://`
URL needs a binary built with the `tls` feature; `just build` and the Docker image include it.

Users can also subscribe themselves on the Profile page, using their own ntfy topic or webhook. They're only
notified about runs they could see. Because users pick the URL, the admin decides where notifications may go:

```toml
[subscriptions]
url_prefixes = ["https://ntfy.sh/", "https://hooks.slack.com/"]   # default: ["https://ntfy.sh/"]; [] turns it off
```

## Operations

- **Retention:** settings live in `server.toml` under `[retention]`.
  - Defaults: runs are kept 90 days (at most 1000 per script), artifacts 30 days, audit events 365 days.
  - Scripts can override the run limits with `retention = { keep_runs = 50 }`.
  - Cleanup runs hourly. The Admin page shows disk usage and has a "Clean up now" button.
- **Metrics:** Prometheus metrics at `/metrics`, off by default. Turn them on with `[metrics] enabled = true`, plus `token_file` to require a bearer token.
- **Health:** `/healthz` says the process is up. `/readyz` checks that the database takes writes, the runs directory is
  writable, there's enough free disk and the config has loaded, and answers 503 naming the failed check (point load
  balancers and Kubernetes readiness probes at it).
- **Disk:** output is capped at 100 MB per run unless a script sets `max_output` (`[runner] max_output`). Below 1 GB
  free on the data disk (`[runner] min_free_space`), new runs are refused with 507 and the Admin page warns. A run whose
  artifacts pass 1 GB (`[runner] max_artifacts`, or the script's `max_artifacts`) is killed and its artifacts deleted.
- **Logs:** plain text on stderr by default. `--log-format json` (or `CUE_LOG_FORMAT=json`) prints one JSON object per
  line for log shippers.
- **Security:** scripts get a clean environment (not Cue's), and the data directory is kept private to Cue's user.
  By default scripts run as Cue's own OS user, so anyone who can run an arbitrary-command script (like an
  interactive shell) can read Cue's database. To prevent that, run Cue as root with `[runner] os_user = "cue-scripts"`:
  scripts then run as that user and can reach only their own run's files. See
  [Running scripts as another user](docs/config.md#running-scripts-as-another-user).

### Backups and upgrades

```sh
cue backup /backups/cue-$(date +%F).db --config /etc/cue   # safe while Cue is running
```

That copies the database: users, tokens, schedules, run history and the audit log. Run output and artifacts live as
files under `<data_dir>/runs`; copy them with your usual tools if you need them. To restore, stop Cue and put the
backup in place as `<data_dir>/cue.db`.

To upgrade, **back up first**, then replace the binary (or image) and restart. Database migrations run on start and
only go forward, so going back to an older version means restoring the backup. Running scripts carry on through the
restart.

## Docker

`cd deploy/compose && docker compose up -d --build` starts Cue behind Caddy, logging in through Authelia, with every secret
generated on first start. `docker build -t cue .` gives a standalone image. See [deploy/README.md](deploy/README.md).

## Development

```sh
just check             # fmt, clippy -D warnings, all Rust tests, web check + tests
just dev-server        # API on :7070 with the example config
just dev-web           # Vite dev server, /api proxied to :7070
just e2e                # browser tests (Playwright) against the release binary
```

Supply-chain policy: [DESIGN.md §20](docs/DESIGN.md#20-dependency-policy-supply-chain).
Read it before adding a dependency.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
