// Data shapes shared by the UI and the core. They mirror what the Rust core
// will send over IPC, so they are plain JSON: no classes, no Dates, no Maps.

export type Id = string;
/** Milliseconds since the Unix epoch. */
export type Timestamp = number;

/** ISO date `YYYY-MM-DD`. Stays on the device; servers only get an age claim. */
export type BirthDate = string;

export type Locale = 'he' | 'en';

export interface Identity {
  id: Id;
  /** Short code derived from the public identity, shown next to names. */
  shortCode: string;
  displayName: string;
  /** CSS colour for the generated avatar; real avatars come later. */
  avatarColor: string;
  avatarDataUrl?: string;
  /** #359: my chosen colour (#rrggbb), shown to others; falls back to avatarColor. */
  color?: string;
  bio?: string;
  country: string;
  birthDate: BirthDate;
  /**
   * B7 §9 (#306): a correction that raises my age, waiting its 30 days. Until
   * `effectiveAt` my current age stays. Absent otherwise; identity.changed
   * fires when it takes effect.
   */
  pendingBirthDate?: { date: BirthDate; effectiveAt: Timestamp };
  /** False until the person proved they wrote the 12 words down. */
  recoveryChecked: boolean;
}

export interface NewIdentityInput {
  locale: Locale;
  country: string;
  birthDate: BirthDate;
}

export interface ProfileInput {
  displayName: string;
  bio?: string;
  avatarDataUrl?: string;
  /** #359: a 48×48 WebP/PNG (≤ 2,560 bytes) that others see. Absent = unchanged, '' = removed. */
  avatarSmall?: string;
  /** #359: #rrggbb. Absent = unchanged, '' = cleared. */
  color?: string;
}

export type AgeRestriction = 'none' | '16+' | '18+';

/**
 * Relay health (#663): the bucketed count of member relays (`null` only in the
 * members' "state only" view), the state, and whether this computer is still
 * measuring (never `good` while measuring).
 */
export interface RelayHealth {
  countBucket: 0 | 1 | 2 | 3 | 4 | 5 | '6+' | null;
  colour: 'good' | 'fair' | 'low';
  measuring: boolean;
}

export interface ServerSummary {
  id: Id;
  name: string;
  /** Up to two letters drawn in the rail when there is no icon. */
  initials: string;
  color: string;
  ageRestriction: AgeRestriction;
  ownerId: Id;
  inviteLink: string;
  unread: boolean;
  mentions: number;
  /** Closed by its owner (#261): read-only until it is purged 30 days later. */
  closed?: boolean;
  /**
   * #589: a member wrote a record kind this version doesn't know, so they run a
   * newer MVS and this computer may miss what it adds. The UI asks to update.
   */
  updateNeeded?: boolean;
  /** G-51: the server's icon, a still PNG or WebP data URL (at most 128 px, 8 KiB). */
  iconDataUrl?: string;
  /** G-51: plain text, up to 5 lines; shown as is (never Markdown or links). */
  description?: string;
}

export interface Channel {
  id: Id;
  serverId: Id;
  name: string;
  /** Adults-only channel: needs 18+ even on a server without a limit. */
  adult: boolean;
  /** The server's first channel (#general): it can be renamed but not deleted. */
  isDefault: boolean;
  /**
   * G-14: one line of plain text (at most 256 code points), set by the owner or
   * an admin; absent when there is none. Visible to every member of the server
   * (plaintext in the control log), even when an 18+ channel isn't listed to me.
   */
  topic?: string;
  unread: boolean;
  mentions: number;
  /**
   * G-11 (#323): the shared order key (base-62, compared as a string). Only
   * informative: the order is the core's list order, never a re-sort by this.
   */
  position?: string;
  /**
   * G-21: the index of the first message I haven't read, from the core's read
   * marker (my own messages don't count). Absent when everything is read.
   */
  firstUnreadIndex?: number;
  /** G-21: how many messages from others I haven't read. */
  unreadCount?: number;
}

export type Presence = 'online' | 'offline';

/** How we reach an online member: directly (e.g. same network) or through the relay. */
export type Connection = 'direct' | 'relay';

