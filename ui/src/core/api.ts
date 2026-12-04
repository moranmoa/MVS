// The contract between the UI and the core. Today `mock.ts` implements it in
// the page; later a thin adapter will forward the same commands over Tauri
// `invoke` (or Electron IPC) and turn core notifications into these events.
// Rules that keep that swap painless:
//   - every command is async and takes/returns plain JSON (see types.ts);
//   - the UI never mutates what it receives; changes come back as events;
//   - large lists (messages) are read in ranges, never all at once.

import type {
  AppInfo,
  Channel,
  CreatedInvite,
  Id,
  Identity,
  Invite,
  RemovedMember,
  BlockedUser,
  ReportEvidence,
  ReportReason,
  ReportReceipt,
  ReportSummary,
  ReportTargetInput,
  JoinStatus,
  Member,
  Message,
  MessageRange,
  NewIdentityInput,
  ProfileInput,
  RecoveryCheckResult,
  AgeRestriction,
  ServerSummary,
  StorageUsage,
  UpdateChannel,
  UpdateGate,
  UpdateInfo,
  CoreStatus,
  CallState,
  CallSignal,
  VoiceRoom,
  CoreSettings,
  TypingState,
  ServerRestore,
  DeviceApproval,
  DeviceLinkOffer,
  DeviceLinkState,
  DeviceAdded,
  MemberRelay,
  MemberRelaySetting,
  RelayHealth,
} from './types';

export interface CoreCommands {
  // Identity
  getIdentity(): Promise<Identity | null>;
  /** Emits `identity.progress` while the account is prepared. */
  createIdentity(input: NewIdentityInput): Promise<{ identity: Identity; words: string[] }>;
  /**
   * The current word check: 3 positions (1-based) the core picked. Calling it
   * again returns the same challenge until it is passed or burned. After 5
   * failed checks it rejects with `too-many-attempts` until
   * `getRecoveryWords()` succeeds again (B19 spec §6).
   */
  getRecoveryChallenge(): Promise<{ positions: number[] }>;
  /**
   * Answers for exactly the current challenge's positions (otherwise rejects
   * with `not-allowed`). Returns the wrong positions; on success the account
   * is marked checked. The 5th failed check burns the challenge and itself
   * rejects with `too-many-attempts`, as does every check after it.
   */
  checkRecoveryWords(answers: Record<number, string>): Promise<RecoveryCheckResult>;
  /**
   * The words again (onboarding resume, "show the words again"). The real core
   * asks for OS authentication first and may reject with `auth-cancelled`.
   * Success also lifts a burned challenge.
   */
  getRecoveryWords(): Promise<string[]>;
  /**
   * The account from its 12 words. `input` (#290) carries what the restore asks
   * again, as for a new account (spec: age, restore asks again): language, country,
   * birth date. The words alone still work.
   */
  restoreIdentity(words: string[], input?: NewIdentityInput): Promise<Identity>;
  updateProfile(input: ProfileInput): Promise<Identity>;
  /**
   * #304: removes this identity from this computer (the account stays on the
   * network). Proof: this identity's 12 words, or `withoutWords` to accept
   * losing it. Rejects invalid-words (with positions), not-allowed (another
   * account's words), keyring-unavailable (nothing changed), bad-request,
   * not-found. On desktop, withoutWords first asks in a native dialog; declining
   * gives cancelled. On ok the core exits and the shell restarts it, and the
   * shell clears the page's storage and its log.
   */
  signOut(words?: string[], withoutWords?: boolean): Promise<null>;

