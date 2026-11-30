# Build the web UI, then the release binary (which embeds web/build).
build: web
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
    cargo test --locked
    cargo run --locked -q -p cue-cli -- validate --config examples/config
    cd web && pnpm check && pnpm test

deny:
    cargo deny check