export interface Member {
  id: Id;
  serverId: Id;
  displayName: string;
  shortCode: string;
  avatarColor: string;
  presence: Presence;
  /** Online members only (#196); `null` for me and for members who are offline. */
  connection?: Connection | null;
  isOwner: boolean;
  /** Blocked by me: their messages are collapsed on this device only. */
  blocked?: boolean;
  /**
   * G-52 (core #616): in an 18+ server, a member without an 18+ claim. Only in
   * the owner's and admins' member lists, so they can remove them; absent = nothing to show.
   */
  notAdult?: true;
  bio?: string;
  /** #359: the member's small picture (data:image/webp|png), from their profile post. */
  avatarDataUrl?: string;
  /** #359: the member's chosen colour (#rrggbb). */
  color?: string;
}

/** `keyring`: the OS keychain is missing or unusable (QA-20; core code `keyring-unavailable`). */
export type CoreDownDetail = 'missing' | 'start-failed' | 'crashed' | 'crash-loop' | 'keyring';

/** The desktop shell's view of the core process (T8-01). */
export interface CoreStatus {
  state: 'starting' | 'up' | 'down';
  detail?: CoreDownDetail;
  /** Our STUN server for voice (#222), from the shell's config; absent without one. */
  stunUrl?: string;
  /** G-81 B: calls over the P2P network are on in this build (off by default). */
  voiceP2p?: boolean;
}

/** Commands reject with this shape; `code` maps to a translated message. */
export interface CoreError {
  code:
    | 'invalid-words'
    | 'not-allowed'
    | 'not-found'
    | 'recovery-check-required'
    | 'auth-cancelled'
    | 'too-many-attempts'
    | 'name-taken'
    // From the real core (core/api) and the desktop shell (desktop/src/sidecar.js):
    | 'not-implemented'
    | 'bad-request'
    | 'internal'
    | 'timeout'
    | 'core-unavailable'
    | 'core-restarted'
    /** #304, desktop: the native "sign out without the words" dialog was declined. */
    | 'cancelled'
    | 'too-large'
    | 'keyring-unavailable'
    // Voice v1 (#223)
    | 'call-full'
    | 'relay-only'
    /** #294: my own identity is already in this room from another computer (clears ~30 s after it stops). */
    | 'in-call-elsewhere'
    /** Device link: too many approval attempts. */
    | 'rate-limited'
    /** Device link: the link is locked (too many tries, or another session holds it): someone else may be trying. */
    | 'locked-out'
    /** Voice rooms (0.4.3): this server already has 10 live rooms. */
    | 'room-cap'
    // In-app update (core/api CONFORMANCE "Updates")
    | 'offline'
    | 'invalid-update'
    | 'check-clock'
    | 'nothing-to-download'
    | 'nothing-staged'
    | 'disk-full'
    // Server lifecycle (#261): a member's MVS is too old for rename, leave or close; nothing was signed.
    | 'update-needed'
    /** G-48: I already reported this message or member in the last 30 days. */
    | 'already-reported'
    /** G-48: nobody can receive the report (the owner is reported and there are no admins). */
    | 'no-recipient'
    /** #594: the name, small picture and colour together don't fit one profile post; nothing was saved. */
    | 'profile-too-large'
    /** G-52 (core #590): 18+ chosen by an owner under 18. */
    | 'too-young'
    /** #577: a required update is pending; main refuses everything that writes or connects. */
    | 'update-required';
  /** With `core-unavailable` (desktop shell, T8-01): why the core is not answering. */
  detail?: CoreDownDetail;
  /** 1-based word positions that were not recognised (restore). */
  positions?: number[];
}

/** Result of checking the words of the current recovery challenge. */
export type RecoveryCheckResult = { ok: true } | { ok: false; wrong: number[] };

export function isCoreError(e: unknown): e is CoreError {
  return typeof e === 'object' && e !== null && 'code' in e;
}

/**
 * pending  – stored locally, nobody from the server is connected yet
 * sent     – handed to at least one connection
 * received – at least one other member confirmed it
 * failed   – could not be signed or stored; can be retried
 */
export type SendState = 'pending' | 'sent' | 'received' | 'failed';

