# R1b: router port mapping, implementation plan (dev-sync)

Status: plan for TL and SL review before the code. It builds on R1 (#565), the SL's conditions PM1–PM11 (`sec-lead-port-mapping.md`), the default in `relay-in-app-v2.md` §1, and the UX spec `docs/ux/specs/relay-in-app.md` §3.

## Phasing (three PRs, so each is reviewable)
1. **R1b-1, this PR:** the sync side with **PCP and NAT-PMP** (RFC 6887 / RFC 6886), node wiring, and R1 confirming a mapped port. Both protocols are small fixed-format UDP exchanges with the default gateway only, hand-written with no new crate.
2. **R1b-2: UPnP IGD** (SSDP plus SOAP over plain HTTP), hand-written per PM6–PM8:
   - a gateway-only `LOCATION`;
   - a 64 KiB cap and timeouts;
   - a minimal tag scanner, not an XML library;
   - no listener and no `SUBSCRIBE`.
   Most home routers speak UPnP only, so R1b isn't done until this lands.
3. **R1b-3: the api** (setting, state, the one-time ask) and CONFORMANCE. dev-ui builds the UI to the UX spec.

## Sync: `core/sync/src/portmap.rs`

**Gateway.** The default IPv4 gateway and our LAN address on that interface:
- Linux: parse `/proc/net/route`;
- Windows: `GetBestRoute2`, via an extra feature on the `windows-sys` already in the tree (SL: one feature, no new crate);
- macOS: deferred (desktop builds today are Windows and Linux).

No gateway means no mapping, with state `unavailable`.

**Request.** PCP `MAP` first, then NAT-PMP if the gateway answers PCP with `UNSUPP_VERSION`.
- The internal port is the core's TCP listen port, plus the UDP (QUIC) port when it listens on one.
- The suggested external port is the same number.
- Lease: 3600 s, renewed at half lease (PM4).
- Retries use the RFCs' backoff, capped at 4 tries.

**Answers (untrusted, PM7):**
- fixed sizes are checked;
- the nonce must match (PCP);
- the opcode, result code and protocol must match the request.

**PM2.** Refuse, and delete at once, when the external address is private, `100.64/10` or loopback, or when it differs from the IP that members observe for us (R1's `observed_by`, by 2 peers or more). State `not-possible`.

**PM4 delete:**
- when relaying turns off;
- relay-only;
- quiet (RU1);
- sign-out (the core calls `set_port_map(false)`);
- shutdown, as best effort.

**Start-up:** a stale mapping of ours is removed. For PCP and NAT-PMP, a delete of our own internal port is exactly "ours", with no lookup needed.

**State for the api:** `off | asking | on { external_port } | refused | not-possible | unavailable`, with no addresses (PM11). Logs: the external IP at debug level only, and redacted.

## R1 with a mapping (PM5)
A mapping is never proof on its own.
- While mapped, R1's ask carries the **external** port.
- The asker's `own_candidate` accepts that external port (as well as listen ports) **only while the mapping is live**.
- The helper dials the connection IP plus that port, as today. The probe arrives through the router on our listen port: `same_port` compares the answer's port with the external port, and the probe's local port with the internal port.

**PM9.** A new external address from a mapping response drops `reachable` at once and starts a new R1 round. Members only learn the address through the next signed offer (R1c).

## Who maps (gating)
In sync, `member_relay_want` gains `port_map: bool`. The api decides it:
- the setting **On** with the PM1 line shown;
- or **Auto** after the one-time ask was accepted;
- and never for a minor, relay-only, on battery, metered, or under the global off switch. That's the same gate as `effective`, reusing `member_relay_now`, so battery and metered pause it (#640).

In sync, the mapping exists only while `apply_member_relay` would serve, ignoring the R1 confirmation (we map in order to get confirmed):

`wanted && port_map && !relay_only && !quiet`.

## Tests (R1b-1)
- **Unit:** encode and decode for PCP and NAT-PMP, refusing a wrong nonce, size, opcode or result; and PM2 (private, CGNAT, or an external address that differs from the observed one).
- **Node, with a fake gateway** (a UDP responder on loopback, reached through a test hook):
  - map, renew and delete on relaying off, relay-only and quiet;
  - never map while relay-only;
  - a mapped address is never offered without a dial-back;
  - a new external address drops `reachable`.

## Questions for review
1. Is the order (PCP, NAT-PMP, then UPnP in R1b-2) fine, given that UPnP is what most routers support?
2. For Windows gateway discovery: an extra `windows-sys` feature (`Win32_NetworkManagement_IpHelper`), or a different route?
3. Is IPv4 only acceptable for R1b? PCP can map IPv6 pinholes later.

## Decided in review (TL and SL on #646), and as built in R1b-1
- **Protocol order:** PCP, then NAT-PMP, within about 2 s together (`portmap::BUDGET`), then UPnP (R1b-2). Which protocol a gateway answered is remembered. R1b-1 and R1b-2 ship in the same release. R1b-3 (the api) waits for R1b-2.
- **Windows gateway:** `GetBestRoute` (IPv4, a route lookup only), which needs two `windows-sys` features: `Win32_NetworkManagement_IpHelper` and `Win32_Networking_WinSock`. `GetBestRoute2` would need a third (Ndis).
  - No subprocess and no new crate.
  - A gateway that isn't a private or link-local address is never used (PM6).
- **SL A1:** we send only to the gateway on port 5351. The socket is bound to our LAN address and connected to the gateway, so the system drops answers from any other source, and it's closed after each exchange.
- **SL A2:** a granted lease is capped at 3600 s. For a map, a lease of 0 or more than a day is a refusal (`portmap::lease_ok`).
- **SL A3 and TL:** with fewer than 2 members observing us, the external address is **unverified**. It's never offered or hinted, and only R1's dial-back can prove it (PM5). With 2 or more observers, a different external address means double NAT: no mapping (PM2).
- **Pause:** battery and metered pause relaying, which makes the core's `effective` false. The api then turns relaying off in the node, and the mapping is deleted (PM4). The api-level test comes with R1b-3, where the api drives `set_port_map`.
- **IPv6** (PCP pinholes) goes on the board, with its own review.
- **Shutdown:** the delete is best effort. The 1 h lease bounds a mapping left behind, and the next start's request for the same internal port takes it over.
