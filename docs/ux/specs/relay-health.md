# Relay health in the chat header (0.6.x / 0.7)

**Status:** ready for dev-ui once the core data exists (dev-sync). **Source:** PO criteria in `docs/reviews/po-0.6.0-scope.md` ("relay health", #638), with the SL and UX reviews there. **Depends on:** R1 (#565). R1b raises the count but isn't required; neither R1c nor the relay table (R3) is needed (TL). **Screenshots:** 610–619.

**Open owner question: who sees it.** The default, per SL condition 1, is **owners and admins only**. The open question is whether other members see **nothing** or **the state only** (colour, icon and word, never the count). §3 specifies the members' view so it's ready either way. **The decision lives in the core, not in a UI flag** (SL, TL): under the default ("nothing"), the core returns `null` to anyone below admin, so the UI shows no chip. If the owner picks "state only", the core returns `{ countBucket: null, colour, measuring }` to members, and the UI renders the §3 chip. Either way, the UI renders whatever it's sent.

## 1. What it shows

A small chip that tells staff how well this server works through its members' computers, without the MVS relay.

- **The count:** this server's members who can relay right now (TL definition): a member whose relay offer this computer received through members-only sync, seen within the last 10-minute bucket (not anywhere in the 24 h history). A member offers only once R1 has proven it reachable, so members behind CGNAT never count. The count is per server: offering peers mapped to this server's members. It's capped at **6+**.
- **Uptime** (for the 95% rule) means presence, not connection time, **over the time this computer actually observed** (PO, 2026-12-02). It's the relay's present buckets ÷ this computer's *observed* buckets in the last 24 h. A bucket is **observed** when this computer received at least one verified sync answer for this server in it. Buckets when this computer was off, asleep or offline count for nothing, so a relay isn't blamed for the admin's own laptop sleeping or losing its network. A relay is **present** in an observed bucket when its offer was current in it. It's observed passively from sync answers already flowing, kept on this device only, and never synced, backed up or put in diagnostics.
- **The presence history** holds only one bit per relay per 10-minute bucket, plus **one "observed" bit per server per bucket** (it says only that this computer was syncing; nothing about any member), for the last 24 h; older bits are dropped. The 24 h retention is unchanged. **SL conditions for the observed bit:** it's a bucket index only, with no clock times; it's never synced, backed up, logged or put in diagnostics; and it's deleted together with the presence log. A relay's present buckets are counted **only within observed buckets**, so uptime can never go over 100%. It's deleted when this computer leaves the server, signs out, or purges its data. It's collected only where the person can see the result: for staff, or for members once the owner picks "state only". Under the default, a member's computer keeps no presence history at all.
- **The state:** the core sends the colour and the measuring flag. The UI only maps them to one of four states, as below; it never computes thresholds.

| State | When | Icon (shape differs per state) | Colour token |
| --- | --- | --- | --- |
| good | at least 6 relays at ≥95% uptime over the buckets this computer observed in the last 24 h | filled circle with a check | `--success` |
| fair | anything that's neither good nor low | triangle with "!" | `--warning-text` on `--warning-bg` |
| low | 0–2 relays; not held back by measuring | octagon with "×" | `--danger` on `--danger-soft` |
| measuring | `measuring` is true and the colour isn't low (the core never sends good while measuring) | open circle, dashed outline | `--text-muted` |

- **Measuring** means this computer observed fewer than **36 buckets (6 h) in the last 24 h**. The data persists across restarts (locally), so a restart doesn't reset it. A laptop used a few hours a day reaches a colour once it has run about 6 hours in the last day; it doesn't have to run 24/7. **Measuring only blocks "good".** With 0–2 relays, the chip shows "low" on the next tick, without the measuring word. With 3+ relays and fewer than 36 observed buckets, it shows "measuring", never "good".
- **Where the count comes from (RR3):** the core computes it only from what it already holds: R1 confirmations and the signed relay offers it has received. Nothing new is asked of other members for this feature: no queries, pings or probes (SL).
- **The refresh is a fixed tick (SL):** the core recomputes the count and the state on a fixed 10-minute schedule (a wall-clock-aligned tick, or a per-server random phase). `relayHealth.changed` fires only on that tick, never because something changed, so a change can't be tied to the moment a member turned relaying on or came online. When the server is opened, the chip shows the last tick's snapshot at once, so it isn't blank for up to 10 minutes; opening a server never triggers a fresh computation. A visibility change (a role change, or R1 turned off) applies at once, but it only re-shows the last snapshot or removes the chip, so no fresher data comes through it (TL). "Low" isn't held back by measuring, but it still waits for the next tick. The chip doesn't animate when they change, and there's no toast or sound.
- **Data shape:** the UI gets only `{ countBucket, colour, measuring }` (SL), where `countBucket` is `0 | 1 | 2 | 3 | 4 | 5 | '6+'` (`null` below admin), and `colour` is `'good' | 'fair' | 'low'`, never `good` while `measuring`. The sanitizer is exact on these values. Under the default, anyone below admin gets `null` (no object at all); only if the owner picks "state only" do they get the object with `countBucket: null`. If the result is `null` (also an older core, or no R1), the chip isn't shown at all.

## 2. The staff chip (owners and admins)

**Where:** in the chat header (`.chat-header`), at the end side, right before the members button. It sits on the left in Hebrew and on the right in English. It's 28px tall, a pill like the other header buttons, and uses the same focus ring.

```
┌ chat header ───────────────────────────────────────────────────┐
│ # כללי   topic…                       [⚠ 4 ממסרים · חלקי] [👥] │  ≥ 40rem
│ # כללי                                              [⚠ 4] [👥] │  < 40rem
└────────────────────────────────────────────────────────────────┘
```

- **Contents:**
  - From 40rem up: the icon, the count text and the state word, as "⚠ ⁨4 ממסרים⁩ · חלקי".
  - Under 40rem: the icon and the bare number ("6+" at the cap).
  - At phone width (under 30rem): the icon only.
- **It isn't a button and opens nothing.** There's no per-relay surface anywhere (SL). It's a `<span tabindex="0">` with a tooltip, so keyboard users can reach the hint. The tooltip shows on hover and on focus, can be dismissed with Escape, and stays while hovered (WCAG 1.4.13).
- **Accessible name:** `relayHealth.label`. The icon is `aria-hidden`. The chip isn't a live region, because it changes at most every 10 minutes and announcing that would be noise.
- **Tooltip:** `relayHealth.hint`. While measuring, add `relayHealth.measuringHint` on a second line. When the state is low, add `relayHealth.lowHint` on a second line (staff only; members never see it).
- **Contrast:** the text and icon meet AA (4.5:1 for text, 3:1 for the icon, WCAG 1.4.11) on both themes. The state is never shown by colour alone (WCAG 1.4.1): each state has its own icon shape and word.
- **Reduced motion:** nothing animates anyway.

## 3. The members' chip (only if the owner picks "state only")

- It sits in the same place and has the same look, **with no number**: the icon and the state word from 40rem up, and the icon only below that.
- **Accessible name:** `relayHealth.labelState`. **Tooltip:** `relayHealth.hintMember`, plus `relayHealth.measuringHint` while measuring.
- It opens nothing, like the staff chip.
- If the owner picks "nothing", members see no chip and the header doesn't change.

## 4. Strings

| Key | Hebrew | English |
| --- | --- | --- |
| `relayHealth.count` | `{count, plural, =0 {אין ממסרים} one {ממסר אחד} two {שני ממסרים} other {# ממסרים}}` | `{count, plural, =0 {No relays} one {1 relay} other {# relays}}` |
| `relayHealth.countMax` | `⁦6+⁩ ממסרים` | `6+ relays` |
| `relayHealth.good` | `יציב` | `Steady` |
| `relayHealth.fair` | `חלקי` | `Partial` |
| `relayHealth.low` | `חלש` | `Weak` |
| `relayHealth.measuring` | `בודקים…` | `Checking…` |
| `relayHealth.label` | `ממסרים בשרת: ⁨{count}⁩, ⁨{state}⁩` | `Relays in this server: {count}, {state}` |
| `relayHealth.labelState` | `מצב הממסרים בשרת: ⁨{state}⁩` | `Relays in this server: {state}` |
| `relayHealth.hint` | `כמה מחברי השרת יכולים להעביר חיבורים כרגע. ככל שיש יותר, השרת עובד טוב יותר גם בלי הממסר של MVS.` | `How many members can relay connections right now. The more there are, the better the server works without the MVS relay.` |
| `relayHealth.hintMember` | `כמה טוב השרת עובד דרך המחשבים של חברי השרת, גם בלי הממסר של MVS.` | `How well this server works through members' computers, even without the MVS relay.` |
| `relayHealth.measuringHint` | `המחשב הזה עוד אוסף נתונים. זה לוקח בערך 6 שעות שבהן MVS פועלת.` | `This computer is still collecting data. This takes about 6 hours with MVS running.` |
| `relayHealth.lowHint` | `אפשר לבקש מחברי השרת להפעיל ממסר בהגדרות.` | `You can ask members to turn on relaying in Settings.` |

- `{count}` in `relayHealth.label` is the formatted `relayHealth.count` (or `relayHealth.countMax`), and `{state}` is one of the four state words.
- The bare number in the narrow chip is LTR in `<bdi dir="ltr">`.
- Never "שרת" for a member's computer (only the community is a server), and never a name, an IP or a time.

## 5. CoreApi

| Change | Notes |
| --- | --- |
| **Contract change:** `relayHealth(serverId) → { countBucket: 0–5 \| '6+' \| null, colour: 'good' \| 'fair' \| 'low', measuring: boolean } \| null`, plus a `relayHealth.changed` event with `{ serverId, health: { countBucket, colour, measuring } \| null }`, fired on the fixed 10-minute tick, on opening the server, and on a visibility change (§1). `health: null` removes that server's chip (a role change, or R1 turned off) | **Default:** `null` for anyone below admin, and no `relayHealth.changed` carrying data to them (only `health: null` when they lose the role); the core checks the role (SL). **If the owner picks "state only":** below admin gets `{ countBucket: null, colour, measuring }`. Built only from data the core already holds, with no new queries (RR3). No per-relay data, ever (SL). `null` also means it's not available (an older core, or no R1), so there's no chip. |

## 6. Screenshots (610–619)

| # | File | What it shows |
| --- | --- | --- |
| 610 | `610-relay-health-good-he.png` | The staff chip, he, light, wide: "6+ ממסרים · יציב" |
| 611 | `611-relay-health-fair-en-dark.png` | The staff chip, en, dark: "4 relays · Partial" |
| 612 | `612-relay-health-low-he.png` | The staff chip, he: "ממסר אחד · חלש" (red at once, even while measuring) |
| 613 | `613-relay-health-measuring-he.png` | Measuring with 5 relays: "5 ממסרים · בודקים…", with the tooltip open (hint plus the measuring line) |
| 614 | `614-relay-health-narrow-he.png` | Under 40rem: icon and number only; under 30rem: icon only (two frames) |
| 615 | `615-relay-health-member-he.png` | The members' chip (only if the owner picks "state only"): "חלקי", no number |

616–619 are reserved.

## 7. Acceptance

- Each of the four states shows its own icon shape and word, never colour alone. Both themes reach AA.
- The thresholds match the PO tests (2/3, 5/6, 94/95%). The UI only renders the state the core sends.
- Measuring never shows "good". With 0–2 relays it shows "low" on the next tick, without waiting for 6 h of observed data.
- **Observed-only uptime (tests):**
  - A relay present in every bucket this computer observed is at 100%, even if this computer was off for 16 of the last 24 h.
  - A relay missing from 2 of 36 observed buckets is at 94.4% and doesn't count toward "good"; missing 1 of 36 is 97.2% and counts.
  - 35 observed buckets shows "measuring" (or "low" with 0–2 relays); 36 allows a colour.
  - A bucket in which this computer got no verified sync answer (offline, asleep) is neither present nor absent for any relay.
- The chip opens nothing, and there's no list, name or time anywhere.
- A member below admin never sees a number. Under the default, the core returns `null` to them and sends them no `relayHealth.changed` with data, so they see no chip at all.
- The count and the state change only on the 10-minute tick, and building them sends nothing new to other members.
- If the core returns `null`, there's no chip and no gap left in the header.
