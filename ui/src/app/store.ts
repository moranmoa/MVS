// Client-side cache of what the core told us. Everything a screen needs to
// draw is read synchronously from here, so switching servers or channels
// never waits on the core (target: server switch < 100 ms). The core's events
// keep it fresh.

import { useSyncExternalStore } from 'react';
import type { CoreApi } from '../core/api';
import type { Channel, Id, Identity, Member, Message, ServerSummary, UpdateInfo, UpdateGate, CallState, VoiceRoom, MemberRelay, DeviceAdded } from '../core/types';
import { liveMutes, loadMutes, MUTE_DURATIONS, MUTE_FOREVER, nextExpiry, saveMutes, type MuteDuration, type MuteKey, type Mutes } from './mute';

const PAGE = 100;

/** A sparse window over one channel's messages, filled page by page. */
export class MessageWindow {
  count = 0;
  ready = false;
  private messages = new Map<number, Message>();
  private loadingPages = new Set<number>();
  private loadedPages = new Set<number>();

  constructor(
    private core: CoreApi,
    readonly channelId: Id,
    private notify: () => void,
  ) {}

  async init(): Promise<void> {
    this.count = await this.core.getMessageCount(this.channelId);
    this.ready = true;
    this.notify();
  }

  get(index: number): Message | undefined {
    return this.messages.get(index);
  }

  /** Makes sure [start, end) is loaded; cheap to call on every render. */
  ensure(start: number, end: number): void {
    const first = Math.floor(Math.max(0, start) / PAGE);
    const last = Math.floor(Math.max(0, Math.min(end, this.count) - 1) / PAGE);
    for (let p = first; p <= last; p++) {
      if (this.loadingPages.has(p) || this.loadedPages.has(p)) continue;
      this.loadingPages.add(p);
      void this.core.getMessages(this.channelId, p * PAGE, (p + 1) * PAGE).then((r) => {
        r.messages.forEach((m) => {
          // A live event may already have delivered a newer copy.
          if (!this.messages.has(m.index)) this.messages.set(m.index, m);
        });
        this.loadingPages.delete(p);
        this.loadedPages.add(p);
        this.notify();
      });
    }
  }

  apply(m: Message): void {
    if (m.replaces) return this.replace(m);
    this.messages.set(m.index, m);
    if (m.index >= this.count) this.count = m.index + 1;
    this.notify();
  }

  /**
   * A held message was sent (#288): drop the `pending-…` entry wherever it
   * sits, put the real one at its index, and re-read what may have moved. The
   * real index can differ, since the key may have brought other messages first.
   */
  private replace(m: Message): void {
    const { replaces, ...real } = m;
    let from = m.index;
    for (const [i, x] of this.messages) if (x.id === replaces) from = Math.min(from, i);
    this.forgetFrom(from, m.index);
    this.messages.set(m.index, real);
    if (m.index >= this.count) this.count = m.index + 1;
    this.notify();
    void this.recount();
  }

  /**
   * A held message was discarded (#288, discardMessage fires no event): it
   * leaves the list, and what came after it moves up one.
   */
  removeHeld(id: Id): void {
    const at = [...this.messages].find(([, x]) => x.id === id)?.[0];
    if (at === undefined) return void this.recount();
    this.forgetFrom(at);
    this.count = Math.max(0, this.count - 1);
    this.notify();
    void this.recount();
  }

  /** Drops what is cached from `from` on (but `keep`), to be loaded again. */
  private forgetFrom(from: number, keep?: number): void {
    for (const i of [...this.messages.keys()]) if (i >= from && i !== keep) this.messages.delete(i);
    for (const p of [...this.loadedPages]) if ((p + 1) * PAGE > from) this.loadedPages.delete(p);
  }

  private async recount(): Promise<void> {
    this.count = await this.core.getMessageCount(this.channelId);
    this.notify();
  }
}

export type UpdateNote =
  | { kind: 'installed'; version: string; notes: string | null }
  | { kind: 'rolledBack'; failed: string; running: string };

/**
 * GAP-29 (PO, #758 follow-up): the owner's re-admit offer for one account this
 * owner un-kicked, kept for this run only (never on disk). The link text is held
 * here so Copy works on a revisit; it is never logged, announced or put in a
 * toast (RA-11), and goes when the entry does.
 */
export interface ReadmitEntry {
  userId: Id;
  name: string;
  /** Order of the undos (newest last), and each undo's own count (the line re-announces). */
  at: number;
  invite?: { id: Id; link: string; expiresAt?: number };
  /** Set once the panel has shown "used": the next visit drops the entry. */
  usedShown?: boolean;
}

