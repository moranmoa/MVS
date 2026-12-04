#!/bin/bash
# Live release smoke, in Docker: a release's Linux mvs-core, twice (owner and
# member), on two separate Docker networks, against the LIVE relay named in
# that release's resources/mvs-config.json. 10 rounds: A creates a server,
# B joins by invite, a message each way (live.mjs).
#
#   MVS_LIVE_SMOKE_OK="<manager's OK, e.g. v0.3.0 smoke 2026-11-10>" TAG=v0.3.0 bash qa/live-smoke/run.sh
#
# Two machines (e.g. side B on another network): run one side on each, with
# the same RUN_ID and a rendezvous folder both machines sync (RV_DIR):
#   machine 1: SIDES=a RV_DIR=<synced folder> RUN_ID=<same id> ... run.sh
#   machine 2: SIDES=b RV_DIR=<synced folder> RUN_ID=<same id> CFG_B=<config> ... run.sh
# - SIDES: "a b" (default), "a" or "b".
# - CORE_TGZ + CORE_SHA256: a CI-built core tarball instead of TAG's release.
# - CFG_A / CFG_B: a side's own mvs-config.json instead of the release's
#   (e.g. B through another relay). Keep such a file out of git: it holds a
#   relay address. Give both on both machines: mask() hides the hosts of
#   both configs, and each side's log can name the other side's relay.
# - RUN_ID: a new one per run; a side refuses a folder with its own old files.
# - IMAGE: the side's image. Default mvs-voice-e2e-app; the small one is
#   qa/live-smoke/Dockerfile (docker build -t mvs-live-smoke qa/live-smoke).
# - Cross-machine B->A / A->B times compare two clocks: sync both first.
#   Join and key-wait times are measured on B alone.
#
# Two machines with no shared folder (INVITE_MODE=paste, README "Pasted
# invite"): side A shows the first invite link on its terminal; paste it on
# side B, which takes it as MVS_INVITE (or asks for it). The other rounds'
# invites go through the round-1 server's channel. Each side prints its own
# summary; times use one clock each, so no clock sync.
#   machine 1: INVITE_MODE=paste SIDES=a CFG_A=... CFG_B=... ... run.sh
#   machine 2: INVITE_MODE=paste SIDES=b MVS_INVITE='<link>' CFG_A=... CFG_B=... ... run.sh
#
# Tech lead's conditions (#281):
#   - QA runs it, after a release, with the manager's OK for each run
#     (MVS_LIVE_SMOKE_OK). It never runs in CI: it refuses when CI is set.
#   - No relay address or IP in its output: everything printed, and the
#     saved logs, go through mask(). The address stays in the git-ignored
#     .build/ only. Reuses qa/upgrade's download.
set -euo pipefail
if [ -n "${CI:-}" ] || [ -n "${GITHUB_ACTIONS:-}" ]; then
  echo "live smoke: never in CI (it uses the live relay)" >&2
  exit 2
fi
if [ -z "${MVS_LIVE_SMOKE_OK:-}" ]; then
  echo "live smoke: needs the manager's OK for this run: MVS_LIVE_SMOKE_OK=\"<who/when>\"" >&2
  exit 2
fi
here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
case "$(uname -s)" in MINGW*|MSYS*) export MSYS_NO_PATHCONV=1; mount() { (cd "$1" && pwd -W); };; *) mount() { (cd "$1" && pwd); };; esac
TAG=${TAG:-v0.3.0}
# CORE_TGZ=<mvs-*-linux-x86_64.tar.gz> CORE_SHA256=<its sha256>: a core built
# by CI (e.g. a release dry run's artifact) instead of TAG's release. Both
# machines check the same sha256 before using it.
if [ -n "${CORE_TGZ:-}" ]; then
  [[ "${CORE_SHA256:-}" =~ ^[0-9a-f]{64}$ ]] || { echo "live smoke: CORE_TGZ needs CORE_SHA256 (64 lowercase hex)" >&2; exit 2; }
  got=$(sha256sum "$CORE_TGZ" | cut -d' ' -f1)
  [ "$got" = "$CORE_SHA256" ] || { echo "live smoke: CORE_TGZ sha256 mismatch" >&2; exit 2; }
  TAG="core-${CORE_SHA256:0:12}"
  dl="$repo/qa/upgrade/.build/$TAG"
  if [ ! -f "$dl/mvs-core" ]; then
    mkdir -p "$dl"
    tar --force-local -xzf "$CORE_TGZ" -C "$dl" # --force-local: "C:/..." is a file, not host:path
    cp "$(find "$dl" -type f -name mvs-core -path '*resources*' | head -1)" "$dl/mvs-core"
  fi
  echo "live smoke: core $TAG (sha256 checked)"