  // Servers and channels
  listServers(): Promise<ServerSummary[]>;
  listChannels(serverId: Id): Promise<Channel[]>;
  /** Owner only (B11c). The core normalises the name; rejects `name-taken` or `bad-request`. */
  createChannel(serverId: Id, input: { name: string; adult: boolean }): Promise<Channel>;
  /** Owner only. Same name rules as createChannel. */
  updateChannel(channelId: Id, input: { name?: string; adult?: boolean }): Promise<Channel>;
  /**
   * G-14: set, change or clear (empty) a channel's topic; returns the channel.
   * Errors: bad-request (over 256 code points / 1024 bytes, a line break, controls),
   * not-allowed (not the owner or an admin), not-found, update-needed (cap gate).
   */
  setChannelTopic(channelId: Id, topic: string): Promise<Channel>;
  /**
   * G-11 (#323), owner or admin: puts the channel right before `before`, right
   * after `after`, or last. Returns the server's channels in the new order.
   * Rejects not-allowed, not-found, bad-request.
   */
  moveChannel(serverId: Id, channelId: Id, before?: Id, after?: Id): Promise<Channel[]>;
  /** Owner only; `not-allowed` for the default channel. */
  deleteChannel(channelId: Id): Promise<void>;
  listMembers(serverId: Id): Promise<Member[]>;
  createServer(input: { name: string; ageRestriction: AgeRestriction }): Promise<ServerSummary>;
  /** Progress arrives as `join.status` events; resolves with the first status. */
  joinServer(link: string): Promise<JoinStatus>;
  cancelJoin(link: string): Promise<void>;
  /**
   * Server lifecycle (#261). Rename and close answer `update-needed` while a
   * member's MVS is too old (`getUpdateNeeded` says who), and sign nothing then. Rename: owner or admin; the name is
   * trimmed, 1–100 characters, no bidi or control characters (`bad-request`).
   */
  renameServer(serverId: Id, name: string): Promise<ServerSummary>;
  /**
   * G-52 (core design #590): the owner changes the server's age limit and
   * the core re-keys the channels at once. Returns the updated summary; then
   * server.updated. The current value is a no-op. Errors: not-allowed (not
   * the owner), too-young (18+ from an owner under 18), update-needed
   * (nothing changes), not-found, bad-request.
   */
  setAgeRestriction(serverId: Id, ageRestriction: AgeRestriction): Promise<ServerSummary>;
  /**
   * G-52: how many current members (not me) would lose access at this limit:
   * those without an 18+ claim; 0 for 'none' and '16+'. No names. Owner and
   * admins only (not-allowed otherwise). Asked when the raise dialog opens.
   */
  countAgeAffected(serverId: Id, ageRestriction: AgeRestriction): Promise<{ count: number }>;
  /**
   * Relay health (#663): the last 10-minute tick's snapshot for owners and
   * admins; `null` for anyone below admin, with no relay data (no R1, an older
   * core) or before the first tick. Changes arrive as `relayHealth.changed`.
   */
  relayHealth(serverId: Id): Promise<RelayHealth | null>;
  /**
   * G-51: set (a PNG/WebP data URL, at most 128 px and 8 KiB) or clear (null) the
   * icon. Errors: bad-request, not-allowed (owner or admin only), not-found,
   * rate-limited (once per 10 minutes from this device; clearing is never
   * limited), update-needed (a member lacks server-meta-v1).
   */
  setServerIcon(serverId: Id, dataUrl: string | null): Promise<ServerSummary>;
  /** G-51: set or clear (empty) the description: up to 500 code points and 5 lines. Same errors, no rate limit. */
  setServerDescription(serverId: Id, description: string): Promise<ServerSummary>;
  /** Any member but the owner; never `update-needed`. Then `server.removed { reason: 'left' }`. */
  leaveServer(serverId: Id): Promise<void>;
  /** Owner only, for good. Then `server.closed`; 30 days later `server.removed { reason: 'closed' }`. */
  closeServer(serverId: Id): Promise<void>;
  /**
   * Who blocks a gate: members whose MVS is too old. No cap: rename and close;
   * `'reactions-v1'`: reactions (G-26). Any other cap is `bad-request`. Empty
   * when the gate is open.
   */
  getUpdateNeeded(serverId: Id, cap?: 'reactions-v1' | 'server-meta-v1'): Promise<Id[]>;
  /**
   * Invites (#214), moderator and up (`not-allowed` below). `expiresMs` is the last
   * moment a join is accepted (ms since epoch; absent = never, `bad-request` if
   * not in the future); `maxUses` absent or 0 = unlimited. Fires `server.updated`.
   */
  createInvite(serverId: Id, input?: { expiresMs?: number; maxUses?: number }): Promise<CreatedInvite>;
  /**
   * GAP-29 RA-5 (re-admission, core #750/#754): a single-use invite only the key
   * `userId` can join through (anyone else gets `invalid`). `expiresMs`
   * defaults to 24 h from now, at most 72 h (`bad-request` beyond, in the past,
   * or for a `userId` that isn't a key). Never the server's own link. Fires
   * `server.updated`. The link is a bearer credential: shown and copied, never logged (RA-11).
   */
  createPersonalInvite(serverId: Id, userId: Id, input?: { expiresMs?: number }): Promise<CreatedInvite>;
  /** Oldest first, revoked ones included. */
  listInvites(serverId: Id): Promise<Invite[]>;
  /** The invite's author or someone ranked above; `not-found` if unknown or already revoked. Fires `server.updated`. */
  revokeInvite(serverId: Id, inviteId: Id): Promise<void>;