export interface StoreState {
  /** GAP-29: re-admit offers by server, then account (owner only; this run only). */
  readmit: Record<Id, Record<Id, ReadmitEntry>>;
  identity: Identity | null;
  /** A server left this device (left, closed and purged, or a kick): its name, for a toast. */
  serverGone: { name: string; reason: 'left' | 'closed' | 'kicked' | 'age'; at: number } | null;
  /** Muted servers and channels on this device (G-03, G-17), by mute key; see app/mute.ts. */
  mutes: Mutes;
  servers: ServerSummary[];
  channels: Record<Id, Channel[]>;
  members: Record<Id, Member[]>;
  update: UpdateInfo | null;
  notice: { kind: 'encryption-renewed'; serverId: Id; at: number } | null;
  /** Shown once: a new version was installed, or the previous one is back. */
  updateNote: UpdateNote | null;
  /** #577: main's required-update gate; while `required`, the app is read-only with the banner. */
  gate: UpdateGate | null;
  /** #577: the last Retry's answer, for the banner's line (null: none, or it went fine). */
  updateCheck: 'offline' | 'check-clock' | 'failed' | null;
  /** A Retry is running. */
  checkingUpdate: boolean;
  /** #622: a required update ended my call (when), for its toast. */
  callEndedForUpdate: number | null;
  /** "A new device was added to your account", until answered. */
  deviceNotices: DeviceAdded[];
  /** My current call (voice v1), or null. */
  call: CallState | null;
  /** Why the last joinCall failed, until the next try or dismissal. */
  callError: string | null;
  /** Each server's voice room (who is in it), by server id. */
  /** Voice rooms (0.4.3): each server's live rooms, oldest first. */
  voiceRooms: Record<Id, VoiceRoom[]>;
  /**
   * Relay-only is on (#272): calls are off. Read up front from AppInfo and every
   * voice room, and also learned from a call ended or a join refused for it.
   */
  relayOnly: boolean;
  /** G-29: who is typing, by channel, and when the core last said so. */
  typing: Record<Id, { userIds: Id[]; at: number }>;
  /** G-29: "Show others when I'm typing". */
  typingIndicator: boolean;
  /** G-74: the shell's answer to the push-to-talk settings ('unsupported' outside the desktop app). */
  pttStatus: 'ok' | 'invalid' | 'shortcut-taken' | 'unsupported' | 'pending';
  /** Member relays (slice 1, #368); null until read. */
  memberRelay: MemberRelay | null;
  /** Something asked for Settings at a section (e.g. "Change in Settings" under the voice room). */
  settingsRequest: { section: string; at: number } | null;
  /** G-30: scroll to this message and highlight it (a link was opened). */
  messageTarget: { channelId: Id; index: number; at: number } | null;
  /** A short confirmation toast (an i18n id), e.g. "Copied" after a menu copy. */
  flash: { id: string; values?: Record<string, string>; at: number } | null;
  /** Bumped when any message window changes, so readers re-render. */
  messagesVersion: number;
}

export class Store {
  private state: StoreState = {
    identity: null,
    servers: [],
    channels: {},
    members: {},
    update: null,
    notice: null,
    updateNote: null,
    callEndedForUpdate: null,
    gate: null,
    updateCheck: null,
    checkingUpdate: false,
    deviceNotices: [],
    call: null,
    callError: null,
    voiceRooms: {},
    relayOnly: false,
    typing: {},
    typingIndicator: true,
    pttStatus: 'pending',
    memberRelay: null,
    flash: null,
    settingsRequest: null,
    messageTarget: null,
    serverGone: null,
    readmit: {},
    mutes: loadMutes(),
    messagesVersion: 0,
  };
  private listeners = new Set<() => void>();
  private windows = new Map<Id, MessageWindow>();
  /** Core #527: placeholders seen in events, so their opening can be told apart from an edit. */
  private placeholders = new Set<Id>();
  private openedListeners = new Set<(m: Message) => void>();

  /**
   * PO rule (#527/#558): a no-key placeholder that opens later is new to me:
   * once, it counts and notifies like a message that just arrived.
   */
  onPlaceholderOpened(cb: (m: Message) => void): () => void {
    this.openedListeners.add(cb);
    return () => this.openedListeners.delete(cb);
  }
  private unsubs: (() => void)[] = [];
  /** While my own leaveCall runs: that end of the call isn't news. */
  private leaving = false;
  /** When my last call ended (0: none yet), for #622's toast when call.state lands before update.gate. */
  private callEndedAt = 0;

