# Build the web UI, then the release binary (which embeds web/build).
# Includes OIDC login; `build-minimal` leaves it (and its TLS stack) out.
build: web
    cargo build --release --locked --features oidc

build-minimal: web
    cargo build --release --locked

web:
    cd web && pnpm install --frozen-lockfile && pnpm build

dev-server:
    cargo run -p cue-cli -- serve --config examples/config

dev-web:
    cd web && pnpm dev

check:
    cargo fmt --check
    cargo clippy --locked --all-targets -- -D warnings
    cargo clippy --locked --all-targets --all-features -- -D warnings
    cargo test --locked
    cargo test --locked --all-features
    cargo run --locked -q -p cue-cli -- validate --config examples/config
    cd web && pnpm check && pnpm test

deny:
    cargo deny --all-features check

# Container image (OIDC included) and the Cue + Authelia + Caddy stack.
docker-build:
    docker build -t cue .

stack-up:
    cd deploy/compose && docker compose up -d --build && docker compose logs setup

stack-down:
    cd deploy/compose && docker compose down

# Static x86-64 Linux binary (OIDC included) in dist/, via the Dockerfile's build stage.
release-binary:
    docker build --target binary --output type=local,dest=dist .

# Browser tests (Playwright) against the release binary with the UI embedded.
e2e: build
    cd web && pnpm e2e