  // Messages
  getMessageCount(channelId: Id): Promise<number>;
  getMessages(channelId: Id, start: number, end: number): Promise<MessageRange>;
  sendMessage(channelId: Id, body: string, replyToId?: Id): Promise<Message>;
  editMessage(messageId: Id, body: string): Promise<void>;
  deleteMessage(messageId: Id): Promise<void>;
  /**
   * G-26: turns my `emoji` on or off under a message; then `message.updated`.
   * Nothing changes when it's already so. Errors: `bad-request` (not an emoji
   * `normalizeEmoji` accepts, or my 11th on this message), `not-found` (or
   * deleted), `not-allowed`, `update-needed` (`getUpdateNeeded(serverId,
   * 'reactions-v1')` says who), `rate-limited` (30 a minute per channel).
   */
  react(messageId: Id, emoji: string, on: boolean): Promise<void>;
  retryMessage(messageId: Id): Promise<void>;
  /**
   * #288: drops a held or failed `pending-…` message and wipes its text. No
   * event: the caller removes it. `not-found` for any other id. "Send again" is
   * this plus a new sendMessage.
   */
  discardMessage(messageId: Id): Promise<null>;
  markRead(channelId: Id): Promise<void>;

  // Safety
  /** A toggle; prefer setBlocked. Fires members.changed and blocks.changed. */
  blockUser(userId: Id): Promise<void>;
  /** G-47: everyone I blocked, ordered by userId, including people who share no server with me. */
  listBlocked(): Promise<BlockedUser[]>;
  /**
   * G-47: blocks or unblocks. Idempotent: no change fires nothing; otherwise
   * blocks.changed (and members.changed). `bad-request` for my own id.
   */
  setBlocked(userId: Id, blocked: boolean): Promise<null>;
  kickMember(serverId: Id, userId: Id): Promise<void>;
  /** G-53: owner only (`not-allowed` for anyone else): the accounts removed from the server, in no set order. */
  listRemovedMembers(serverId: Id): Promise<RemovedMember[]>;
  /**
   * G-53: owner only. Lets a removed account join again through an invite
   * (it isn't made a member). `not-allowed` for anyone else or someone not removed.
   */
  undoKick(serverId: Id, userId: Id): Promise<void>;
  /**
   * G-48 (core #515): reports a message or member to the server's owner and
   * admins, signed by me. `text`: one line, up to 280 characters. Errors:
   * bad-request, not-found, not-allowed (myself, or not a member),
   * rate-limited, already-reported (30 days), no-recipient. Then report.status.
   */
  reportContent(serverId: Id, target: ReportTargetInput, reason: ReportReason, text?: string): Promise<ReportReceipt>;
  /** G-48: owner and admins only (not-allowed otherwise): the reports I hold, newest first. */
  listReports(serverId: Id): Promise<ReportSummary[]>;
  /** G-48: my own triage, on this device only. */
  dismissReport(reportId: Id): Promise<null>;
  /**
   * G-48: the reported message, on an explicit click only. not-allowed for
   * reasons 5 and 6 without an 18+ claim; bad-request when it doesn't check out.
   */
  getReportEvidence(reportId: Id): Promise<ReportEvidence>;
  // Device link (device-link-slice.md)
  /** New device: a one-time link (5 minutes); replaces an earlier one. Progress comes as deviceLink.state. */
  startDeviceLink(): Promise<DeviceLinkOffer>;
  cancelDeviceLink(): Promise<null>;
  /** New device, on "confirm": the digits match the other device (Security Lead: nothing is applied before true). false fails the link. */
  confirmDeviceLink(match: boolean): Promise<null>;
  /** The "new device added" notice was seen ("It was me"); the core stops showing it. */
  ackDeviceNotice(at: number): Promise<null>;
  /** Signed-in device: reach the new device by its QR payload or code. Rejects not-found (no such link, or expired), rate-limited. */
  beginDeviceApproval(qrOrCode: string): Promise<DeviceApproval>;
  /** The digits match (or not). Rejects not-found, bad-request (nothing in progress). */
  confirmDeviceApproval(approve: boolean): Promise<null>;
  // G-29 typing (g29-typing-design.md)
  /** true while typing (the core sends at most every 3 s), false on send or clear. Not sent with the setting off. */
  setTyping(channelId: Id, on: boolean): Promise<null>;
  getSettings(): Promise<CoreSettings>;
  setTypingIndicator(on: boolean): Promise<null>;
  /** G-91: how far my servers are from coming back after a restore. */
  getServerRestore(): Promise<ServerRestore>;
  /**
   * G-30: where a linked message is, from the local store only (no network).
   * The three ids must agree. Errors: not-found for everything I can't see
   * (not a member, a hidden or missing channel, a mismatch, not here, unreadable,
   * still sending), bad-request for an id that isn't 64 hex. The index is a
   * snapshot: check the id there.
   */
  locateMessage(serverId: Id, channelId: Id, messageId: Id): Promise<{ index: number }>;
  // Voice v1 (#223)
  /** Voice rooms (0.4.3): a server's live rooms, oldest first. Rejects not-found, not-allowed (not a member, kicked). */
  listVoiceRooms(serverId: Id): Promise<VoiceRoom[]>;
  /**
   * Opens a new room in a server with me as its host, leaving any call first.
   * Rejects room-cap (10 live rooms), relay-only, in-call-elsewhere, not-allowed.
   */
  createVoiceRoom(serverId: Id): Promise<CallState>;
  /** The room's host or the server owner: rename (`''` = default) or set the limit (2–5, not below the count); a left-out field stays. The change arrives in the next voice.rooms. Rejects not-allowed, not-found (gone, or the host unreachable for an owner), bad-request. */
  editVoiceRoom(roomId: Id, name?: string, limit?: number): Promise<null>;
  /**
   * Joins a live voice room (leaving any other call first); `channelId` is the room's
   * id. Rejects not-found (not live), not-allowed (a text channel), call-full (at its limit), relay-only, in-call-elsewhere (#294: I'm already in it from another computer), not-implemented.
   */
  joinCall(channelId: Id): Promise<CallState>;
  /** Idempotent. */
  leaveCall(): Promise<null>;
  /** `not-allowed` when not in a call. */
  setMuted(muted: boolean): Promise<null>;
  /** G-84b: tells the others in my call I hear no one (shown with mute). `not-allowed` outside a call. */
  setDeafened(deafened: boolean): Promise<null>;
  /** For the voice engine only (ui/src/voice). Payload at most 12 KiB. */
  sendSignal(to: Id, kind: CallSignal['kind'], payload: string): Promise<null>;
  /** G-81 B (#556): the participants I have a live LAN WebRTC connection with (at most 5); the core sends B to the rest. */
  setCallWebrtcPeers(identities: Id[]): Promise<null>;

