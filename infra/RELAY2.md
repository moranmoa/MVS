# Relay-2 on the owner's PC (interim)

Owner, 2026-11-17: a second live relay runs **in Docker on the same PC** as
relay-1 until a real second host exists. It is a separate compose project
with its own identity, so clients can treat it as an independent relay.

| | relay-1 | relay-2 |
|---|---|---|
| compose project | `infra` | `infra2` |
| container | `infra-relay-1` | `infra2-relay-1` |
| volume (node key, backup mailbox) | `infra_relay-data` | `infra2_relay-data` |
| peer ID | its own | **its own** (generated on first start; never copy relay-1's key) |
| host ports | 4001/tcp, 4001/udp, 4002/tcp (wss via the proxy) | **4011/tcp, 4011/udp (QUIC)**, 4012/tcp on 127.0.0.1 only |
| wss | yes (reverse proxy) | no |

## Run it

From a checkout of `main`, with relay-2's own `.env` kept outside the repo
(start from relay-1's: same `DOMAIN`, `EXTERNAL_ADDRS` with port **4011** and
no `wss` entry, `WS_BIND=127.0.0.1`):

```powershell
docker compose -p infra2 -f infra/docker-compose.yml -f infra/docker-compose.relay2.yml --env-file <relay2 dir>\.env up -d --build relay
```

`docker-compose.relay2.yml` only moves the host ports; the service is
relay-1's, hardening included. After the first start, set `PROXY_IPS` in
relay-2's `.env` to the `infra2_default` network's gateway (Docker Desktop
rewrites inbound source addresses to it, like relay-1's), then run the same
command again. Relay-2's peer ID is in its first `relay node started` log
line; keep it out of the repo.

## One DHT for both relays (`PEER_RELAYS`)

Each relay's `.env` names the other in `PEER_RELAYS` (comma-separated,
pinned by `/p2p/`, **IP addresses only**: the relay has no DNS since #443).
They then share one DHT: a client asking relay-2 about a backup tag only
relay-1 holds is pointed at relay-1. On the same PC, each reaches the other
through the Docker host, via its own network's gateway and the other's
*host* port:

```text
relay-1 .env:  PEER_RELAYS=/ip4/<infra_default gateway>/tcp/4011/p2p/<relay-2 peer id>
relay-2 .env:  PEER_RELAYS=/ip4/<infra2_default gateway>/tcp/4001/p2p/<relay-1 peer id>
```

The start-up log shows `peer relays peer_relays=1`; a bad entry is skipped
with a warning naming its position only.

**Ops rule (Security Lead):** `PEER_RELAYS` holds only the Docker network
gateway address, **never the host's LAN IP**. The relay uses these addresses
to dial only and removes them from its DHT once the other relay identifies
itself, so they aren't served to clients (#459).

## Router (owner)

Forward to this PC, next to relay-1's 4001 rules:

- **4011/tcp**: libp2p TCP
- **4011/udp**: libp2p QUIC

Nothing else: relay-2 has no wss and no STUN.

## How clients address it

Multiaddrs, pinned by peer ID (placeholders here; real values live in repo
variables, never in git):

```text
/dns4/<relay-host>/tcp/4011/p2p/<relay-2 peer id>
/dns4/<relay-host>/udp/4011/quic-v1/p2p/<relay-2 peer id>
```

(`/ip4/<public ip>/...` works the same if there is no DNS name.)

## Adding relay-2 to the alpha build's static list

**Not cleared yet.** Q10 condition (Tech Lead): latency numbers with relay-2
in the path pass on two networks, measured in the approved live round. That's
not before 2026-12-04 05:00Z, and the second network is the owner's laptop or a
phone hotspot. Steps 1–5 start only after that.

The client side is ready, because multi-relay parts A–C (#409, #448, #477)
take a relay list and a bootstrap list (see "What the client needs"). After
the measurement, what's left is configuration, nothing in git:

1. **Router (owner):** 4011/tcp and 4011/udp forwarded to this PC (above).
   Confirm it from outside in the live measurement.
2. **A public hostname for relay-2 (owner, Q10):** a DNS name that points at
   the public IP. Never the private domain, never a bare IP in the build.
3. **Repository variables (owner or manager only).** List entries are
   separated by commas, and each one is pinned by `/p2p/`:

   ```text
   MVS_RELAY_ADDRS     = /dns4/<relay-1 host>/tcp/443/wss/p2p/<relay-1 id>,
                         /dns4/<relay-2 host>/tcp/4011/p2p/<relay-2 id>
   MVS_RELAY_TCP_ADDRS = /dns4/<relay-1 tcp host>/tcp/4001/p2p/<relay-1 id>,
                         /dns4/<relay-1 tcp host>/udp/4001/quic-v1/p2p/<relay-1 id>,
                         /dns4/<relay-2 host>/tcp/4011/p2p/<relay-2 id>,
                         /dns4/<relay-2 host>/udp/4011/quic-v1/p2p/<relay-2 id>
   ```

   - The lists take precedence over `MVS_RELAY_ADDR` and
     `MVS_RELAY_TCP_ADDR`, which stay as the fallback.
   - Relay-1's wss entry stays first: it becomes `relay`, the default
     route.
   - Every relay needs at least one bootstrap entry, and every bootstrap
     entry must belong to a listed relay, or the build fails.
4. **Check before a tag:** run the release workflow by hand
   (workflow_dispatch). Its "check relay variables" job runs the same
   `write-relay-config.mjs` as the tag build and prints counts only (here
   "2 relays configured", "4 bootstrap address(es) configured").
5. **The next tag build** carries both relays. Live relay config changes
   (PEER_RELAYS, compose) still go only from main, with the manager's OK.

## What the client needs

The earlier caveats are closed by multi-relay part B (#477; checked by the
Tech Lead on main, 2026-12-03):

- **Every listed relay is a relay of ours.** `syncnet.rs` passes relays 2..n
  as `more_relays`. `Node::new` dials each one and keeps a circuit reservation
  on each (`discover` → `listen_on_circuit(i)`).
- **Device link (#398): closed.** `link_request` dials `circuits_to(peer)`, a
  circuit through each relay of ours that we're connected to. Two devices on
  different relays meet through whichever relay both hold.
- **Backups (GAP-9): closed for clients.** `put_backup` writes to
  `relays_connected()`, which is every connected relay's mailbox. The fetch
  asks each connected peer, relays included. Provider republishing can stay
  off.
- **Residual (not a blocker):** a client that reaches only one relay writes
  only to that one, the same as when a relay is down today.

## Limits of "the same PC"

Same uptime, same internet connection and the same Docker Desktop NAT as
relay-1, so it adds an independent identity, not independent availability.
It moves to its own host (and `network_mode: host`, #220) later.

## Follow-ups

- With the next `infra/relay` libp2p update, move off `hickory-proto` 0.25
  (advisories; lower risk for the relay, whose DNS use is only its own
  config).