  /** Fires when the next timed mute ends, so muted marks go away on time. */
  private muteTimer: ReturnType<typeof setTimeout> | null = null;

  constructor(readonly core: CoreApi) {
    this.scheduleMuteExpiry();
  }

  /** Subscribes to core events; returns the matching cleanup. */
  start(): () => void {
    const on = this.core.on.bind(this.core);
    this.unsubs.push(
      on('identity.changed', (identity) => this.set({ identity })),
      on('server.added', (s) => {
        this.set({ servers: [...this.state.servers.filter((x) => x.id !== s.id), s] });
        void this.loadServer(s.id);
      }),
      on('server.updated', (s) =>
        this.set({ servers: this.state.servers.map((x) => (x.id === s.id ? s : x)) }),
      ),
      on('server.removed', ({ serverId, reason }) => {
        const gone = this.state.servers.find((x) => x.id === serverId);
        this.set({
          servers: this.state.servers.filter((x) => x.id !== serverId),
          readmit: withoutKey(this.state.readmit, serverId),
          serverGone: gone ? { name: gone.name, reason: reason ?? 'kicked', at: Date.now() } : this.state.serverGone,
        });
      }),
      on('server.closed', ({ serverId }) =>
        this.set({ servers: this.state.servers.map((x) => (x.id === serverId ? { ...x, closed: true } : x)) }),
      ),
      on('channel.updated', (c) => {
        const list = this.state.channels[c.serverId] ?? [];
        const moved = list.find((x) => x.id === c.id)?.position !== c.position;
        this.set({ channels: { ...this.state.channels, [c.serverId]: list.map((x) => (x.id === c.id ? c : x)) } });
        // G-11: the order is the core's list order; a new position means re-read it.
        if (moved) this.reloadChannels(c.serverId);
      }),
      on('channel.added', (c) =>
        this.set({
          channels: {
            ...this.state.channels,
            [c.serverId]: [...(this.state.channels[c.serverId] ?? []).filter((x) => x.id !== c.id), c],
          },
        }),
      ),
      on('channel.removed', ({ serverId, channelId }) =>
        this.set({
          channels: { ...this.state.channels, [serverId]: (this.state.channels[serverId] ?? []).filter((x) => x.id !== channelId) },
        }),
      ),
      on('members.changed', ({ serverId, members }) =>
        this.set({ members: { ...this.state.members, [serverId]: members } }),
      ),
      on('message.added', (m) => {
        if (m.unreadable) this.placeholders.add(m.id);
        this.windows.get(m.channelId)?.apply(m);
      }),
      on('message.updated', (m) => {
        const win = this.windows.get(m.channelId);
        // Was it a placeholder (from an event, or in a loaded window) before this update?
        const was = this.placeholders.has(m.id) || win?.get(m.index)?.unreadable !== undefined;
        if (m.unreadable) this.placeholders.add(m.id);
        else this.placeholders.delete(m.id);
        win?.apply(m);
        if (was && !m.unreadable && !m.deleted) {
          // It counts as unread now: the core's next counts say so.
          const serverId = Object.entries(this.state.channels).find(([, list]) => list.some((c) => c.id === m.channelId))?.[0];
          if (serverId) this.reloadChannels(serverId);
          this.openedListeners.forEach((cb) => cb(m));
        }
      }),
      on('update.ready', (update) => this.set({ update })),
      on('update.installed', (u) => this.set({ updateNote: { kind: 'installed', ...u } })),
      on('call.state', (c) => {
        const ended = !c.participants.length && !!this.state.call && !this.leaving;
        const relayOnly = this.state.relayOnly || c.relayOnly === true;
        if (!c.participants.length && this.state.call) this.callEndedAt = Date.now();
        this.set({
          call: c.participants.length ? c : null,
          relayOnly,
          // The core ends my call when relay-only goes on (#232 V3.4): say why.
          ...(ended && relayOnly ? { callError: 'relay-only' } : {}),
        });
      }),
      on('voice.rooms', (p) => this.setRooms(p.serverId, p.rooms)),
      on('typing', (t) => this.set({ typing: { ...this.state.typing, [t.channelId]: { userIds: t.userIds, at: Date.now() } } })),
      on('memberRelay.changed', (r) => this.setMemberRelay(r)),
      on('account.deviceAdded', (d) =>
        this.set({ deviceNotices: [...this.state.deviceNotices.filter((x) => x.at !== d.at), d].sort((a, b) => a.at - b.at) }),
      ),
      // #622: a required update ended my call at once. Only while I'm in one:
      // the gate is re-sent on every page load with endedCall still true.
      on('update.gate', (g) => {
        this.setGate(g);
        // In a call, or one that ended in the last 2 s: the core's "ended" may land first (TL, #632).
        if (g.endedCall && (this.state.call || Date.now() - this.callEndedAt <= 2000)) this.set({ call: null, callEndedForUpdate: Date.now() });
      }),
      on('update.rolledBack', (u) => this.set({ updateNote: { kind: 'rolledBack', ...u } })),
      // rekey-waiting: the failed message's own line says why; no toast (UX, #289).
      on('notice', (n) => n.kind !== 'rekey-waiting' && this.set({ notice: { ...n, kind: n.kind, at: Date.now() } })),
    );
    return () => {
      this.unsubs.forEach((u) => u());
      this.unsubs = [];
    };
  }