  // App
  getStorageUsage(): Promise<StorageUsage>;
  setStorageLimit(bytes: number): Promise<void>;
  clearCache(): Promise<void>;
  /** A JSON text the alpha testers attach to bug reports. */
  exportDiagnostics(): Promise<string>;
  getAppInfo(): Promise<AppInfo>;
  setUpdateChannel(channel: UpdateChannel): Promise<void>;
  /**
   * Relay-only (GAP-6r, #272), per device: no direct connections, so members
   * never see my IP; calls are off. On ends my call (a `call.state` with no
   * participants and `relayOnly`), and `joinCall` answers `relay-only` until off.
   * Shown up front as `AppInfo.relayOnly` and `VoiceRoom.relayOnly`.
   */
  setRelayOnly(on: boolean): Promise<void>;
  /** Member relays (slice 1, #368): the setting, what it is now, and why it's off. */
  getMemberRelay(): Promise<MemberRelay>;
  setMemberRelay(setting: MemberRelaySetting): Promise<MemberRelay>;
  /** The daily cap in MB (256–51200); bad-request outside it. */
  setMemberRelayCap(mb: number): Promise<MemberRelay>;
  /** R1b: the router port mapping, from the switch (its hint is the consent text) or the one-time ask. Any call answers the ask. */
  setPortMap(on: boolean): Promise<MemberRelay>;
  /** The one-time disclosure was acknowledged ("OK"). */
  markMemberRelayDisclosureSeen(): Promise<null>;
  restartToUpdate(): Promise<void>;
}