fi
dl="$repo/qa/upgrade/.build/$TAG"
work="$here/.build"
if [ ! -f "$dl/mvs-core" ]; then
  OLD="$TAG" NEW="$TAG" bash "$repo/qa/upgrade/run.sh" >/dev/null 2>&1 || true # downloads and checks only
fi
P="mvs-live-$(date +%s)-$RANDOM"
rv="$work/$P"
SIDES=${SIDES:-a b}
case "$SIDES" in "a b"|a|b) ;; *) echo "live smoke: SIDES must be \"a b\", a or b" >&2; exit 2;; esac
IMAGE=${IMAGE:-mvs-voice-e2e-app}
INVITE_MODE=${INVITE_MODE:-files}
case "$INVITE_MODE" in
  files) ;;
  paste)
    case "$SIDES" in a|b) ;; *) echo "live smoke: INVITE_MODE=paste runs one side per machine: SIDES=a or SIDES=b" >&2; exit 2;; esac
    [ -z "${RV_DIR:-}" ] || { echo "live smoke: INVITE_MODE=paste needs no RV_DIR" >&2; exit 2; }
    # A names its servers "live smoke <RUN_ID> <round>", so B's log shows it joined this run.
    RUN_ID=${RUN_ID:-$(printf '%04x%04x' $RANDOM $RANDOM)}
    [[ "$RUN_ID" =~ ^[A-Za-z0-9_-]{4,64}$ ]] || { echo "live smoke: RUN_ID must be 4-64 of A-Z a-z 0-9 _ -" >&2; exit 2; }
    if [ "$SIDES" = b ] && [ -z "${MVS_INVITE:-}" ]; then
      [ -t 0 ] || { echo "live smoke: side B needs MVS_INVITE='<side A's invite link>'" >&2; exit 2; }
      read -r -p "Paste side A's invite link: " MVS_INVITE
    fi
    if [ "$SIDES" = b ]; then
      MVS_INVITE=$(printf '%s' "$MVS_INVITE" | tr -d '[:space:]')
      [[ "$MVS_INVITE" =~ ^mv[sp]://join/ ]] || { echo "live smoke: MVS_INVITE is not an invite link (mvs://join/...)" >&2; exit 2; }
      export MVS_INVITE
    fi
    export RUN_ID
    ;;
  *) echo "live smoke: INVITE_MODE must be files or paste" >&2; exit 2;;
esac
export INVITE_MODE
# The rendezvous files (invites, timings): this run's folder, or, across two
# machines, RV_DIR/RUN_ID in a folder both sync.
if [ -n "${RV_DIR:-}" ]; then
  [[ "${RUN_ID:-}" =~ ^[A-Za-z0-9_-]{4,64}$ ]] || { echo "live smoke: RV_DIR needs RUN_ID (4-64 of A-Z a-z 0-9 _ -), the same on both machines" >&2; exit 2; }
  rdv="$RV_DIR/$RUN_ID"
else
  rdv="$rv"
fi
# This run's own copies, so runs of different tags can overlap.
mkdir -p "$rv/core" "$rdv"
# A reused RUN_ID would hand the other side this side's old invites or timings.
for s in $SIDES; do
  if compgen -G "$rdv/$s.*.json" >/dev/null || [ -e "$rdv/rows-$s.json" ]; then
    echo "live smoke: $rdv already has side $s files from an earlier run: use a new RUN_ID" >&2
    exit 2
  fi
done
cp "$dl/mvs-core" "$rv/core/mvs-core"
release_cfg=$(find "$dl" -name mvs-config.json -path '*resources*' | head -1)
for s in a b; do
  mkdir -p "$rv/cfg-$s"
  own="CFG_$(echo "$s" | tr a-z A-Z)"
  cp "${!own:-$release_cfg}" "$rv/cfg-$s/mvs-config.json"
done

# Hides the relay's host, invite links, peer IDs, server IDs (64 hex),
# multiaddr hosts, and IPv4/IPv6 addresses, also as a bare IP:port or
# [IPv6]:port (sync=debug prints SocketAddrs). Module paths such as
# mvs::join and clock times stay readable: an IPv6 must start after a
# non-word character.
# Every host in either side's config (relay and bootstrap entries).
relay_hosts=$(cat "$rv"/cfg-a/mvs-config.json "$rv"/cfg-b/mvs-config.json | grep -oE '/(dns4|dns6|dnsaddr|dns|ip4|ip6)/[^/"]+' | sed -E 's#.*/##; s#\.#\\.#g' | sort -u | paste -sd'|' -)
mask() {
  sed -E \
    -e "s#(${relay_hosts:-<no-relay-host>})#<relay-host>#g" \
    -e 's#mv[sp]://join/[^ "<>)]*#mvs://join/<link>#g' \
    -e 's#/(dns4|dns6|dnsaddr|ip4|ip6)/[^/ "]+#/\1/<masked>#g' \
    -e 's#/p2p/[1-9A-HJ-NP-Za-km-z]{40,}#/p2p/<peer>#g' \
    -e 's#(12D3KooW|Qm)[1-9A-HJ-NP-Za-km-z]{40,}#<peer>#g' \
    -e 's#[0-9a-fA-F]{64}#<id>#g' \
    -e 's#\[[0-9a-fA-F:.%]*:[0-9a-fA-F:.%]*\](:[0-9]+)?#<ip6>#g' \
    -e 's#([0-9]{1,3}\.){3}[0-9]{1,3}(:[0-9]+)?#<ip>#g' \
    -e 's#(^|[^0-9A-Za-z_:])([0-9a-fA-F]{1,4}:){7}[0-9a-fA-F]{1,4}#\1<ip6>#g' \
    -e 's#(^|[^0-9A-Za-z_:])[0-9a-fA-F:]*::[0-9a-fA-F:]*#\1<ip6>#g'
}
echo "live smoke $TAG, OK: $MVS_LIVE_SMOKE_OK" | mask

# The run's raw files go at the end: the release config (the relay's
# address), the binary and the rendezvous files (invite links).
# Across two machines each removes only its own side's files.
cleanup() {
  docker rm -f "$P-a" "$P-b" >/dev/null 2>&1 || true
  docker network rm "$P-a" "$P-b" >/dev/null 2>&1 || true
  rm -rf "$rv"/cfg-* "$rv/core"
  for s in $SIDES; do
    rm -f "$rdv/$s".invite-*.json "$rdv/$s".sent-*.json "$rdv/$s".reply-*.json "$rdv/$s".got-*.json
  done
  rm -f "$rdv/invite.txt" "$rdv/invite.txt.tmp"
}
trap cleanup EXIT INT TERM
for s in $SIDES; do docker network create "$P-$s" >/dev/null; done
side() { # role
  docker run -d --name "$P-$1" --network "$P-$1" -e ROLE="$1" -e ROUNDS="${ROUNDS:-10}" -e JOIN_LOG="${JOIN_LOG:-}"     -e INVITE_MODE -e RUN_ID -e MVS_INVITE -e JOIN_WAIT_S \
    -v "$(mount "$rv/core"):/core:ro" -v "$(mount "$rv/cfg-$1"):/cfg:ro" -v "$(mount "$here"):/qa:ro" -v "$(mount "$rdv"):/rendezvous" \
    "$IMAGE" sh -c "chmod 777 /rendezvous 2>/dev/null; runuser -u pwuser -- dbus-run-session -- sh -c 'eval \"\$(gnome-keyring-daemon --start --components=secrets)\"; export GNOME_KEYRING_CONTROL; printf test | gnome-keyring-daemon --replace --unlock --components=secrets >/dev/null && w=0 && until { dbus-send --session --print-reply --dest=org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus.NameHasOwner string:org.freedesktop.secrets | grep -q \"boolean true\" && dbus-send --session --print-reply --dest=org.freedesktop.secrets /org/freedesktop/secrets org.freedesktop.Secret.Service.ReadAlias string:default | grep -q collection/login; } || [ \$w -ge 150 ]; do w=\$((w+1)); sleep 0.2; done && echo keyring-wait=\$w >&2 && node /qa/live.mjs'" >/dev/null
}
for s in $SIDES; do side "$s"; done
# INVITE_MODE=paste, side A: show the round-1 invite here only, never in a
# log. It lets anyone join this run's test server and can carry relay
# hints: pass it to side B privately.
if [ "$INVITE_MODE" = paste ] && [ "$SIDES" = a ]; then
  echo "live smoke: run $RUN_ID, side A starting (launch check, identity, server)..."
  while [ ! -s "$rdv/invite.txt" ] && [ "$(docker inspect -f '{{.State.Running}}' "$P-a" 2>/dev/null)" = true ]; do sleep 1; done
  if [ -s "$rdv/invite.txt" ]; then
    printf '
=== Paste this invite on side B (MVS_INVITE), privately; it is not saved ===
%s
===

' "$(cat "$rdv/invite.txt")"
    rm -f "$rdv/invite.txt"
    echo "live smoke: waiting for side B (up to ${JOIN_WAIT_S:-1800} s for its first message)..."
  fi
fi
for s in $SIDES; do docker wait "$P-$s" >/dev/null; done
for s in $SIDES; do docker logs "$P-$s" 2>&1 | mask > "$rv/$s.log"; done
for s in b a; do if [ -f "$rv/$s.log" ]; then cat "$rv/$s.log"; fi; done | grep -E "core |launch check|round |FAIL|run .*invite ready|B is done|summary "
# Across two machines: both sides' timings here, and this side's masked log
# in the shared folder.
if [ "$rdv" != "$rv" ]; then
  cp "$rdv"/rows-*.json "$rv"/ 2>/dev/null || true
  for s in $SIDES; do cp "$rv/$s.log" "$rdv/$s.log"; done
fi
