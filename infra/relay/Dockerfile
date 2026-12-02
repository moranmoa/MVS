# Base images are pinned by digest (multi-arch index), not just by tag, so a
# moved tag cannot change what we build. To update: `docker buildx imagetools
# inspect <image:tag>` and paste the new digest.
FROM rust:1.90-bookworm@sha256:3914072ca0c3b8aad871db9169a651ccfce30cf58303e5d6f2db16d1d8a7e58f AS build
# Docker on the dev PC is shared by several builds; cap parallel rustc jobs.
ARG CARGO_BUILD_JOBS=4
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
# Stable rustc only: core/deny.toml ignores RUSTSEC-2026-0620 (curve25519-dalek's
# nightly-only AVX-512 backend), which holds only on a stable rustc without
# --cfg nightly. The same check as .github/scripts/check-stable-rustc.sh,
# inlined because this build's context is infra/relay; keep the two in step.
RUN release="$(rustc -vV | sed -n 's/^release: //p')"; \
    if ! printf '%s' "$release" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$'; then \
      echo "error: rustc $release is not a stable release (RUSTSEC-2026-0620 ignore)" >&2; exit 1; \
    fi; \
    flags="${RUSTFLAGS:-} ${CARGO_ENCODED_RUSTFLAGS:-} ${CARGO_BUILD_RUSTFLAGS:-} $(env | sed -n 's/^CARGO_TARGET_[A-Z0-9_]*_RUSTFLAGS=//p')"; \
    config="$(cat .cargo/config.toml .cargo/config "${CARGO_HOME:-$HOME/.cargo}/config.toml" "${CARGO_HOME:-$HOME/.cargo}/config" 2>/dev/null || true)"; \
    if printf '%s\n%s\n' "$flags" "$config" | grep -Eq -- 'cfg[^a-z]*nightly'; then \
      echo "error: --cfg nightly is set; that enables curve25519-dalek's nightly-only backend" >&2; exit 1; \
    fi; \
    echo "ok: rustc $release (stable), no --cfg nightly"
# --locked: exactly the dependency versions in the committed Cargo.lock.
# The tests run here so the CI image build covers them.
RUN cargo test --release --locked && cargo build --release --locked

FROM debian:bookworm-slim@sha256:99c0b25c46d0214d5a2091092e7908907dcaecd6a962cde0ac700acee222b6f3
RUN useradd --system --uid 10001 relay && mkdir /data && chown relay /data && chmod 700 /data
COPY --from=build /src/target/release/relay-node /usr/local/bin/relay-node
USER relay
VOLUME /data
EXPOSE 4001/tcp 4001/udp 4002/tcp
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 CMD ["relay-node", "healthcheck"]
ENTRYPOINT ["relay-node"]
