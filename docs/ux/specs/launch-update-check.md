# Launch update check, "Can't check for updates", and the opened feature gates

- **Owner:** dev-ui (the banner states, the disabled reasons, the removed dialogs), with voice-shell for main's gate reasons. **Screenshots:** 630–636, 638–639 (637 is G-53r, #738).
- **Follows the design note** `docs/design/always-required-update.md` (#700, TL; SL review pending). Every release is required, and the core checks for updates at launch, with sync held, before it syncs.
- **Builds on** [update-required.md](update-required.md): the same banner, the same read-only allow-list (its §3), the same lock-screen order (its §5). This spec only adds two banner states and removes copy.

## 1. Launch: "Checking for updates…" (core reason `checking`)

The core starts with sync held while the check runs (at most 15 s, `LAUNCH_CHECK_TIMEOUT`). Most checks finish in well under 2 s, so **nothing is shown for the first 2 s**: no banner and no flash.

**If the check takes longer than 2 s**, a slim bar appears in the banner's place:

```
 ┌───────────────────────────────────────────────────────────────────────┐
 │ ◌  בודקים אם יש עדכון ל-MVS…                                          │
 └───────────────────────────────────────────────────────────────────────┘
```

- `update.checking`: "בודקים אם יש עדכון ל-MVS…" / "Checking for updates…".
- **Look:** neutral, not the warning colours: `--bg-sidebar` with `--text-muted`, one line, no buttons. The icon is a small spinner; with reduced motion it's a static circle.
- `role="status"`, announced once when it appears. Focus doesn't move.
- **While checking,** the app shows its content as usual. The composer **can be typed in**, but sending and every other action that signs or connects is disabled (the update-required §3 list), with the reason `update.checking.disabled`: "אפשר לעשות את זה אחרי בדיקת העדכונים." / "You can do this once the update check is done." A draft typed now stays and can be sent once the check ends.
- **The outcome:**
  - **Up to date:** the bar goes away and everything is enabled. No toast.
  - **Required:** the bar becomes the update-required banner (update-required.md §1–2).
  - **Failed, within the 7-day grace:** the bar goes away and the app works normally. Nothing is shown: the core retries every 15 minutes in the background, and a later "required" result applies the gate as usual.
  - **Failed, past the grace:** the "Can't check for updates" state (§2).
- **App lock (G-78):** the lock screen comes first, as for update-required. The check runs behind it, and the bar shows after unlock only if it's still running.

## 2. "Can't check for updates" (core reason `unverified`)

Shown when no update check has succeeded for more than 7 days (or the clock went back). It uses the update-required banner's layout and warning colours, because it blocks the same things, but it never says an update exists.

```
 ┌───────────────────────────────────────────────────────────────────────┐
 │ ⚠  אי אפשר לבדוק עדכונים                       [לנסות שוב] [יציאה]    │
 │    כבר יותר משבוע MVS לא מצליחה לבדוק אם יש גרסה חדשה. עד שהבדיקה     │
 │    תצליח אפשר לקרוא את מה שבמחשב הזה, אבל לא לשלוח או להתחבר.         │
 │    כדאי לבדוק את החיבור לאינטרנט, או לנסות מרשת אחרת.                 │
 │    ▸ פרטים   הורדה ידנית                                              │
 └───────────────────────────────────────────────────────────────────────┘
```

| Key | Hebrew | English |
| --- | --- | --- |
| `update.unverified.title` | `אי אפשר לבדוק עדכונים` | `Can't check for updates` |
| `update.unverified.body` | `כבר יותר משבוע MVS לא מצליחה לבדוק אם יש גרסה חדשה. עד שהבדיקה תצליח אפשר לקרוא את מה שבמחשב הזה, אבל לא לשלוח או להתחבר.` | `MVS hasn't been able to check for a new version for over a week. Until it can, you can read what's on this computer, but not send or connect.` |
| `update.unverified.hint` | `כדאי לבדוק את החיבור לאינטרנט, או לנסות מרשת אחרת.` | `Check your internet connection, or try another network.` |
| `update.unverified.checking` | `בודקים…` | `Checking…` |
| `update.unverified.failed` | `הבדיקה לא הצליחה. אפשר לנסות שוב.` | `The check didn't work. Try again.` |
| `update.unverified.lastCheck` | `בדיקה אחרונה שהצליחה: ⁨{date}⁩` | `Last successful check: {date}` |
| `update.unverified.disabled` | `צריך שהבדיקה לעדכונים תצליח כדי לעשות את זה.` | `MVS needs to check for updates before you can do this.` |
| `update.unverified.cleared` | `הבדיקה לעדכונים הצליחה. אפשר להמשיך כרגיל.` | `The update check worked. You can carry on as usual.` |

- **Buttons:** "לנסות שוב" / "Try again" (`update.required.retry`, the primary button) and "יציאה" / "Quit" (`update.required.quit`).
  - **Try again** runs one check. While it runs (at most 15 s) the button is disabled and the hint line reads `update.unverified.checking`. If it fails, the hint line reads `update.unverified.failed` (`role="status"`), and the button is enabled again.
- **Links:** "פרטים" / "Details" expands `update.unverified.lastCheck`, with the date in the app's date format (`{date}` isolated; never a time zone or a URL). "הורדה ידנית" / "Download manually" is the same releases-page link as update-required §1 (another network may reach it).
- **When the clock went back** (`now` earlier than the last check), the core reports `check-clock`, and the banner shows update-required's existing check-clock line instead of the hint.
- **What works and what's blocked:** exactly the update-required §3 list. Reading, scrolling, search, copying, local settings, the app lock, diagnostics and export work. Sending, editing, deleting, reactions, join and leave, creating, invites, calls and signing settings are disabled, each with `update.unverified.disabled` on hover and focus. The composer shows that text as its placeholder and can't be typed in (as in update-required).
- **When a check succeeds** (Try again, or the 15-minute background retry):
  - **nothing newer:** the banner goes away, controls are enabled, and a toast says `update.unverified.cleared` (`role="status"`, 5 s);
  - **an update is required:** the banner switches to update-required in place, with no toast.
- **Calls:** the state is entered only at launch, so no call is running. If the core ever enters it mid-session, it follows update-required §4 (the call ends at once), with the toast text `update.unverified.callEnded`: "השיחה הסתיימה כי MVS לא מצליחה לבדוק עדכונים. אפשר להצטרף שוב אחרי שהבדיקה תצליח." / "Your call ended because MVS can't check for updates. You can rejoin once the check works." (TL to confirm whether mid-session entry can happen at all.)

## 3. Feature gates that stop blocking (0.7.0)

The design note opens four compatibility gates in 0.7.0: **channel topic**, **emoji reactions**, **server rename / close / admin leave**, and **server icon and description**. Writes simply work; nobody is told that other members need to update.

| Today's copy | What changes |
| --- | --- |
| `channel.topic.updateNeeded` "חלק מהחברים בשרת צריכים לעדכן את MVS לפני שאפשר להגדיר נושא." | **Removed.** The topic dialog saves. If the core ever still returns `update-needed` here, show `error.generic`. |
| `reactions.updateNeeded` "חלק מהחברים בשרת צריכים לעדכן את MVS לפני שאפשר להוסיף אמוג'י." | **Removed.** Same fallback. |
| `server.updateNeeded` + `.who` + `.remedy` / `.remedyMember` (the dialog in rename, close, admin leave, icon and description) | **No longer shown for those four.** The dialog and its strings **stay** for the two safety gates that remain until readers enforce them: the server age limit (G-52) and adult keys (B7-k). Their wording is unchanged. |
| `server.syncUpdateNeeded` "…צריך לעדכן את MVS כדי להמשיך לקבל ולשלוח הודעות בשרת הזה." (this computer is behind) | **Unchanged.** It's the lagging side of the same rule, and it's the T17 prerequisite. |

- No replacement text is added. A member whose app is behind sees `server.syncUpdateNeeded` on their own device until they update; the person who wrote sees nothing.
- `getUpdateNeeded` stays in the core for owners' information, but no UI shows it as a blocker.

## 4. CoreApi

| Change | Notes |
| --- | --- |
| **Contract change:** `update.gate` gains `reason: 'required' \| 'checking' \| 'unverified'` and `lastVerifiedAt: number \| null` (ms, only for `unverified`) | dev-updater and voice-shell define the exact shape; the UI needs the reason and the date. `checking` with `active: true` is the held start (§1). |
| `checkUpdate()` (existing, the update-required "Try again") | Also used by "Try again" in §2. Resolves when the check ends. |
| `update-needed` no longer returned for topic, reactions, lifecycle and server meta | dev-identity. The UI's fallback is `error.generic`. |

## 5. Screenshots (630–636, 638–639)

| # | File | What it shows |
| --- | --- | --- |
| 630 | `630-launch-checking-he.png` | The slim "בודקים אם יש עדכון ל-MVS…" bar, composer typeable, send disabled |
| 631 | `631-launch-checking-en-dark.png` | The same, en, dark |
| 632 | `632-unverified-he.png` | "אי אפשר לבדוק עדכונים" banner, read-only, "פרטים" open with the last check date |
| 633 | `633-unverified-retrying-en-dark.png` | "Try again" pressed: the button disabled, "Checking…" |
| 634 | `634-unverified-failed-he.png` | After a failed retry: "הבדיקה לא הצליחה. אפשר לנסות שוב." |
| 635 | `635-unverified-cleared-he.png` | The toast after a successful check, the banner gone |
| 636 | `636-topic-no-gate-he.png` | The topic dialog saving with a member on an older version (no "need to update" text) |

638–639 are reserved. 637 is taken by G-53r (#738).

## 6. Acceptance criteria

1. A launch check under 2 s shows nothing. Over 2 s, the neutral bar shows until the outcome, then goes away (or becomes the required or unverified banner).
2. While checking, a draft can be typed and is kept; sending and signing actions are disabled with `update.checking.disabled`.
3. A failed check within the grace shows nothing and the app works normally.
4. Past the grace, the unverified banner shows: read-only per update-required §3, the reason `update.unverified.disabled` on each disabled control, Try again with its checking and failed lines, Quit, Details with the last check date, and Download manually.
5. A successful check clears it with the toast, or switches it to update-required with no toast.
6. The topic, reactions, rename / close / admin leave, and icon / description flows never show a "members need to update" message. The age-limit and adult-keys dialogs still do.
7. All new strings are gender-neutral, `{date}` is isolated, and no URL or error code appears on screen.
