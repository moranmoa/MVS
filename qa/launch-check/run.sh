#!/bin/bash
# 0.7.0 launch check on a real mvs-core, in Docker (each case a fresh
# container, so a fresh HOME and update state):
#
#   CORE=qa/upgrade/.build/<label>/mvs-core bash qa/launch-check/run.sh [offline online stale]
#
# CORE must be built with MVS_APP_VERSION set (a packaged-like core), or the
# launch check never runs. offline and stale use --network none; online uses
# Docker's default bridge to reach the public alpha update manifest on GitHub.
# No relay is used.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
case "$(uname -s)" in MINGW*|MSYS*) export MSYS_NO_PATHCONV=1; mount() { (cd "$1" && pwd -W); };; *) mount() { (cd "$1" && pwd); };; esac
CORE=${CORE:?CORE=path to a packaged-like mvs-core}
core_dir="$(cd "$(dirname "$CORE")" && pwd)"
cases=("$@"); [ ${#cases[@]} -gt 0 ] || cases=(offline online stale)
rc=0
for c in "${cases[@]}"; do
  net=none; [ "$c" = online ] && net=bridge
  docker run --rm --network "$net" -e CASE="$c" \
    -v "$(mount "$core_dir"):/core:ro" -v "$(mount "$here"):/qa:ro" \
    mvs-voice-e2e-app sh -c "runuser -u pwuser -- dbus-run-session -- sh -c 'eval \"\$(gnome-keyring-daemon --start --components=secrets)\"; export GNOME_KEYRING_CONTROL; printf test | gnome-keyring-daemon --replace --unlock --components=secrets >/dev/null; sleep 1; HOME=\$(mktemp -d) node /qa/launch.mjs'" || rc=1
done
exit $rc
