# 0.7.0 scope, order and acceptance criteria (product-lead)

Theme: **calls and relays that work across the internet, without our servers.** 0.6.0 shipped member relays with a reachability check (R1) and router port mapping (R1b). 0.7.0 makes them carry real traffic.

The standing rules apply to every item: neutral Hebrew, FSI/PDI isolation, AA contrast, reduced motion, and no promise of a date or of deletion we can't keep. Acceptance is given on a PR at a head SHA. Results go to `qa/` with no IPs, peer IDs or the relay domain.

Owner questions are marked **OWNER Qn** and collected in the last section, so they can be put to the owner in one go. Until an answer comes, each item is built to the stated default.

## Order

| # | Item | Why this place |
| --- | --- | --- |
| 1 | Gossipsub latency fix (dev-sync, in progress) | Messages take 1–4 s where 0.3.1 took about 0.1 s. Everyone sees it in every chat, and it hides other measurements |
| 2 | Relay-in-app: R1c → relay table → R3, with invite link v2 in parallel once R1c's record format is fixed (`docs/design/relay-in-app-v2.md`) | The owner's top goal: users are the relays. Calls (3) and the health header (4) need the relay table |
| 3 | G-81 internet calls on by default (remove the voiceP2p gate) | The largest voice gap. Needs 1 (no slow mesh) and benefits from 2 |
| 4 | Relay health in the server header (#638) | Needs only the relay table from 2, not R3, so it can follow the table directly |
| 5 | T17 step 2c: invites, sync handover, admin leave rotation (#630 + dev-sync S3/S4) | Finishes "a kick closes access". Writing stays off until both sides are in |
| – | R2, relaying for strangers | **OWNER Q4.** Last, and only if the owner says yes |

If 0.7.0 runs late, 4 slips first, then 5. 1 and 3 don't slip.

## Acceptance criteria

### 1. Gossipsub latency

Background: devops' latency hunt (2026-12-02). On today's relay, every delivery waits for a pull timer (1 s / 5 s), and nothing arrives by gossipsub push over relayed connections. Joins went from 0.3–0.5 s to 3–6 s. Suspects: libp2p 0.56 on the relay (#443), and relay-2 in the DHT (#459/#569).

- **Delivery:** with both members on our relay (no direct path), a message is shown to the other member within **500 ms at p95**, over **at least 40 rounds per direction** in `qa/live-smoke`, on the published build against the live relay. That's about 0.3.1's figure plus headroom.
- **Join:** a full-link join shows the server's channels within **2 s at p95**.
- **Push, not pull:** a sync=debug run shows the delivery arriving by gossipsub, not after a pull tick. Pulls stay as the safety net, unchanged.
- **Harness:** QA reports the joiner's key wait (#285/#288) as its own number, so B→A isn't counted twice (finding 1).
- No new connection, dial or port, and nothing published beyond today's topics. If the fix is relay-side, it goes through the live relay deploy rule (from main, with the manager's OK).
- The release notes say "messages arrive faster" only if the numbers above are met on the published build.

### 2. Relay-in-app: R1c, the relay table, R3, invite link v2

**R1c, signed address records**
- A member relay that R1 proved reachable publishes a signed, sequence-numbered address record (peer ID, addresses, expiry) to **members of its servers only**. It's pushed on change, and member relays re-serve it. Never to the DHT, to strangers or to non-members.
- **Re-serving is scoped by server:** there's one record per server, carried on that server's members-only channel. A member relay re-serves a record only to members of the server it came from, never to members of its own other servers (TL).
- **The IP-change test:** at least two R1-proven member relays (A moves, B stays), with the NAT members connected to B and our relays off. Pass: within **2 minutes** of A's IP change, A is re-proven by R1 at the new address, its record reaches the members through B, and the members reconnect to A's new address.
- **With a single member relay,** its move is recorded as "falls back to our relays when they're on". There's no 2-minute target for that case.
- A record with a bad signature, a lower sequence number or a past expiry is dropped. A LAN address is never published as reachable.

**The relay table**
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
- A link carries at most **3** hints by default (**OWNER Q1**): R1-proven relays only, IP:port plus a 16-byte peer ID prefix. The noise handshake checks the full ID, so a wrong hint fails closed.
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

The full criteria are in `docs/reviews/po-0.6.0-scope.md`, section "0.6.x / 0.7: relay health" (#638). In short:
- **Red:** 0–2 relays, shown at once.
- **Green:** at least 6 relays at ≥95% uptime over this client's last 24 h.
- **Yellow:** everything else.
- **Measuring:** under 24 h of this client's own data, which blocks only green.
- The count is shown capped at "6+". The count and colour refresh at most every 10 minutes.
- The api returns only `{ count bucket, colour, measuring }`. There's no per-relay surface anywhere, and RR3 isn't made easier.
- The colour is never shown alone: it comes with an icon and text, in neutral Hebrew, at AA contrast.
- **Who sees it: OWNER Q2.** The default is owners and admins only.
- The tests are listed in #638: the thresholds at 2/3, 5/6 and 94/95%, measuring, CGNAT excluded, a switch-off reflected within 10 minutes, and no count for members below admin under the default.

### 5. T17 step 2c (#630, with dev-sync's S3/S4)

- **Invites:** after a secret rotation, the old short link is no longer served. My live invites are re-published under the new secret, and full links carry it. The owner and admins get the `invites-reissued` notice, in UX's wording, with a way to re-share. Plain members get nothing.
- **Sync handover:** members on the current version move to the new topics, handles and LAN beacon key with no visible gap. Old secrets are frozen at the rotation's causal past for 7 days. A kicked identity pulls no new records after the rotation (QA, two networks).
- **Admin leave rotation:** with the owner away, an admin rotates for a leave after 24 h plus up to 6 h of jitter, and not if a newer rotation already dropped the leaver.
- `WRITE_SECRET_ROTATION` is turned on only in the release that carries both the api and sync sides, with the TL's and SL's OK. T17-pre is already shipped, so older versions show "update needed", never a silent failure.
- The release notes say older versions stop syncing a server after a kick until they update. Whether that becomes a forced update is **OWNER Q3**.

### – R2, relaying for strangers (only if OWNER Q4 is yes)

- A reachable desktop core relays for non-members within a small separate budget, never for minors, under relay-only, on battery or metered, and with the disclosure updated to say so.
- Strangers learn no member list, server names or address records (R1c stays members-only). The SL reviews before any build.
- **If the answer is no:** it leaves the plan, and the release notes keep "member relays serve members of your servers only".

## Owner questions

Each has a recommendation. A one-word answer is enough.

| # | Question | Recommendation | Default until answered |
| --- | --- | --- | --- |
| **OWNER Q1** | **Invite links: up to 3 or up to 5 relay hints?** More hints help when relays are flaky, but the link gets longer (about 100–150 characters for 3, up to about 250 for 5), and more members' home IPs are in a link that may be shared publicly. | **3.** With the 7-day expiry and our relays as the fallback, 3 is enough, and it exposes fewer people. | 3 |
| **OWNER Q2** | **The relay health counter: what do plain members see?** (a) nothing, or (b) the colour only, with no count. Owners and admins see the count and colour either way. The SL approved both. | **(b) colour only.** Members learn if the server is healthy, and it gives away nothing about who relays. | (a) nothing |
| **OWNER Q3** | **K2: should the next release be a required update?** It would force everyone onto the version with B7-k (moderators on older versions keep re-keying 18+ channels to everyone) and T17's rotation (older versions stop syncing after a kick). 0.6.0 carries the required-update mechanism, so 0.7.0 can be the first release to require an update. People on older versions can still read, but can't send until they update. | **Yes, before the open alpha.** Make 0.7.0 required if T17 writing turns on in it; otherwise the first release that does turn it on. | Not required |
| **OWNER Q4** | **R2: should members' apps relay for strangers?** That means non-members, within a small separate budget. It spreads the network further without our servers, but strangers would see the IPs of the members who relay for them. | **No for now.** Revisit after the alpha, with NC-1 data on how many servers have no reachable member. | No (not built) |
| **OWNER Q5** | **MVS_ABUSE_ADDRESS: which address, stored how?** It's baked into every installer and shown in About, so it becomes public. It shouldn't expose the private domain. Releases fail while it's empty (#582). | **A dedicated public mailbox, stored as a repo secret** (a repo variable shows in the public Actions logs). | Unset: About shows only the 105 line |
| **OWNER Q6** | **The testers' host: where do the closed-alpha relay and seeder run?** On the owner's home server as today, or on a hosted machine. M3 needs them up for the whole alpha. This week's Docker outages took both relays down for hours. (Manager: correct this framing if you meant something else.) | **A small hosted machine for the alpha period**, with the home server as the second relay. Member relays (R1/R1b) reduce the load, but testers still need our relays for the first peer. | The home server |
| **OWNER Q7** | **The alpha go: may we start the closed alpha?** If yes, on which release, and with how many testers in wave 1? It also needs the open items before it: code signing (K5, unsigned with instructions?), the legal text for About (B24b), the G-48 reason 6 process, and Q5. | **Go on 0.7.0 with wave 1 of 5–10 testers, unsigned with instructions,** once 1 and 3 are met and Q5 is set. | No go |
| **OWNER Q8** | **Relay addresses in the build: should 0.7.0 builds carry the full relay list and a bootstrap address?** Today every release ships with `MVS_RELAY_ADDR` only. The app doesn't know relay-2, and there's no bootstrap TCP address for hole punching (DCUtR), as the 0.6.0 release smoke found. Whatever goes in is baked into the public installers and becomes public, so it ties into Q5 and Q6. | **Yes, with public hostnames that aren't the private domain, stored as repo secrets.** | `MVS_RELAY_ADDR` only, as today |

## Out of 0.7.0

- Removing our relays: it needs field data first (NC-1), and it's an owner decision later.
- A seed list for bootstrap: an earlier owner question, still open, not needed for 0.7.0.
- The draft store (G-DR1) and the other P2 items stay in the backlog.
