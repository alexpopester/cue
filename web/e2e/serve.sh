#!/bin/sh
# Starts a throwaway Cue for the Playwright tests: local login, two users,
# the scripts in e2e/scripts. Uses the release binary (UI embedded), so run
# `just build` first; CUE_BIN overrides the path.
set -eu
cd "$(dirname "$0")"
BIN="${CUE_BIN:-../../target/release/cue}"
DIR=$(mktemp -d)
trap 'rm -rf "$DIR"' EXIT
mkdir -p "$DIR/scripts"
cp scripts/*.toml "$DIR/scripts/"
cp access.toml "$DIR/"
cat > "$DIR/server.toml" <<EOF
listen = "127.0.0.1:7171"
data_dir = "$DIR/data"
[auth]
mode = "local"
EOF
echo "admin-pass-1234" | "$BIN" user add admin --display-name "Admin" --config "$DIR"
echo "alice-pass-1234" | "$BIN" user add alice --display-name "Alice" --config "$DIR"
"$BIN" serve --config "$DIR"