export interface Message {
  id: Id;
  channelId: Id;
  /** Position in the merged channel view; stable because deletes are tombstones. */
  index: number;
  authorId: Id;
  body: string;
  createdAt: Timestamp;
  editedAt?: Timestamp;
  deleted?: boolean;
  replyTo?: { id: Id; index: number; authorId: Id; excerpt: string };
  /** Only set on messages written on this device. */
  sendState?: SendState;
  /**
   * TODO #21 / core #527: a message here that can't be opened. 'no-key': its
   * channel key isn't on this computer (it may open later, as message.updated);
   * 'untrusted': the sender can't be verified (no author). The body is empty,
   * and it takes no reactions, replies, edits or deletes.
   */
  unreadable?: 'no-key' | 'untrusted';
  mentionsMe?: boolean;
  /**
   * G-24 (#330): the users this message mentions who are members now, as
   * 64-hex ids. The body holds them as <@id> tokens; the UI shows names from the
   * member list, and a token whose id isn't here as a former member.
   */
  mentions?: string[];
  /**
   * G-26: at most 20 emoji (the most popular), listed in the order they first
   * appeared; absent when there are none. `mine`: I have it on.
   */
  reactions?: { emoji: string; count: number; mine: boolean }[];
  /** Set by the UI when the text was too long or had too many lines to show in full. */
  clipped?: boolean;
  /**
   * Only on the one message.updated that sends a message held for its channel
   * key (#288): the `pending-…` id of the held entry this message replaces.
   */
  replaces?: Id;
}

export interface MessageRange {
  channelId: Id;
  start: number;
  messages: Message[];
}

export type JoinStatus =
  | { phase: 'searching'; link: string }
  | { phase: 'nobody-online'; link: string }
  | { phase: 'joined'; link: string; serverId: Id }
  | { phase: 'invalid'; link: string }
  | { phase: 'age-blocked'; link: string; required: AgeRestriction }
  /** G-53 (core #503): this account was removed from the server and not let back. Final: no retries. */
  | { phase: 'removed'; link: string }
  /** #261: the server behind this invite was closed by its owner. Final. */
  | { phase: 'closed'; link: string };

export interface StorageUsage {
  usedBytes: number;
  limitBytes: number;
  messagesBytes: number;
  filesBytes: number;
}

export interface UpdateInfo {
  version: string;
  /** While in a voice call the update waits until the call ends. */
  waitingForCall: boolean;
  /**
   * 0.7.0: the staged version's signed release notes in the profile's
   * language, plain text. Show as text only, never as HTML. Null: none.
   */
  notes: string | null;
}

/**
 * Desktop shell (#577, #626): the required-update gate, on every change and on
 * every page load. `endedCall` stays true once the gate ended a call.
 */
export interface UpdateGate {
  required: boolean;
  version: string | null;
  active: boolean;
  phase: 'none' | 'gated';
  endedCall: boolean;
  /**
   * 0.7.0 (update-required spec §2/§6): the update download in 25 % steps
   * (0, 25, 50, 75, 100), null when none is running (not started, failed, or
   * staged: update.ready then says it is ready).
   */
  downloadPercent: number | null;
  /**
   * 0.7.0 (always-required-update.md §2, launch-update-check.md §4): why main
   * holds the app. 'checking': the launch check runs with sync held (up to 15 s);
   * 'unverified': no check has worked for over 7 days. A missing value is 'required'.
   */
  reason?: 'required' | 'checking' | 'unverified';
  /** With 'unverified': when a check last worked (ms); null otherwise. */
  lastVerifiedAt?: number | null;
}

export type UpdateChannel = 'stable' | 'beta';

export interface AppInfo {
  version: string;
  updateChannel: UpdateChannel;
  /** Relay-only (GAP-6r, #272): this device is reached only through the relay; calls are off. */
  relayOnly?: boolean;
  /** G-48 / B24: where to report abuse to the MVS team, from the build (the shell, #552); absent when unset. */
  abuseAddress?: string;
}

/** G-48 (core #515): why something is reported. 'sexual' and 'minor' are reasons 5 and 6. */
export type ReportReason =
  | 'spam'
  | 'harassment'
  | 'hate'
  | 'violence'
  | 'sexual'
  | 'minor'
  | 'self-harm'
  | 'illegal'
  | 'impersonation'
  | 'other';
