# The relay-list key

The relay-list key signs the **public relay list**: the relays our own relays
serve on `/mvs/relays/1` (Q8), so the app can learn relays beyond the bootstrap
address. Only the public half ships in the build, pinned in
`core/updater/trust/relay-list-keys.json`. A list signed by any other key is
refused. So is an unsigned, expired or malformed list.

It is **not** the update key. A leaked relay-list key cannot ship code, and a
leaked update key cannot sign a relay list. The two use separate signing
contexts as well, so no signature works across them.

## What a leaked key can and cannot do

- **It can:** sign a list that sends clients to relays an attacker runs, until
  the key is dropped from the build. A relay can't read messages: they are
  end-to-end encrypted. But it can see who connects when, drop traffic, or
  slow the network down. Treat a leak as an incident.
- **It cannot:** sign updates, flags or server data; or make a list valid for
  more than 90 days. Every list expires (`expiresAt`), at most 90 days after
  it was signed.

## Creating it (owner, once)

On the offline machine, with the `updater` CLI built from a reviewed commit:

```powershell
.\.github\scripts\new-relay-list-key.ps1 -Updater <path to updater.exe>
```

- The key goes to `%USERPROFILE%\mvs-keys\relay-list.key` by default (or
  `-OutDir`). It must be outside any git checkout and any cloud-synced
  folder (OneDrive, Dropbox, Google Drive, iCloud); the script and the
  updater refuse those.
- The `.key` file is readable by your account only. The `.pub` file is public.
- The script prints the public key. Paste it into
  `core/updater/trust/relay-list-keys.json` in a PR; the tech lead **and** the
  security lead review it. Until a build ships with that key, clients accept
  no relay list at all.

Same rules as the update key (`core/updater/SECURITY.md`, "Storing root
keys"): no agent and no CI job ever creates, sees or holds it.

## Where it lives, and backup

- **Working copy:** on an **encrypted volume** (BitLocker To Go or VeraCrypt)
  on a removable drive. Mount it only while signing. Using the default
  `%USERPROFILE%\mvs-keys` is fine only if that folder is on an encrypted
  disk and not synced anywhere.
- **Backup:** right after creating it, put a second encrypted copy in another
  place (a second drive kept elsewhere). Test that the backup opens.
- Keep it on a different drive from the update `root.key`, so one lost or
  stolen drive never exposes both.
- Never email it, paste it, or put it in a password manager that syncs to the
  cloud.

## Signing a list (owner, every ≤ 90 days)

`relays.json` lists our public relays. The peer ID goes in `peer`, not in the
address:

```json
[ { "peer": "12D3KooW...", "addrs": [ "/dns4/relay.example.org/tcp/4001" ] } ]
```

Each address is a host and one transport, nothing more:
- the host is `/ip4/…`, `/ip6/…`, `/dns4/…`, `/dns6/…` or `/dns/…`;
- the transport is `/tcp/<port>` or `/udp/<port>/quic-v1`.

IP literals must be public. Private (LAN), loopback, link-local, CGNAT,
unique-local, multicast, documentation and other reserved ranges are refused,
and so are names that only resolve locally (`localhost`, `.local`, `.lan`,
`.home.arpa`, …). An accidental LAN address can't be signed: the check runs
before signing, and again in every client's verification.

```powershell
# Dry run: checks the list and shows what would be signed; the key isn't read.
.\.github\scripts\sign-relay-list.ps1 -Relays .\relays.json -WhatIf
# Sign (valid 30 days by default, at most 90), then verify against the .pub.
.\.github\scripts\sign-relay-list.ps1 -Relays .\relays.json -Days 30
```

- The script warns when the key's public half is not pinned in this checkout.
- **Re-sign before `expiresAt`.** Clients keep their cached list only until
  it expires.
- Publishing the signed file to the relays is the relay side's job (devops,
  `/mvs/relays/1`).

The same steps without the scripts: `updater check-relays`, `updater
sign-relays` and `updater verify-relays` (run `updater` for usage).

## Rotation (planned)

1. Create the next key: `new-relay-list-key.ps1 -Name relay-list-2`.
2. Pin **both** keys in `relay-list-keys.json` (current first, then next; at
   most two). Ship that build, and wait until the builds that only know the
   old key have been replaced (a required update can force it).
3. Sign new lists with the new key only.
4. Drop the old key from `relay-list-keys.json` in the next release, then
   destroy the old key and its backup.

## If the key leaks or is lost

- **Leaked:**
  - ship a build pinning only a new key, as a **required update**;
  - sign a fresh list with the new key;
  - lists the old key signed stop working on updated clients at once, and
    on the rest at their `expiresAt`.
  - Tell the security lead first.
- **Lost (no backup):** same steps, without the urgency. Clients keep using
  their last valid list until it expires, then the bootstrap address.