  async init(): Promise<void> {
    // #577: first, so a required start opens read-only with no flash of enabled controls.
    const gate = await this.core.getUpdateGate().catch(() => null);
    if (gate) this.setGate(gate);
    const identity = await this.core.getIdentity();
    this.set({ identity });
    // Relay-only is per device and needs no identity (#272).
    const info = await this.core.getAppInfo().catch(() => null);
    if (info) this.set({ relayOnly: info.relayOnly === true });
    const coreSettings = await this.core.getSettings().catch(() => null);
    if (coreSettings) this.set({ typingIndicator: coreSettings.typingIndicator });
    const relay = await this.core.getMemberRelay().catch(() => null);
    if (relay) this.set({ memberRelay: relay });
    if (identity) await this.loadServers();
  }

  async loadServers(): Promise<void> {
    const servers = await this.core.listServers();
    this.set({ servers });
    // Prefetch every server so the first switch is already instant.
    await Promise.all(servers.map((s) => this.loadServer(s.id)));
  }

  private async loadServer(id: Id): Promise<void> {
    const [channels, members] = await Promise.all([this.core.listChannels(id), this.core.listMembers(id)]);
    this.set({
      channels: { ...this.state.channels, [id]: channels },
      members: { ...this.state.members, [id]: members },
    });
    await this.loadVoiceRooms(id);
  }

  /** Re-reads a server's voice rooms (events are hints): on start and on server switch. */
  async loadVoiceRooms(serverId: Id): Promise<void> {
    const rooms = await this.core.listVoiceRooms(serverId).catch(() => null);
    if (rooms) this.setRooms(serverId, rooms);
  }

  /** Every room carries the device's relay-only flag (#272), so "Join" is off before trying; no rooms says nothing. */
  private setRooms(serverId: Id, rooms: VoiceRoom[]): void {
    this.set({
      voiceRooms: { ...this.state.voiceRooms, [serverId]: rooms },
      ...(rooms.length ? { relayOnly: rooms.some((r) => r.relayOnly === true) } : {}),
    });
    // No rooms carry no flag, yet the core sends this list when relay-only
    // changes (QA V3.1 on 0.4.4): ask the device setting instead.
    if (!rooms.length) {
      void this.core
        .getAppInfo()
        .then((info) => this.set({ relayOnly: info.relayOnly === true }))
        .catch(() => {});
    }
  }

  private reloadTimers = new Map<Id, ReturnType<typeof setTimeout>>();
  /** Re-reads a server's channel list (coalesced: one move updates several channels). */
  reloadChannels(serverId: Id): void {
    clearTimeout(this.reloadTimers.get(serverId));
    this.reloadTimers.set(
      serverId,
      setTimeout(() => {
        this.reloadTimers.delete(serverId);
        void this.core
          .listChannels(serverId)
          .then((channels) => this.set({ channels: { ...this.state.channels, [serverId]: channels } }))
          .catch(() => {});
      }, 0),
    );
  }

  /** G-11: sets the order the core answered a move with. */
  setChannels(serverId: Id, channels: Channel[]): void {
    this.set({ channels: { ...this.state.channels, [serverId]: channels } });
  }

  window(channelId: Id): MessageWindow {
    let w = this.windows.get(channelId);
    if (!w) {
      w = new MessageWindow(this.core, channelId, () => this.set({ messagesVersion: this.state.messagesVersion + 1 }));
      this.windows.set(channelId, w);
      void w.init();
    }
    return w;
  }

