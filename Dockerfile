# syntax=docker/dockerfile:1
# Cue container image: web UI (Node, build-time only), static musl binary
# (Rust), small Alpine runtime with a shell for scripts.
#
#   docker build -t cue .
#   docker build -t cue:minimal --build-arg CARGO_FEATURES= .   # without OIDC
#
# Base images are pinned by digest (DESIGN §20). Update them deliberately.
ARG NODE_IMAGE=node:22.23.5-alpine@sha256:1314fb30ec37592d5845e5a160d522c0e680972aa534549940b8d73bde88481a
ARG RUST_IMAGE=rust:1.100.0-alpine@sha256:8d0e82abfdf9a38071e07cabc5afba4ddbe077631a80e4e742a760c38beadc33
ARG ALPINE_IMAGE=alpine:3.24.4@sha256:f59abe656b692d901e184be3445e084786602108599d2a51d229c0f5a48c71bf

# --- web UI -------------------------------------------------------------
FROM ${NODE_IMAGE} AS web
WORKDIR /src/web
# pnpm version matches the dev shell (flake.nix); lockfile is frozen and the
# 7-day minimumReleaseAge / no-install-scripts policy in pnpm-workspace.yaml applies.
RUN corepack enable && corepack prepare pnpm@12.9.0 --activate
COPY web/package.json web/pnpm-lock.yaml web/pnpm-workspace.yaml web/.npmrc ./
RUN pnpm install --frozen-lockfile
COPY web/ ./
RUN pnpm build

# --- binary ---------------------------------------------------------------
FROM ${RUST_IMAGE} AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY docs/openapi.json docs/openapi.json
COPY --from=web /src/web/build web/build
ARG CARGO_FEATURES=oidc
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p cue-cli --features "${CARGO_FEATURES}" \
    && cp target/release/cue /cue

# --- just the static binary (release artifacts) ------------------------------
#   docker build --target binary --output type=local,dest=dist .
FROM scratch AS binary
COPY --from=build /cue /cue

# --- runtime ----------------------------------------------------------------
FROM ${ALPINE_IMAGE}
# tini reaps orphaned script processes (Cue's supervisors detach from it);
# tzdata lets schedules use IANA time zones.
RUN apk add --no-cache tini ca-certificates tzdata \
    && addgroup -S -g 10001 cue \
    && adduser -S -D -H -u 10001 -G cue -h /var/lib/cue cue \
    && mkdir -p /etc/cue /var/lib/cue \
    && chown cue:cue /var/lib/cue
COPY --from=build /cue /usr/local/bin/cue
COPY deploy/docker/config/ /etc/cue/
COPY examples/config/scripts/ /etc/cue/scripts/
COPY --chmod=755 deploy/docker/entrypoint.sh /usr/local/bin/cue-entrypoint
USER cue
WORKDIR /var/lib/cue
VOLUME /var/lib/cue
EXPOSE 7070
ENV CUE_CONFIG=/etc/cue
HEALTHCHECK --interval=30s --timeout=3s --start-period=10s \
    CMD wget -q -O /dev/null http://127.0.0.1:7070/healthz || exit 1
ENTRYPOINT ["/sbin/tini", "--", "cue-entrypoint"]
CMD ["serve"]