export const REPORT_REASONS: readonly ReportReason[] = [
  'spam',
  'harassment',
  'hate',
  'violence',
  'sexual',
  'minor',
  'self-harm',
  'illegal',
  'impersonation',
  'other',
];
/** G-48: the reasons whose evidence is behind a click with a warning, never inline (PO 1). */
export const SENSITIVE_REASONS: ReadonlySet<ReportReason> = new Set(['sexual', 'minor']);

/** G-48: what is reported, as `reportContent` takes it. */
export type ReportTargetInput = { kind: 'message'; messageId: Id } | { kind: 'member'; userId: Id };
/** G-48: what was reported, as staff see it (the core adds a message's channel). */
export type ReportTarget = { kind: 'message'; messageId: Id; channelId: Id } | { kind: 'member'; userId: Id };

/** G-48: a report as the server's owner and admins see it. Never carries the evidence. */
export interface ReportSummary {
  id: Id;
  serverId: Id;
  reporterId: Id;
  target: ReportTarget;
  /** The reported member: the message's author for a message. */
  reportedId: Id;
  reason: ReportReason;
  /** The reporter's note, one line. */
  text?: string;
  /** The reporter's clock. */
  ts: Timestamp;
  receivedAt: Timestamp;
  /** My own triage, on this device only. */
  dismissed: boolean;
  /** False: the evidence didn't check out (`getReportEvidence` says bad-request). */
  evidenceValid: boolean;
  /** Reasons 5 and 6 for staff without an 18+ claim: the evidence is withheld. */
  evidenceWithheld: boolean;
}

/** G-48: the reported message as its author signed it. Shown as plain text only. */
export interface ReportEvidence {
  authorId: Id;
  channelId: Id;
  ts: Timestamp;
  /** Absent when I hold no key for it. */
  text?: string;
}

/** G-48: `reportContent`'s answer. */
export interface ReportReceipt {
  reportId: Id;
  /** How many staff it goes to. */
  recipients: number;
}

/**
 * G-47 (core `listBlocked`, dev-identity #502): someone I blocked, whether
 * or not we share a server. `name`: their name in a shared server, else the
 * one kept from when I blocked them; absent if none was ever known.
 */
export interface BlockedUser {
  userId: Id;
  /** UX-19 (core #525): the identity short code, as on Member, so nameless rows can be told apart. */
  shortCode?: string;
  name?: string;
}

/** G-53 (core `listRemovedMembers`): an account the owner removed, who can't rejoin until the owner undoes it. */
export interface RemovedMember {
  id: Id;
  shortCode: string;
  /** Its last display name; '' if it never posted one. */
  displayName: string;
  /** When it was removed (the kick's time). */
  removedAt: Timestamp;
}

/** An invite to a server (#214). `maxUses` 0 is unlimited; no `expiresAt` is never. */
export interface Invite {
  id: Id;
  createdBy: Id;
  expiresAt?: number;
  maxUses: number;
  uses: number;
  revoked: boolean;
}

export interface CreatedInvite {
  id: Id;
  link: string;
  expiresAt?: number;
  maxUses?: number;
}

/** Voice v1 (#223). `identity` is a member id (64 hex). */
export interface CallParticipant {
  identity: Id;
  muted: boolean;
  /** G-84b: hears no one (only with muted; never from cores before 0.6.0). */
  deafened?: boolean;
  /**
   * G-81 B (docs/design/g81-p2p-calls.md §2.3, dev-sync 2a): how my core
   * reaches this participant. Absent for me, and from cores before 2a: unknown.
   */
  path?: CallPath;
}

/** G-81 B: the core's connection to a call participant. */
export type CallPath = 'lan' | 'direct' | 'circuit' | 'member-circuit' | 'none';

/** My current call. After leaveCall, `participants` is empty. `full` = 5 in. */
export interface CallState {
  channelId: Id;
  participants: CallParticipant[];
  full: boolean;
  /** Relay-only is on (#272): with no participants, my call was ended for it. */
  relayOnly?: boolean;
  /** G-81 B: this call's id for media frames, 32 lower-case hex; fresh on every join. Absent from cores before 2a. */
  callId?: string;
}

/** Someone in a voice room. `userId` is a member id; `joinedAt` (ms) orders the hand-off. */
export interface VoiceRoomMember {
  userId: Id;
  muted: boolean;
  /** G-84b: a display hint, only with muted. */
  deafened?: boolean;
  joinedAt: number;
}