  /** #304: this computer forgot the identity. Back to "create or restore". */
  signedOut(): void {
    this.windows.clear();
    this.set({ identity: null, servers: [], channels: {}, members: {}, call: null, callError: null, voiceRooms: {}, notice: null, readmit: {} });
  }

  setIdentity(identity: Identity | null): void {
    this.set({ identity });
  }

  /** "It was me": the core stops re-sending it. */
  dismissDeviceNotice(at: number): void {
    this.set({ deviceNotices: this.state.deviceNotices.filter((d) => d.at !== at) });
    void this.core.ackDeviceNotice(at).catch(() => {});
  }

  clearNotice(): void {
    this.set({ notice: null });
  }

  showFlash(id: string, values?: Record<string, string>): void {
    this.set({ flash: { id, values, at: Date.now() } });
  }

  /** G-30: the message list of that channel scrolls there and highlights it. */
  goToMessage(channelId: Id, index: number): void {
    this.set({ messageTarget: { channelId, index, at: Date.now() } });
  }

  clearMessageTarget(): void {
    if (this.state.messageTarget) this.set({ messageTarget: null });
  }

  openSettings(section: string): void {
    this.set({ settingsRequest: { section, at: Date.now() } });
  }

  clearFlash(): void {
    this.set({ flash: null });
  }

  /** Mutes a server or channel (a key from app/mute.ts), on this device only. */
  mute(key: MuteKey, duration: MuteDuration): void {
    const ms = MUTE_DURATIONS[duration];
    this.setMutes({ ...liveMutes(this.state.mutes), [key]: ms === MUTE_FOREVER ? MUTE_FOREVER : Date.now() + ms });
  }

  unmute(key: MuteKey): void {
    const { [key]: _gone, ...rest } = this.state.mutes;
    this.setMutes(liveMutes(rest));
  }

  private setMutes(mutes: Mutes): void {
    saveMutes(mutes);
    this.set({ mutes });
    this.scheduleMuteExpiry();
  }

  private scheduleMuteExpiry(): void {
    if (this.muteTimer) clearTimeout(this.muteTimer);
    this.muteTimer = null;
    const next = nextExpiry(this.state.mutes);
    if (next === null) return;
    // setTimeout caps at about 24.8 days; a 24-hour mute is well inside.
    this.muteTimer = setTimeout(() => this.setMutes(liveMutes(this.state.mutes)), Math.max(0, next - Date.now()) + 50);
  }

  /** GAP-29: an undo for this account (a fresh entry; an earlier one for it is replaced). */
  readmitAdd(serverId: Id, userId: Id, name: string): void {
    const now = Math.max(Date.now(), ...Object.values(this.state.readmit[serverId] ?? {}).map((e) => e.at + 1));
    this.setReadmit(serverId, userId, { userId, name, at: now });
  }

  readmitUpdate(serverId: Id, userId: Id, patch: Partial<Omit<ReadmitEntry, 'userId'>>): void {
    const e = this.state.readmit[serverId]?.[userId];
    if (e) this.setReadmit(serverId, userId, { ...e, ...patch });
  }

  /** Dismissed, used and seen, or the account was removed again: the entry and its link go. */
  readmitDrop(serverId: Id, userId: Id): void {
    if (!this.state.readmit[serverId]?.[userId]) return;
    const left = withoutKey(this.state.readmit[serverId]!, userId);
    this.set({ readmit: Object.keys(left).length ? { ...this.state.readmit, [serverId]: left } : withoutKey(this.state.readmit, serverId) });
  }

  private setReadmit(serverId: Id, userId: Id, e: ReadmitEntry): void {
    this.set({ readmit: { ...this.state.readmit, [serverId]: { ...this.state.readmit[serverId], [userId]: e } } });
  }

  clearServerGone(): void {
    this.set({ serverGone: null });
  }

  clearUpdateNote(): void {
    this.set({ updateNote: null });
  }

  /** The gate never clears within a process: a later "not required" can't undo it. */
  private setGate(g: UpdateGate): void {
    const was = this.state.gate;
    if (was?.required && !g.required) return;
    this.set({ gate: g });
    // launch-update-check §2: a check worked and nothing is required: say so once.
    if (was?.active && was.reason === 'unverified' && !g.required && !(g.active && g.reason === 'unverified')) this.showFlash('update.unverified.cleared');
  }

