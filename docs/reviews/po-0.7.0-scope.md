# 0.7.0 scope, order and acceptance criteria (product-lead)

Theme: **calls and relays that work across the internet, without our servers.** 0.6.0 shipped member relays with a reachability check (R1) and router port mapping (R1b). 0.7.0 makes them carry real traffic.

The standing rules apply to every item: neutral Hebrew, FSI/PDI isolation, AA contrast, reduced motion, and no promise of a date or of deletion we can't keep. Acceptance is given on a PR at a head SHA. Results go to `qa/` with no IPs, peer IDs or the relay domain.

All owner questions are answered (2026-12-02); see "Owner decisions" at the end. The owner answered Q1–Q4 and Q6–Q9, and delegated Q5 and Q10 to the manager ("use best practice; safe, and it must work without a server"). The closed alpha may start on 0.6.x, before 0.7.0; see "The closed alpha on 0.6.x".

## Order

| # | Item | Why this place |
| --- | --- | --- |
| 1 | Gossipsub latency fix (dev-sync, in progress) | Messages take 1–4 s where 0.3.1 took about 0.1 s. Everyone sees it in every chat. **The most important fix for the alpha:** ship it as a 0.6.x patch as soon as it passes |
| 2a | Relay addresses spread relay to relay | **Moved up by the owner (Q8):** a build carries only a bootstrap address, and clients learn every other relay from the network. **It starts after item 1 lands,** so no new relay-to-relay traffic confuses the latency measurements, and **ships in 0.7.x, after the 0.7.0 required update (T17-W1)** (TL plan). Needs the owner's relay-list key (owner, Q9: yes) |
| 2b | R1c → the relay table → R3, with invite link v2 in parallel once R1c's record format is fixed (`docs/design/relay-in-app-v2.md`) | The owner's top goal: users are the relays |
| 3 | G-81 internet calls on by default (remove the voiceP2p gate) | The largest voice gap. Needs 1 (no slow mesh) and benefits from 2 |
| 4 | Relay health in the server header, staff only (#638, UX #663) | Needs only R1 (uptime from presence, TL on #663), so it can be built in parallel at any time |
| 5 | T17 step 2c (#630 + dev-sync S3/S4), released as a **required update** (owner, Q3) | Finishes "a kick closes access". Writing and the required update turn on together |

If 0.7.0 runs late, 4 slips first. 5 slips only together with the required update. 1 and 3 don't slip. 2a isn't in 0.7.0: it follows in 0.7.x. The relay table is in 2b, so it can slip without holding 2a.

## Acceptance criteria

### 1. Gossipsub latency

Background: devops' latency hunt (2026-12-02). On today's relay, every delivery waits for a pull timer (1 s / 5 s), and nothing arrives by gossipsub push over relayed connections. Joins went from 0.3–0.5 s to 3–6 s. Suspects: libp2p 0.56 on the relay (#443), and relay-2 in the DHT (#459/#569).

- **Delivery:** with both members on our relay (no direct path), a message is shown to the other member within **500 ms at p95**, over **at least 40 rounds per direction** in `qa/live-smoke`, on the published build against the live relay. That's about 0.3.1's figure plus headroom.
- **Join:** a full-link join shows the server's channels within **2 s at p95**.
- **Push, not pull:** a sync=debug run shows the delivery arriving by gossipsub, not after a pull tick. Pulls stay as the safety net, unchanged.
- **Harness:** QA reports the joiner's key wait (#285/#288) as its own number, so B→A isn't counted twice (finding 1).
- No new connection, dial or port, and nothing published beyond today's topics. If the fix is relay-side, it goes through the live relay deploy rule (from main, with the manager's OK).
- The release notes say "messages arrive faster" only if the numbers above are met on the published build.

### 2. Relays: address propagation, R1c, the relay table, R3, invite link v2

**2a. Relay addresses spread relay to relay (owner, Q8)**
- A release build carries **only a bootstrap address**: one relay, with the TCP address that hole punching (DCUtR) needs, which the 0.6.0 release smoke found missing. No relay list is baked into builds.
- **Our relays' list is signed by a relay-list key that the owner holds offline.** Only its public key is pinned in the build; that's the only key material that ships, and there are no addresses. The private half never goes in the repo, CI or a relay's environment. **The owner said yes (Q9):** dev-updater builds the tooling, and the owner generates and holds the key. 2a can't ship until the key exists.
- **Clients fetch the list from our relays over a small request-response protocol,** off the gossipsub mesh and off the DHT. Relays may seed their list from PEER_RELAYS (#459/#569) and merge each other's signed lists, but clients don't depend on the relay-to-relay Kademlia path, which is a suspect in item 1 (TL). Our relays are public infrastructure, so this list isn't members-only.
- **Member relays** stay members-only. Their addresses travel as R1c records (below), never in our relays' list.
- A client keeps the relay addresses it learned in a local, verified peer cache (TL amendment on #561), so a later start works even when the bootstrap relay is down. The cache is on the device only: it's never synced, backed up or in diagnostics, the same rule as the relay table.
- **Tests:**
  - A fresh install with only the bootstrap address learns the other relay(s) and reserves on a relay **other than the bootstrap** within **60 s**, which proves it learned.
  - With the bootstrap relay then turned off, a client that started once before reconnects through another relay from its cache, with no new build.
  - A record with a bad signature or a past expiry is dropped, and so is a list that isn't signed by the pinned key. **A relay that isn't in the signed list can't add itself.** The list is capped, so one relay can't flood clients with addresses.
  - No private domain, LAN address or IP appears in the build config. The bootstrap address is a public hostname that isn't the private domain.


**R1c, signed address records**
- A member relay that R1 proved reachable publishes a signed, sequence-numbered address record (peer ID, addresses, expiry) to **members of its servers only**. It's pushed on change, and member relays re-serve it. Never to the DHT, to strangers or to non-members.
- **Re-serving is scoped by server:** there's one record per server, carried on that server's members-only channel. A member relay re-serves a record only to members of the server it came from, never to members of its own other servers (TL).
- **The IP-change test:** at least two R1-proven member relays (A moves, B stays), with the NAT members connected to B and our relays off. Pass: within **2 minutes** of A's IP change, A is re-proven by R1 at the new address, its record reaches the members through B, and the members reconnect to A's new address.
- **With a single member relay,** its move is recorded as "falls back to our relays when they're on". There's no 2-minute target for that case.
- A record with a bad signature, a lower sequence number or a past expiry is dropped. A LAN address is never published as reachable.

**The relay table (2b, before R3)**
- Each client keeps the RTT and uptime of the relays it uses, over 24 h, as rolling buckets, on the device only. It's never sent or synced, and never in diagnostics, reports or backups (SL).
- It's measured only on connections that are already open. No new dials just to measure.

**R3, member relays ranked by the table**
- Reservations go to our relays plus the best member relays by the table. There's a cap per relay, spread by hashing the client ID, so not everyone piles onto the best one.
- Gossip fan-out stays as it is. Sends are never narrowed to 1–3 relays (TL).
- **The end-to-end test (carried over from 0.6.0 item 1):**
  - **Setup:** two members behind ordinary home NAT and a third member reachable by an open IP or by R1b port mapping. They're introduced with our relays on (or through a hinted v2 link once it exists). Then our relays are turned off, and the 10 minutes start.
  - **For 10 minutes,** the two NAT members exchange messages in both directions through the third member's app. That spans at least 4 member-relay circuit renewals (2 min / 8 MB per circuit).
  - **Pass:** 0 lost messages in either direction, and no message delayed by more than **5 s** around a circuit renewal. The relay's reservations stay within its caps (16 circuits, and the per-relay reservation cap).
- Members behind CGNAT use relays and never serve.
- **Fallback:** when no member relay is reachable, a client is back on our relays within **60 s**, if ours are on. NC-1 counts such a server as "servers with 0 reachable members".

**Invite link v2 with relay hints (design §2, option D)**
- A link carries at most **3** hints (owner, Q1): R1-proven relays only, IP:port plus a 16-byte peer ID prefix. The noise handshake checks the full ID, so a wrong hint fails closed.
- Hints come only from members who turned on "My address in invite links" (relay-in-app UX §4), which is separate from relaying, off by default, and never available to minors.
- Only links with hints expire, after **7 days**. An old link still works through our relays.
- **18+ servers:** links are hint-less unless the owner allows hints. **Other servers:** the creator's hint toggle is off by default, with the one-line note.
- When the link carries hints, the invite dialog shows `invite.hintsNote` and never names who is listed.
- A joiner with a hinted link joins with **our relays off** when one listed relay is up.
- **Public addresses only:** a hint is never a LAN, loopback, link-local or CGNAT (100.64.0.0/10) address. The link writer refuses to add one, and the reader ignores one.
- **A fuzz test of the v2 link parser** (SL condition, design §2): hostile links (overlong, truncated, bad hint counts, bad addresses or IDs) are refused cleanly, never crash, and never dial.
- **Order:** invite v2 depends on R1 and R1c, not on the table or R3. It can be built in parallel with them once R1c's record format is fixed (TL).

### 3. G-81 internet calls on by default

- The criteria in `docs/reviews/po-acceptance-0.5.md` (G-81) apply:
  - home NAT ↔ home NAT is required;
  - setup within 10 s at p95;
  - under 400 ms at p95 over a direct path;
  - no STUN, TURN or media server (owner rule);
  - "אין חיבור קולי" when there's no path, and the call continues for the others.
- **The voiceP2p gate is removed only after:**
  - QA's two-network test passes on the published release candidate;
  - the AEC speaker test passes, with no echo on laptop speakers;
  - the latency fix (1) is in.
- The release notes name the network pairs that were tested. CGNAT and cellular are measured and recorded, with no promise.
- The IP notice (v3) shows before the first direct call. Audio through another member's computer is disclosed the same way as member relays.
- Relayed calls use our relays first, and a member relay only if ours are unreachable (SL default). That order is an earlier owner question (privacy vs decentralization), not reopened here.
- Under "relay only", there are still no calls.

### 4. Relay health in the server header

The full criteria are in `docs/reviews/po-0.6.0-scope.md`, section "0.6.x / 0.7: relay health" (#638), and the UX spec is `docs/ux/specs/relay-health.md` (#663). It needs only R1: uptime comes from presence, not from the relay table (TL on #663). In short:
- **Red:** 0–2 relays, shown at once.
- **Green:** at least 6 relays at ≥95% uptime over this client's last 24 h.
- **Yellow:** everything else.
- **Measuring:** under 24 h of this client's own data, which blocks only green.
- The count is shown capped at "6+". The count and colour refresh at most every 10 minutes.
- The api returns only `{ count bucket, colour, measuring }`. There's no per-relay surface anywhere, and RR3 isn't made easier.
- The colour is never shown alone: it comes with an icon and text, in neutral Hebrew, at AA contrast.
- **Who sees it: owners and admins only (owner, Q2).** Plain members see nothing. The core gives them no health data at all, and the members' chip (UX spec §3) isn't built.
- The tests are listed in #638: the thresholds at 2/3, 5/6 and 94/95%, measuring, CGNAT excluded, a switch-off reflected within 10 minutes, and no health data at all for members below admin.

### 5. T17 step 2c (#630, with dev-sync's S3/S4)

- **Invites:** after a secret rotation, the old short link is no longer served. My live invites are re-published under the new secret, and full links carry it. The owner and admins get the `invites-reissued` notice, in UX's wording, with a way to re-share. Plain members get nothing.
- **Sync handover:** members on the current version move to the new topics, handles and LAN beacon key with no visible gap. Old secrets are frozen at the rotation's causal past for 7 days. A kicked identity pulls no new records after the rotation (QA, two networks).
- **Admin leave rotation:** with the owner away, an admin rotates for a leave after 24 h plus up to 6 h of jitter, and not if a newer rotation already dropped the leaver.
- `WRITE_SECRET_ROTATION` is turned on only in the release that carries both the api and sync sides, with the TL's and SL's OK. T17-pre is already shipped, so older versions show "update needed", never a silent failure.
- **Required update (owner, Q3):** 0.7.0 is a required update, released together with the T17 write flip. Older versions get the required-update banner (#577): they can read and copy, but can't send until they update. If T17 writing isn't ready for 0.7.0, the required update moves with it to the release that has it.
- The release notes say that 0.7.0 is a required update, and why: kicks now close access, and older versions stop syncing a server after a kick.

## The closed alpha on 0.6.x (owner, Q6 and Q7)

The owner starts the alpha this week or next, with 2–3 friends, over the internet. There's no hosted machine: our relays stay on the owner's server. It may start on 0.6.x, before 0.7.0.

**The minimum for that alpha, in order:**
1. **The gossipsub latency fix (item 1), as a 0.6.x patch.** This matters most. Today every message waits 1–4 s, and that's the first thing friends will notice. The item 1 criteria apply.
2. **A working bootstrap address in the build:** reachable from outside the owner's network, and with the TCP address hole punching needs (2a, first bullet). Without it, friends on other networks stay relayed or can't punch.
3. **A second relay, as a stopgap (Q10).** 2a is unlikely to be ready this week: it's a new protocol plus an infra change and an SL review, and it starts after item 1. The stopgap ships our second relay's address in the build's existing relay list (up to 4), for the 0.6.x alpha build only. **It goes in only after the latency hunt (item 1) clears relay-2, on the TL's go to devops, and with a public hostname only.** **Until then,** the alpha runs on one relay, and a relay outage stops new messages until it's back. The Docker auto-start fix on the owner's server matters here.

**Known for an alpha on 0.6.x** (tell the friends):
- Calls work only on the same network. Internet calls are still behind the voiceP2p gate (item 3).
- Member relaying helps only with an open port or router port mapping.
- Abuse reports: in-app reports go to the server's owners and admins (G-48), and About shows the 105 child-safety line. About shows no abuse address until the owner creates the mailbox (Q5). That doesn't block a 0.6.x release, since the release check (#582) stays a draft until then.
- For bug reports, friends attach the diagnostics file. It has no addresses, IDs or names (NC-1).

## Backlog (owner direction, later than 0.7)

- **Relaying for invited people who haven't joined yet (owner, Q4).** To make servers stronger, each member's app relays for up to X people who were invited to the same server but haven't joined yet. It needs its own design and an SL review: how an invite proves it's for this server, the value of X, the budget, and what the relaying member learns about the invitee. This replaces R2 (relaying for strangers), which isn't planned.

## Owner decisions (2026-12-02)

| # | Question | Owner's answer | What it changes |
| --- | --- | --- | --- |
| Q1 | Relay hints per invite link: 3 or 5 | **3** | Invite link v2 carries at most 3 hints |
| Q2 | What plain members see of relay health | **Nothing.** Health is for staff only | No members' chip; the core gives members no health data |
| Q3 | K2: a required update | **Yes, 0.7.0, together with the T17 write flip** | Item 5 |
| Q4 | R2: relaying for strangers | **Not for now.** Later: relay for people invited to the same server who haven't joined yet | R2 is dropped; a backlog item replaces it |
| Q9 | The relay-list signing key (item 2a, TL B1 on #670) | **Yes.** The owner generates and holds an offline key, and only its public half is pinned in builds. dev-updater builds the tooling | Item 2a can ship once the key exists |
| Q10 | The alpha stopgap: relay-2 in the 0.6.x alpha build's static relay list | **Yes, with conditions** (delegated to the manager). Only after the latency hunt clears relay-2, on the TL's go to devops, with a public hostname only. The design stays as in Q8 | Alpha minimum, step 3 |
| Q5 | MVS_ABUSE_ADDRESS: which address, stored how | **Delegated to the manager.** No server of ours handles abuse reports: in-app reports go to the server's owners and admins (G-48), and About shows the 105 child-safety line. MVS_ABUSE_ADDRESS will be a dedicated mailbox at a mainstream email provider (not our domain, nothing we host), held as a repo secret. The owner creates it when convenient | Until it exists, About shows only the 105 line, and #582 stays a draft. It doesn't block the alpha |
| Q6 | Where the alpha relay and seeder run | **The owner's own server.** The alpha is the owner and 2–3 friends over the internet. No hosted machine | "The closed alpha on 0.6.x" |
| Q7 | The alpha go | **The owner starts it, this week or next.** It may be on 0.6.x | The latency fix ships as a 0.6.x patch first |
| Q8 | Relay addresses in the build | **No list in builds.** Relay addresses spread relay to relay through the network, and a build carries only a bootstrap address | Item 2a: it starts after item 1 and ships in 0.7.x, after the 0.7.0 required update |

## Out of 0.7.0

- Removing our relays: it needs field data first (NC-1), and it's an owner decision later.
- Relaying for invited people who haven't joined yet (see "Backlog").
- The draft store (G-DR1) and the other P2 items stay in the backlog.