/**
 * A live voice room (voice rooms, 0.4.3: "Join to create"). Soft state: it lives
 * while someone is in it. `roomId` is what joinCall takes. The core computes
 * `masterId` (the room's host); the UI never derives it. No `name` = the
 * default "{master}'s room".
 */
export interface VoiceRoom {
  serverId: Id;
  roomId: Id;
  creatorId: Id;
  createdAt: number;
  name?: string;
  /** 2–5 (the mesh maximum). */
  limit: number;
  masterId: Id;
  members: VoiceRoomMember[];
  /** Relay-only is on here (#272): joining and creating are off before trying. */
  relayOnly?: boolean;
}

/** Member relays, slice 1 (design #368): relaying for my servers' members. */
export type MemberRelaySetting = 'auto' | 'on' | 'off';
/** Why it is off whatever the setting (first match). */
/**
 * Why relaying is off. 'minor', 'relay-only' and 'global-off' turn the switch off;
 * 'metered' and 'on-battery' (core #640) only pause it (UX #574, relay-in-app.md §2).
 */
export type MemberRelayReason = 'global-off' | 'minor' | 'relay-only' | 'metered' | 'on-battery';
/**
 * R1b: what the router did. Never an address (PM11). "on" carries the external port;
 * refused/unavailable may carry this computer's TCP listen port, to forward by hand (#657).
 */
export type PortMapState =
  | { kind: 'off' }
  | { kind: 'asking' }
  | { kind: 'on'; port: number }
  | { kind: 'refused'; port?: number }
  | { kind: 'not-possible' }
  | { kind: 'unavailable'; port?: number };

/** R1b: the person's choice (off by default, never turned on by the core), the state, and the one-time ask. */
export interface PortMap {
  on: boolean;
  state: PortMapState;
  ask: boolean;
}

export interface MemberRelay {
  setting: MemberRelaySetting;
  /** Relaying now. */
  effective: boolean;
  reason?: MemberRelayReason;
  /** `auto` would turn it on: I'm an owner or admin in a server I'm in. */
  role: boolean;
  /** The one-time disclosure was acknowledged. */
  disclosureSeen: boolean;
  /** The daily byte cap in MB: 256–51200, default 2048. */
  dailyCapMb: number;
  /** R1: a member's dial-back proved this computer reachable (false while not effective, or from an older core). */
  reachable: boolean;
  /** R1b (UX relay-in-app §3, PM1–PM11): the router port mapping. Absent from an older core. */
  portMap?: PortMap;
}

/** Device link (device-link-slice.md), new device: what to show to the signed-in device. */
export interface DeviceLinkOffer {
  /** The QR payload (no secret). */
  qr: string;
  /** 10 base32 characters, for typing. */
  code: string;
  expiresAt: number;
}

export type DeviceLinkState = {
  state: 'waiting' | 'confirm' | 'done' | 'expired' | 'failed';
  /** 6 digits, from "confirm" on. */
  sas?: string;
  reason?: 'cancelled' | 'timeout' | 'refused' | 'network' | 'keyring' | 'restore';
};

/** account.deviceAdded: a device was added to my account (dev-identity's #393 name). No `label` = unknown (always, for now). */
export interface DeviceAdded {
  at: number;
  label?: string;
}

/** Device link, signed-in device: the digits to compare. */
export interface DeviceApproval {
  sas: string;
  expiresAt: number;
}

/** G-29: who is typing in a channel now (ephemeral; at most 5). */
export interface TypingState {
  channelId: Id;
  userIds: Id[];
}

/** Settings the core keeps on this device. */
export interface CoreSettings {
  /** G-29: "Show others when I'm typing" (default on). Off: nothing is sent; others are still shown. */
  typingIndicator: boolean;
}

/**
 * G-91: my servers coming back after a restore or a device link (#457).
 * `found`: live servers the backup lists (0 until found); `waiting`: of those, not back yet.
 */
export interface ServerRestore {
  state: 'none' | 'searching' | 'waiting' | 'done';
  found: number;
  waiting: number;
}

/** WebRTC signalling between call members; for the voice engine (ui/src/voice). */
export interface CallSignal {
  from: Id;
  kind: 'offer' | 'answer' | 'ice';
  payload: string;
  fingerprintVerified: boolean;
}