  /** #577: the banner's Retry (and its quiet re-check every 15 minutes). */
  async checkUpdate(): Promise<void> {
    if (this.state.checkingUpdate) return;
    this.set({ checkingUpdate: true });
    const r = await this.core.checkUpdate().catch(() => 'internal');
    // too-soon: main checked under 30 s ago; the line stays as it was.
    const updateCheck = r === 'too-soon' ? this.state.updateCheck : r === 'ok' ? null : r === 'offline' || r === 'check-clock' ? r : 'failed';
    this.set({ checkingUpdate: false, updateCheck });
  }

  clearCallEndedForUpdate(): void {
    this.set({ callEndedForUpdate: null });
  }

  /**
   * restartToUpdate was refused. In a call (not-allowed) the update waits for
   * the call to end, and the core sends update.ready again then. With
   * nothing staged there is nothing to restart into.
   */
  async joinCall(channelId: Id): Promise<void> {
    await this.callWith(() => this.core.joinCall(channelId));
  }

  /** Voice rooms (0.4.3): opens a new room in a server and joins it (leaving any call). */
  async createVoiceRoom(serverId: Id): Promise<void> {
    await this.callWith(() => this.core.createVoiceRoom(serverId));
  }

  private async callWith(start: () => Promise<CallState>): Promise<void> {
    this.set({ callError: null });
    try {
      const call = await start();
      this.set({ call: call.participants.length ? call : null });
    } catch (e) {
      const code = (e as { code?: string })?.code ?? 'internal';
      this.set({ callError: code, ...(code === 'relay-only' ? { relayOnly: true } : {}) });
    }
  }

  async leaveCall(): Promise<void> {
    this.leaving = true;
    try {
      await this.core.leaveCall().catch(() => null);
    } finally {
      this.leaving = false;
    }
    this.set({ call: null });
  }

  /** Settings → Privacy (#272). The core ends a call in progress when it goes on. */
  setMemberRelay(memberRelay: MemberRelay): void {
    this.set({ memberRelay });
  }

  /** G-29: the privacy switch. */
  async setTypingIndicator(on: boolean): Promise<void> {
    await this.core.setTypingIndicator(on);
    this.set({ typingIndicator: on });
  }

  setPttStatus(pttStatus: StoreState['pttStatus']): void {
    if (pttStatus !== this.state.pttStatus) this.set({ pttStatus });
  }

  async setRelayOnly(on: boolean): Promise<void> {
    await this.core.setRelayOnly(on);
    this.set({ relayOnly: on, ...(on ? {} : { callError: this.state.callError === 'relay-only' ? null : this.state.callError }) });
  }

  clearCallError(): void {
    this.set({ callError: null });
  }

  updateRefused(code: string): void {
    if (code === 'not-allowed' && this.state.update) this.set({ update: { ...this.state.update, waitingForCall: true } });
    else if (code === 'nothing-staged') this.set({ update: null });
  }

  getState = (): StoreState => this.state;

  subscribe = (fn: () => void): (() => void) => {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  };

  private set(patch: Partial<StoreState>): void {
    this.state = { ...this.state, ...patch };
    // Profile save (docs/ux/specs/profile-save.md): every place that shows me
    // renders from my identity, not from my member row, which only follows
    // once my profile post comes back. So a save shows everywhere at once.
    if (patch.identity !== undefined || patch.members !== undefined) this.state.members = withMe(this.state.members, this.state.identity);
    this.listeners.forEach((l) => l());
  }
}

/** My row in every server, with my name, colour and picture from my identity. Unchanged objects when nothing differs. */
export function withMe(members: Record<Id, Member[]>, me: Identity | null): Record<Id, Member[]> {
  if (!me) return members;
  let out = members;
  for (const [serverId, list] of Object.entries(members)) {
    const i = list.findIndex((m) => m.id === me.id);
    if (i < 0) continue;
    const m = list[i];
    const mine: Member = { ...m, displayName: me.displayName || m.displayName, color: me.color, avatarDataUrl: me.avatarDataUrl };
    if (mine.displayName === m.displayName && mine.color === m.color && mine.avatarDataUrl === m.avatarDataUrl) continue;
    if (out === members) out = { ...members };
    out[serverId] = list.map((x, j) => (j === i ? mine : x));
  }
  return out;
}

function withoutKey<T>(o: Record<string, T>, key: string): Record<string, T> {
  const { [key]: _gone, ...rest } = o;
  return rest;
}

export function useStore<T>(store: Store, select: (s: StoreState) => T): T {
  return useSyncExternalStore(store.subscribe, () => select(store.getState()));
}
