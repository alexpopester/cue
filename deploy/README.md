# Running Cue in Docker

## Option 1: the full stack, with login (Cue + Authelia + Caddy)

```sh
cd deploy/compose
docker compose up -d --build
docker compose logs setup      # prints the generated passwords
```

Open **https://cue.localhost** and click **Log in with Authelia**. Browsers resolve `*.localhost` to
your machine, so there's nothing to add to `/etc/hosts`. Port 443 must be free.

On first start, the `setup` container generates everything into Docker volumes:

| What | Where |
|---|---|
| Authelia's JWT, session, storage-encryption and OIDC HMAC secrets, plus the OIDC signing key | `authelia-secrets` |
| The OIDC client secret: plain for Cue, a pbkdf2 hash for Authelia | `cue-secrets` / `authelia-secrets` |
| A local CA and a TLS certificate for `cue.localhost` and `auth.cue.localhost` (the CA key is discarded) | `certs` |
| Two users with random passwords: `admin` (groups `admins`, `users`) and `alice` (`users`) | `authelia-secrets` |

Later starts reuse them. `docker compose down -v` deletes everything, so the next `up` starts fresh.

- **Passwords again:** `docker compose exec authelia cat /secrets/initial-passwords.txt`
- **Browser warning:** the certificate comes from the stack's own CA. Trust it once:
  `docker compose exec caddy cat /certs/ca.crt > cue-local-ca.crt`, then import that into your browser
  or OS trust store.
- **Users and groups:** edit `users_database.yml` in the `authelia-secrets` volume. Generate password
  hashes with `docker compose exec authelia authelia crypto hash generate argon2`. What each group may
  do is in `cue/access.toml`.
- **Your scripts:** mount them over the demos, e.g. add `- ./my-scripts:/etc/cue/scripts:ro` to the
  `cue` service.

How it fits together: Caddy terminates TLS for both hostnames. Inside the Docker network it also
answers to those names, so Cue reaches `https://auth.cue.localhost` the same way your browser does,
and verifies it with the stack's CA (`ca_file`). Authelia is the OIDC provider. Group names from
Authelia drive Cue's `access.toml`. Logging out of Cue also logs you out of Authelia (`logout_url`).

For a real domain, replace `cue.localhost` / `auth.cue.localhost` in `Caddyfile`,
`authelia/configuration.yml` and `cue/server.toml`. Then let Caddy get public certificates (drop the
`tls` lines) and remove `ca_file`.

## Option 2: just Cue, in one container

```sh
docker build -t cue .                       # from the repository root
docker run -d --name cue -p 127.0.0.1:7070:7070 -v cue-data:/var/lib/cue cue
docker logs cue                             # first start prints the generated admin password
```

The image runs `auth.mode = "local"`. On first start it creates an `admin` user, using
`CUE_ADMIN_PASSWORD` if you set it, otherwise a random password that is printed once. Manage users
with `docker exec -it cue cue user add alice` and similar.

Use your own config by mounting it at `/etc/cue`: `server.toml`, `access.toml` and `scripts/`.
Build without OIDC (smaller, no TLS stack) with `--build-arg CARGO_FEATURES=`.

## Notes

- **Restarts:** Cue keeps runs going across *server* restarts, but stopping the container stops every
  process in it, scripts included. Runs that were active when the container stopped show up as `lost`.
- **Script tools:** scripts run inside the container, which has only a POSIX `sh` (busybox). Build
  `FROM cue` and add the tools your scripts need.
- **Scripts as a separate user:** by default the image runs Cue as uid 10001, and scripts run as that user too. To keep
  scripts away from Cue's database, start the container as root and set an `os_user`. The image already has a
  `nobody` user:

  ```sh
  docker run -d --user 0 ... cue      # with [runner] os_user = "nobody" in your server.toml
  ```

  Cue then runs as root inside the container, and every script runs as `nobody`.
- **Image hardening:**
  - runs as uid 10001
  - `tini` is PID 1 and reaps orphaned processes
  - base images are pinned by digest
  - the npm and cargo lockfiles are frozen
