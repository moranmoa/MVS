# A small image for one live-smoke side (qa/live-smoke/run.sh, IMAGE=mvs-live-smoke):
# Node for live.mjs, plus D-Bus and GNOME Keyring so the Linux mvs-core has
# a Secret Service of its own. The identity lives in this container's
# throwaway keyring, never in the host's (the core's keychain names are
# fixed, so a core run natively on a machine with MVS installed would use
# that machine's real identity).
#
#   docker build -t mvs-live-smoke qa/live-smoke
# Pinned by digest (multi-arch index of node:22-bookworm-slim, 2026-12-03).
FROM node:22-bookworm-slim@sha256:be979e5523c76fa4d5ca4ebd3099078f220aa47ec39c48ad5b5df9314debd6eb
RUN apt-get update \
 && apt-get install -y --no-install-recommends dbus gnome-keyring ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --create-home pwuser
