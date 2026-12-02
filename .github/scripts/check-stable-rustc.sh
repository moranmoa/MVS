#!/usr/bin/env bash
# Fails unless the core is built with a STABLE rustc.
#
# Why: core/deny.toml ignores RUSTSEC-2026-0620 (curve25519-dalek 4.1.3,
# AVX-512 backend) because that backend is `#[cfg(nightly)]`, and dalek's
# build.rs sets `nightly` only when rustc's channel is nightly. This check
# makes that premise hold in CI: a nightly, beta or dev rustc, or a
# `--cfg nightly` passed by hand, fails the job.
#
# Run from the repo root; it asks the rustc that cargo uses in core/.
# infra/relay/Dockerfile carries an inlined copy (its build context is
# infra/relay, so it can't run this file): change both together.
set -euo pipefail

cd "$(dirname "$0")/../../core"
rustc_bin="${RUSTC:-rustc}"
info=$("$rustc_bin" -vV)
release=$(printf '%s\n' "$info" | sed -n 's/^release: //p')

# Stable releases are a bare X.Y.Z; nightly, beta and dev carry a suffix.
if ! printf '%s' "$release" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$'; then
  echo "::error::rustc $release is not a stable release; the core must build on stable (RUSTSEC-2026-0620 ignore in core/deny.toml)"
  exit 1
fi

# The same cfg forced by flags (env or cargo config) would also enable it.
# Per-target flags too (CARGO_TARGET_<TRIPLE>_RUSTFLAGS), and the user-level
# cargo config in $CARGO_HOME as well as the project ones.
flags="${RUSTFLAGS:-} ${CARGO_ENCODED_RUSTFLAGS:-} ${CARGO_BUILD_RUSTFLAGS:-}"
flags+=" $(env | sed -n 's/^CARGO_TARGET_[A-Z0-9_]*_RUSTFLAGS=//p')"
cargo_home="${CARGO_HOME:-$HOME/.cargo}"
config=$(cat .cargo/config.toml .cargo/config ../.cargo/config.toml ../.cargo/config \
  "$cargo_home/config.toml" "$cargo_home/config" 2>/dev/null || true)
if printf '%s\n%s\n' "$flags" "$config" | grep -Eq -- 'cfg[^a-z]*nightly'; then
  echo "::error::'--cfg nightly' is set in RUSTFLAGS (any form) or a cargo config; that enables curve25519-dalek's nightly-only backend"
  exit 1
fi

echo "ok: rustc $release (stable), no --cfg nightly"
