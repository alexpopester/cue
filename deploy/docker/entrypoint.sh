#!/bin/sh
# Container entrypoint for Cue.
#  - CUE_WAIT_FOR_FILE: wait (up to 120s) for a file before starting, e.g. a CA
#    certificate another container generates.
#  - auth.mode = "local" with no users yet: create an admin user. The password
#    comes from CUE_ADMIN_PASSWORD, or is generated and printed once.
set -eu
cfg="${CUE_CONFIG:-/etc/cue}"

if [ -n "${CUE_WAIT_FOR_FILE:-}" ]; then
    i=0
    until [ -s "$CUE_WAIT_FOR_FILE" ]; do
        i=$((i + 1))
        if [ "$i" -gt 120 ]; then
            echo "cue-entrypoint: gave up waiting for $CUE_WAIT_FOR_FILE" >&2
            exit 1
        fi
        sleep 1
    done
fi

if [ "${1:-serve}" = "serve" ] \
    && grep -Eq '^[[:space:]]*mode[[:space:]]*=[[:space:]]*"local"' "$cfg/server.toml" 2>/dev/null \
    && [ "$(cue user list --json --config "$cfg")" = "[]" ]; then
    user="${CUE_ADMIN_USER:-admin}"
    if [ -n "${CUE_ADMIN_PASSWORD:-}" ]; then
        printf '%s\n' "$CUE_ADMIN_PASSWORD" | cue user add "$user" --config "$cfg"
    else
        pw="$(head -c 18 /dev/urandom | base64 | tr -d '/+=')"
        printf '%s\n' "$pw" | cue user add "$user" --config "$cfg"
        echo "================================================================"
        echo " Cue: created user '$user' with password: $pw"
        echo " Shown once. Change it: docker exec -it <container> cue user passwd $user"
        echo "================================================================"
    fi
fi

# Cue (and the scripts it runs) never needs these again.
unset CUE_ADMIN_PASSWORD CUE_ADMIN_USER
exec cue "$@"