export interface CoreEvents {
  'identity.progress': { step: 'keys' | 'storage' | 'encryption' | 'done'; percent: number };
  'identity.changed': Identity;
  'server.added': ServerSummary;
  'server.updated': ServerSummary;
  /** Relay health (#663): on the 10-minute tick or a visibility change; `null` removes the chip. */
  'relayHealth.changed': { serverId: Id; health: RelayHealth | null };
  /** `reason` is absent for a kick. */
  'server.removed': { serverId: Id; reason?: 'left' | 'closed' | 'age' };
  /** The owner closed it: it stays listed, read-only (`ServerSummary.closed`). */
  'server.closed': { serverId: Id };
  'channel.updated': Channel;
  'channel.added': Channel;
  'channel.removed': { serverId: Id; channelId: Id; name: string };
  'members.changed': { serverId: Id; members: Member[] };
  /** G-47: the whole list of blocked accounts, after any change. */
  'blocks.changed': { blocked: BlockedUser[] };
  /** G-48: a report reached me as staff. Never carries the evidence. */
  'report.received': { serverId: Id; report: ReportSummary };
  /** G-48: my report's delivery: staff who have it, and who it still waits for. */
  'report.status': { reportId: Id; delivered: number; pending: number };
  'message.added': Message;
  'message.updated': Message;
  'join.status': JoinStatus;
  'update.ready': UpdateInfo;
  /** Once, after a new version committed. `notes` is plain text: render as text only. */
  'update.installed': { version: string; notes: string | null };
  /** Once, after the launcher went back to the previous version. */
  'update.rolledBack': { failed: string; running: string };
  /** Desktop shell (#577, #626): the required-update gate's state. */
  'update.gate': UpdateGate;
  /** e.g. after a kick: the server's encryption was renewed. */
  /** rekey-waiting: a message held for its key failed; sending there waits for a moderator's re-key. */
  'notice': { kind: 'encryption-renewed' | 'rekey-waiting'; serverId: Id };
  /**
   * Desktop app only: an mvs:// invite link the OS handed to the app (a click
   * in a browser or chat). The UI opens the join dialog with it and joins only
   * when the person presses Join; nothing joins on its own.
   */
  'link.open': { link: string };
  /** Desktop shell (T8-01): sent on every change and on every page load. */
  'core.status': CoreStatus;
  /** Desktop shell (G-61): a desktop notification was clicked; open its channel. */
  'notify.click': { channelId: Id; messageId: Id | null };
  /** Desktop shell, own title bar: maximized or restored, fullscreen or not. */
  'window.state': { maximized: boolean; fullScreen: boolean };
  /** Desktop shell: a close during a call; the UI asks, then closes with windowControl('close'). */
  'window.closeRequest': Record<string, never>;
  /** Every change to my call; participants [] after leaving. */
  'call.state': CallState;
  'call.signal': CallSignal;
  /** A server's rooms changed (create, join, leave, mute, edit, timeout), mine or not. Coalesced; a hint: re-read with listVoiceRooms. */
  'voice.rooms': { serverId: Id; rooms: VoiceRoom[] };
  /** G-29: who is typing in a channel (coalesced, at most 5; a typer drops 6 s after the last "on"). */
  typing: TypingState;
  /** G-91: sent when anything in the restore progress changes. */
  'serverRestore.changed': ServerRestore;
  /** G-30: an mvs://m/… link from the OS (desktop parses it strictly; ids only). */
  'link.message': { serverId: Id; channelId: Id; messageId: Id };
  /** Device link, new device: waiting → confirm (with the digits) → done; or expired / failed. On done, identity.changed follows. */
  'deviceLink.state': DeviceLinkState;
  /** A device was added to my account (dev-identity #393): on the approving device, and on my other devices once the cross-device notice lands. Re-sent at startup until acknowledged. */
  'account.deviceAdded': DeviceAdded;
  /** Member relays: anything in it changed (role, servers, relay-only, birth date, setting). */
  'memberRelay.changed': MemberRelay;
}

export type CoreEventName = keyof CoreEvents;
export type Unsubscribe = () => void;

export interface CoreApi extends CoreCommands {
  on<E extends CoreEventName>(event: E, handler: (payload: CoreEvents[E]) => void): Unsubscribe;
  // Not core commands: main answers these itself (window.mvs.updateGate / checkUpdate, #586).
  /** Desktop shell (#577): the required-update gate now (also the `update.gate` event). Not required outside the shell. */
  getUpdateGate(): Promise<UpdateGate>;
  /**
   * The required banner's Retry: main asks the core to check now, at most
   * every 30 s. 'ok', 'too-soon', or the core's code ('offline', 'check-clock', …).
   */
  checkUpdate(): Promise<string>;
}
