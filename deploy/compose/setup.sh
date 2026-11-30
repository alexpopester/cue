#!/bin/sh
# One-time setup for the Cue + Authelia stack. Runs in the Authelia image
# (for its `authelia crypto` commands) and generates everything secret:
# Authelia's secrets and OIDC signing key, the Cue OIDC client secret (plain
# for Cue, hashed for Authelia), a local CA + TLS certificate for Caddy, and
# two users with random passwords. Re-running is a no-op once set up.
set -eu
S=/secrets      # Authelia only
C=/cue-secrets  # Cue: OIDC client secret + CA certificate
T=/certs        # Caddy: TLS certificate and key

if [ -f "$S/.initialized" ]; then
    echo "setup: already initialized (delete the volumes to start over)"
    exit 0
fi
umask 077

rand() { authelia crypto rand --length "$1" --charset alphanumeric | sed -n 's/^Random Value: //p'; }
pbkdf2() { authelia crypto hash generate pbkdf2 --variant sha512 --password "$1" | sed -n 's/^Digest: //p'; }
argon2() { authelia crypto hash generate argon2 --password "$1" | sed -n 's/^Digest: //p'; }

# Authelia secrets.
for f in jwt_secret session_secret storage_key oidc_hmac; do rand 64 > "$S/$f"; done
authelia crypto pair rsa generate --bits 2048 --directory "$S" > /dev/null
mv "$S/private.pem" "$S/oidc_private.pem" && rm -f "$S/public.pem"

# The OIDC client: Cue gets the secret, Authelia gets its hash.
client_secret="$(rand 48)"
printf '%s' "$client_secret" > "$C/oidc_client_secret"
pbkdf2 "$client_secret" > "$S/cue_client_secret.digest"

# A local CA and a certificate for both hostnames (*.localhost resolves to
# the loopback address in browsers, so no /etc/hosts edits are needed).
ca="$(mktemp -d)"
authelia crypto certificate ecdsa generate --ca --common-name "Cue local CA" \
    --duration 10y --directory "$ca" > /dev/null
authelia crypto certificate ecdsa generate --path.ca "$ca" --common-name cue.localhost \
    --sans cue.localhost --sans auth.cue.localhost --duration 825d \
    --extended-usage server_auth --bundles chain --directory "$T" > /dev/null
cp "$ca/ca.public.crt" "$T/ca.crt"
cp "$ca/ca.public.crt" "$C/ca.crt"
rm -rf "$ca"   # the CA key is not kept: it can't sign anything else

# Users. Groups feed Cue's access.toml.
admin_pw="$(rand 20)"
alice_pw="$(rand 20)"
cat > "$S/users_database.yml" <<USERS
users:
  admin:
    displayname: "Cue Admin"
    email: admin@cue.localhost
    password: "$(argon2 "$admin_pw")"
    groups: [admins, users]
  alice:
    displayname: "Alice"
    email: alice@cue.localhost
    password: "$(argon2 "$alice_pw")"
    groups: [users]
USERS
printf 'admin %s\nalice %s\n' "$admin_pw" "$alice_pw" > "$S/initial-passwords.txt"

# Cue runs as uid 10001; Caddy as root. Public certificates are world-readable.
chown 10001:10001 "$C/oidc_client_secret" && chmod 400 "$C/oidc_client_secret"
chmod 444 "$C/ca.crt" "$T/ca.crt" "$T/public.crt" "$T/public.chain.pem"
touch "$S/.initialized"

cat <<BANNER
================================================================
 Cue + Authelia are set up.

   Open https://cue.localhost  (log in through Authelia)

   admin / $admin_pw   (Cue admin)
   alice / $alice_pw   (can run the demo scripts)

 Shown once; also saved in the authelia-secrets volume:
   docker compose exec authelia cat /secrets/initial-passwords.txt
 Trust the local CA to avoid browser warnings:
   docker compose exec caddy cat /certs/ca.crt > cue-local-ca.crt
================================================================
BANNER
