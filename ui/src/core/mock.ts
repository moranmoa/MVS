// In-page stand-in for the Rust core. It behaves like the real thing from the
// UI's point of view (async commands, events, ranged message reads) so screens
// can be built and tested before the core exists.
//
// Demo hooks: a message containing "/fail" fails to send; an invite link
// containing "offline" finds nobody online; one containing "adult" is 18+.

import type { CoreApi, CoreEventName, CoreEvents, Unsubscribe } from './api';
import { normalizeEmoji } from './emoji';
import type {
  CallState,
  VoiceRoom,
  CoreSettings,
  ServerRestore,
  DeviceApproval,
  DeviceLinkOffer,
  MemberRelay,
  PortMap,
  PortMapState,
  MemberRelaySetting,
  VoiceRoomMember,
  AgeRestriction,
  AppInfo,
  Channel,
  CreatedInvite,
  Invite,
  RemovedMember,
  BlockedUser,
  CoreError,
  Id,
  Identity,
  JoinStatus,
  Member,
  Message,
  MessageRange,
  NewIdentityInput,
  ProfileInput,
  RecoveryCheckResult,
  ServerSummary,
  StorageUsage,
  UpdateChannel,
  UpdateGate,
  ReportEvidence,
  ReportReason,
  ReportReceipt,
  ReportSummary,
  ReportTarget,
  ReportTargetInput,
  RelayHealth,
} from './types';
import { REPORT_REASONS } from './types';
import {
  AVATAR_COLORS,
  BODIES,
  DEMO_SERVERS,
  JOINABLE_SERVER,
  PEOPLE,
  WORDS,
  type ServerSeed,
} from './mockData';

export interface MockOptions {
  /** Start with an account and the demo servers (skips onboarding). */
  demo?: boolean;
  /** Demo account that has not checked its recovery words yet. */
  demoUnchecked?: boolean;
  /** Multiplier for every simulated delay; 0 makes tests instant. */
  speed?: number;
  /** Other members post now and then. */
  simulateActivity?: boolean;
  /** Announce a ready update after this many ms (undefined = never). */
  updateAfterMs?: number;
  /** Shortly after start: a new version was installed (with release notes). */
  updateInstalled?: boolean;
  /** Shortly after start: the last update failed and the previous version is back. */
  updateRolledBack?: boolean;
  /** G-52: shortly after start, a server I'm in is removed for its new 18+ limit (screenshots). */
  ageRemoved?: boolean;
  /** GAP-29: a personal invite is used this many ms after it's made (screenshots, demo); never by default. */
  personalInviteUseMs?: number;
  /** Relay health (#663): the staff chip's value for servers I own (screenshots); none by default. */
  relayHealth?: RelayHealth;
  /** #577: a required update is pending from the start, in this banner state (screenshots). */
  updateRequired?: 'downloading' | 'ready' | 'offline' | 'check-clock' | 'not-available' | 'failed';
  /** 0.7.0: while downloading, main's step (update.gate.downloadPercent; screenshots). */
  requiredPercent?: 0 | 25 | 50 | 75 | 100;
  /** 0.7.0: the staged required update carries release notes ("What's new"; screenshots). */
  requiredNotes?: boolean;
  /** 0.7.0: the launch update check runs this long with sync held, then ends (launchOutcome). */
  launchCheckMs?: number;
  /** 0.7.0: how the launch check ends: up to date (default) or past the grace. */
  launchOutcome?: 'ok' | 'unverified';
  /** 0.7.0: no update check has worked for over 7 days, from the start. */
  unverified?: boolean;
  /** 0.7.0: "Try again" while unverified: fails (default), works, or never ends (screenshots). */
  unverifiedRetry?: 'fail' | 'ok' | 'hang';
  /** #622: this long after joining a call, a required update ends it (as main does). */
  requiredInCallMs?: number;
  /** Act as if in a voice call: restartToUpdate is refused with not-allowed. */
  inCall?: boolean;
  /** As the desktop shell would: report the core down, for the T8-01 screen. */
  coreDown?: 'missing' | 'start-failed' | 'crashed' | 'crash-loop' | 'keyring';
  /** joinCall rejects with this code, for the error states (screenshots). */
  callError?: 'call-full' | 'relay-only' | 'in-call-elsewhere' | 'not-implemented' | 'room-cap';
  /**
   * As a member who just joined, before the channel key arrives (#288): sends
   * come back held (`pending-…`), then are sent (`arrive`), fail (`fail`), or
   * stay held (`wait`, for screenshots).
   */
  keyPending?: 'arrive' | 'fail' | 'wait';
  /** Core #527: the first channel's two latest messages are placeholders (no-key, untrusted), for screenshots. */
  unreadable?: boolean;
  /** B7: the identity has a correction raising its age, waiting its 30 days (#306). */
  pendingDob?: boolean;
  /** signOut is refused by the OS keychain (#304: nothing changes). */
  signOutKeyring?: boolean;
  /** updateProfile fails (B11e: the save error state). */
  profileError?: boolean;
  /** G-51: setServerIcon answers rate-limited (screenshots, tests). */
  serverIconRateLimited?: boolean;
  /** The first demo voice room starts with 5 people in it (full). */
  roomFull?: boolean;
  /** Voice rooms (0.4.3): how many live rooms each demo server starts with (default 1; 0 = none; up to 10). */
  voiceRooms?: number;
  /** Member relays: forced off for this reason (under 18, metered, turned off for everyone). */
  memberRelayReason?: 'minor' | 'metered' | 'on-battery' | 'global-off';
  /** R1b: what the router does once the port map is on (default: open, port 4100). */
  portMapState?: 'asking' | 'on' | 'refused' | 'not-possible' | 'unavailable';
  /** R1b (#657): refused/unavailable without the listen port (the node isn't listening). */
  noListenPort?: boolean;
  /** R1: this computer isn't proven reachable yet (the "checking…" line). */
  unreachable?: boolean;
  /** R1b: the port map starts on (as if chosen earlier). */
  portMapOn?: boolean;
  /** R1b: under 'auto', R1 hasn't found this computer reachable for 5 minutes: the one-time ask is due. */
  portMapAsk?: boolean;
  /** Member relays: the one-time disclosure not seen yet (shows at start for an owner). */
  memberRelayUnseen?: boolean;
  /** Shortly after start: "a new device was added to your account" (label; '' = none). */
  deviceLinked?: string;
  /** Device link, new device: the state to reach after starting (for screenshots). */
  deviceLink?: 'confirm' | 'expired' | 'failed';
  /** Time between demo messages (default 47 s); hours make the last screen cross days (G-23). */
  messageGapMs?: number;
  /** G-29: this many demo members are typing in the open channel (1-3). */
  typing?: number;
  /** G-91: hold the restore progress at this state (screenshots); otherwise it plays out. */
  restore?: 'searching' | 'waiting' | 'done';
  /** Start with relay-only on (#272): no direct connections, calls off. */
  relayOnly?: boolean;
  /** B24 (?abuse=1): the build carries an abuse-report address (a placeholder, never a real one). */
  abuseAddress?: boolean;
  /** G-48 (?noRecipient=1): every report finds nobody to receive it, for screenshots. */
  reportNoRecipient?: boolean;
  /** Server lifecycle (#261): two members run an old MVS, so rename and close answer `update-needed` (a leave never does). */
  outdatedMembers?: boolean;
  /** The demo server "Minecraft IL" starts closed by its owner (read-only). */
  closedServer?: boolean;
  /** As the desktop shell would: a STUN URL on core.status (#222), given to every listener. */
  stunUrl?: string;
  /** G-81 B on, as the shell's core.status would say (`?voiceP2p`). */
  voiceP2p?: boolean;
  /** Add members and messages written the way an attacker would (see SECURITY.md). */
  hostile?: boolean;
  /** `getRecoveryWords()` fails, to show the load error state. */
  wordsError?: boolean;
  /** Add the mixed-direction messages of the B17 spec (§2) to the first channel. */
  bidi?: boolean;
  /** Keep the account across reloads. */
  storage?: Pick<Storage, 'getItem' | 'setItem' | 'removeItem'>;
}

/** Spaces become '-', runs of '-' collapse, at most 32 characters, no '-' at either end (B11c §4.1, as the core). */
export function normalizeChannelName(raw: string): string {
  return raw.trim().replace(/\s+/g, '-').replace(/-{2,}/g, '-').slice(0, 32).replace(/^-|-$/g, '');
}

const STORAGE_KEY = 'mvp.mock.v1';
/** Failed word checks before the challenge is burned (B19 spec §6). */
const MAX_CHECK_FAILURES = 5;
const MESSAGE_GAP_MS = 47_000;

interface ChannelState {
  channel: Channel;
  baseCount: number;
  baseStart: number;
  seedOffset: number;
  memberIds: Id[];
  /** Edited, deleted or locally written messages, by index. */
  overrides: Map<number, Message>;
  appendedCount: number;
}

interface ServerState {
  summary: ServerSummary;
  channels: ChannelState[];
  members: Member[];
  /** G-53: removed by the owner, until undone. */
  removed?: (RemovedMember & { member: Member })[];
}

/**
 * What the mock keeps in localStorage. Never the recovery words: the real core
 * keeps those in the OS keychain, and the mock rebuilds them from the account id.
 */
interface Persisted {
  identity: Identity;
  createdServers: { id: Id; name: string; ageRestriction: AgeRestriction; inviteLink: string }[];
  joinedDemo: boolean;
  demo: boolean;
}

/** Small deterministic hash so generated content is stable between runs. */
function hash(n: number): number {
  let x = n | 0;
  x = Math.imul(x ^ (x >>> 16), 0x45d9f3b);
  x = Math.imul(x ^ (x >>> 16), 0x45d9f3b);
  return (x ^ (x >>> 16)) >>> 0;
}

function hashString(s: string): number {
  let h = 2166136261;
  for (let i = 0; i < s.length; i++) h = Math.imul(h ^ s.charCodeAt(i), 16777619);
  return h >>> 0;
}

const CODE_ALPHABET = 'ABCDEFGHJKLMNPQRSTUVWXYZ23456789';
export function shortCodeFor(id: string): string {
  let h = hashString(id);
  let out = '';
  for (let i = 0; i < 8; i++) {
    if (i === 4) out += '-';
    out += CODE_ALPHABET[h % CODE_ALPHABET.length];
    h = hash(h + i);
  }
  return out;
}

function initialsOf(name: string): string {
  const parts = name.trim().split(/\s+/).filter(Boolean);
  if (parts.length === 0) return '?';
  if (parts.length === 1) return [...parts[0]].slice(0, 2).join('');
  return [...parts[0]][0] + [...parts[1]][0];
}

function err(e: CoreError): CoreError {
  return e;
}

/** A live voice room inside the mock; the host is computed, as in the core. */
interface MockRoom {
  roomId: Id;
  creatorId: Id;
  createdAt: number;
  name?: string;
  limit: number;
  members: VoiceRoomMember[];
}

/** 0.7.0: the demo notes of a staged required update (both directions, like real notes). */
const REQUIRED_NOTES = 'Calls work across networks now.\nקישורי הזמנה עובדים גם בלי ממסר.\nFixes for the update banner.';

export class MockCore implements CoreApi {
  private get gapMs(): number {
    return this.options.messageGapMs ?? MESSAGE_GAP_MS;
  }

  private listeners = new Map<CoreEventName, Set<(p: unknown) => void>>();
  private servers = new Map<Id, ServerState>();
  // Invites per server, made on first use from the server's current link.
  private invites = new Map<Id, (Invite & { link: string; forKey?: Id })[]>();
  private channelIndex = new Map<Id, ChannelState>();
  private identity: Identity | null = null;
  private words: string[] = [];
  private challenge: { positions: number[]; failures: number; burned: boolean } | null = null;
  private persisted: Persisted | null = null;
  private storageLimit = 5 * 1024 ** 3;
  private releaseChannel: UpdateChannel = 'stable';
  private pendingJoins = new Map<string, ReturnType<typeof setTimeout>>();
  /** #622: a required update ended my call (the mock's gate is on from then). */
  private gateEnded = false;
  private timers: ReturnType<typeof setTimeout | typeof setInterval>[] = [];
  private speed: number;

  constructor(private options: MockOptions = {}) {
    this.speed = options.speed ?? 1;
    this.load();
    if (options.pendingDob && this.identity) {
      // A correction to an earlier date (a higher age), 9 days into its 30.
      this.identity = { ...this.identity, pendingBirthDate: { date: '1996-04-12', effectiveAt: Date.now() + 21 * 86_400_000 } };
    }
    if (options.simulateActivity) {
      this.timers.push(setInterval(() => this.simulateIncoming(), 4500));
      this.timers.push(setInterval(() => this.simulatePresence(), 9000));
    }
    if (options.deviceLinked !== undefined) {
      const label = options.deviceLinked;
      this.timers.push(setTimeout(() => this.simulateDeviceAdded(label, Date.now() - 2 * 60_000), 50));
    }
    if (options.unreadable) {
      const [server] = this.servers.values();
      const ch = server?.channels[0];
      if (ch) {
        const last = this.count(ch) - 1;
        this.simulateUnreadable(ch.channel.id, last - 1, 'no-key');
        this.simulateUnreadable(ch.channel.id, last, 'untrusted');
      }
    }
    if (options.typing) {
      const n = Math.min(3, options.typing);
      // Keeps saying so, as a typing peer does, so screenshots never catch it expired.
      const tick = () => {
        const [server] = this.servers.values();
        if (!server) return;
        const ids = server.members.filter((m) => m.id !== this.identity?.id && m.presence === 'online').slice(0, n).map((m) => m.id);
        this.simulateTyping(server.channels[0].channel.id, ids);
      };
      this.timers.push(setTimeout(tick, 50), setInterval(tick, 3000));
    }
    if (options.updateInstalled) {
      this.timers.push(
        setTimeout(
          () =>
            this.emit('update.installed', {
              version: '0.2.0',
              notes: 'Faster server switching.\nInvite links now include the server secret.\nתיקוני באגים בהודעות.',
            }),
          800,
        ),
      );
    }
    if (options.coreDown) {
      const detail = options.coreDown;
      this.timers.push(setTimeout(() => this.emit('core.status', { state: 'down', detail }), 300));
    }
    if (options.updateRolledBack) {
      this.timers.push(setTimeout(() => this.emit('update.rolledBack', { failed: '0.3.0', running: '0.2.0' }), 800));
    }
    if (options.ageRemoved) {
      // G-52: a server I'm a member of (not mine) was raised to 18+ and I'm under 18.
      this.timers.push(
        setTimeout(() => {
          const s = [...this.servers.values()].find((x) => x.summary.ownerId !== this.identity?.id);
          if (!s) return;
          this.servers.delete(s.summary.id);
          for (const c of s.channels) this.channelIndex.delete(c.channel.id);
          this.emit('server.removed', { serverId: s.summary.id, reason: 'age' });
        }, 600),
      );
    }
    // 0.7.0: the launch check (sync held), or past the grace from the start.
    if (options.unverified) this.launch = 'unverified';
    if (options.launchCheckMs !== undefined) {
      this.launch = 'checking';
      this.timers.push(
        setTimeout(() => {
          this.launch = options.launchOutcome === 'unverified' ? 'unverified' : null;
          void this.getUpdateGate().then((g) => this.emit('update.gate', g));
        }, options.launchCheckMs),
      );
    }
    if (options.updateRequired === 'ready') {
      // #577: the required version is already downloaded and staged.
      this.timers.push(setTimeout(() => this.emit('update.ready', { version: '0.6.0', waitingForCall: false, notes: options.requiredNotes ? REQUIRED_NOTES : null }), 100));
    }
    if (options.updateAfterMs !== undefined) {
      this.timers.push(
        setTimeout(() => this.emit('update.ready', { version: '0.2.0', waitingForCall: false, notes: null }), options.updateAfterMs),
      );
    }
  }

  dispose(): void {
    this.timers.forEach((t) => clearTimeout(t as ReturnType<typeof setTimeout>));
    this.pendingJoins.forEach((t) => clearTimeout(t));
  }

  // ---- events --------------------------------------------------------------

  on<E extends CoreEventName>(event: E, handler: (payload: CoreEvents[E]) => void): Unsubscribe {
    let set = this.listeners.get(event);
    if (!set) this.listeners.set(event, (set = new Set()));
    set.add(handler as (p: unknown) => void);
    // Like the shell's core.status, which every listener gets, also late ones.
    const stunUrl = this.options.stunUrl;
    const voiceP2p = this.options.voiceP2p;
    if (event === 'core.status' && (stunUrl !== undefined || voiceP2p)) {
      const status = { state: 'up', ...(stunUrl !== undefined ? { stunUrl } : {}), ...(voiceP2p ? { voiceP2p: true } : {}) };
      this.timers.push(setTimeout(() => set!.has(handler as (p: unknown) => void) && (handler as (p: unknown) => void)(status), 0));
    }
    return () => set!.delete(handler as (p: unknown) => void);
  }

  private emit<E extends CoreEventName>(event: E, payload: CoreEvents[E]): void {
    this.listeners.get(event)?.forEach((h) => h(payload));
  }

  private wait(ms: number): Promise<void> {
    const d = ms * this.speed;
    return d <= 0 ? Promise.resolve() : new Promise((r) => setTimeout(r, d));
  }

  private later(ms: number, fn: () => void): void {
    const d = ms * this.speed;
    if (d <= 0) queueMicrotask(fn);
    else setTimeout(fn, d);
  }

  // ---- persistence ---------------------------------------------------------

  private load(): void {
    if (this.options.demo) {
      this.persisted = {
        identity: this.makeIdentity('me-demo', { locale: 'he', country: 'IL', birthDate: '1998-04-12' }),
        createdServers: [],
        joinedDemo: false,
        demo: true,
      };
      this.persisted.identity.displayName = 'מורן';
      this.persisted.identity.recoveryChecked = !this.options.demoUnchecked;
    } else {
      try {
        const raw = this.options.storage?.getItem(STORAGE_KEY);
        if (raw) this.persisted = JSON.parse(raw) as Persisted;
        // Older builds stored the words; drop them.
        if (this.persisted && 'words' in this.persisted) {
          delete (this.persisted as Partial<Persisted> & { words?: unknown }).words;
          this.options.storage?.setItem(STORAGE_KEY, JSON.stringify(this.persisted));
        }
      } catch {
        this.persisted = null;
      }
    }
    if (!this.persisted) return;
    this.identity = this.persisted.identity;
    this.words = this.makeWords(this.identity.id);
    if (this.persisted.demo) DEMO_SERVERS.forEach((s) => this.addSeed(s));
    if (this.persisted.demo && this.options.hostile) this.addHostile(DEMO_SERVERS[0].id);
    if (this.persisted.demo && this.options.bidi) this.addBidi(DEMO_SERVERS[0].id);
    if (this.persisted.joinedDemo) this.addSeed(JOINABLE_SERVER);
    for (const s of this.persisted.createdServers) this.addOwnServer(s.id, s.name, s.ageRestriction, s.inviteLink);
  }

  private save(): void {
    if (!this.persisted || this.options.demo) return;
    this.persisted.identity = this.identity!;
    this.options.storage?.setItem(STORAGE_KEY, JSON.stringify(this.persisted));
  }

  private makeIdentity(id: string, input: NewIdentityInput): Identity {
    return {
      id,
      shortCode: shortCodeFor(id),
      displayName: '',
      avatarColor: AVATAR_COLORS[hashString(id) % AVATAR_COLORS.length],
      country: input.country,
      birthDate: input.birthDate,
      recoveryChecked: false,
    };
  }

  private makeWords(seed: string): string[] {
    // No repeats, so the demo grid never looks broken (BIP39 itself allows them).
    let h = hashString(seed);
    const out: string[] = [];
    for (let i = 0; out.length < 12; i++) {
      h = hash(h + i + 1);
      const w = WORDS[h % WORDS.length];
      if (!out.includes(w)) out.push(w);
    }
    return out;
  }

  // ---- seeding -------------------------------------------------------------

  /**
   * Hostile input for the security demo: look-alike and role names, invisible
   * and "zalgo" names, a colour that tries to load a remote image, and messages
   * with markup, direction overrides and huge sizes. The UI must show all of it
   * as harmless text.
   */
  private addHostile(serverId: Id): void {
    const s = this.servers.get(serverId)!;
    const owner = s.members.find((m) => m.isOwner)!;
    const RLO = String.fromCharCode(0x202e);
    const names = [
      owner.displayName.replace('ר', 'ד'), // מורן -> מודן
      `${String.fromCharCode(0x391)}dmin`, // Greek capital Alpha
      String.fromCharCode(0x3164), // a "blank" Hangul filler
      `Z${String.fromCharCode(0x336).repeat(60)}oe${RLO}`,
    ];
    const added: Member[] = names.map((displayName, i) => ({
      id: `u-hostile-${i}`,
      serverId,
      displayName,
      shortCode: shortCodeFor(`u-hostile-${i}`),
      avatarColor: i === 3 ? 'url(https://tracker.invalid/p.png)' : AVATAR_COLORS[i],
      presence: 'online',
      isOwner: false,
    }));
    s.members.push(...added);
    const ch = s.channels[0];
    ch.memberIds.push(...added.map((m) => m.id));
    // Tallest first, so the short ones are what the chat opens on.
    const bodies = [
      'line\n'.repeat(2000),
      `${'A'.repeat(30)} ${'x'.repeat(200_000)}`,
      `invoice_${RLO}fdp.exe`,
      '<img src=x onerror="alert(1)"> <a href="javascript:alert(1)">click</a> **bold** [link](javascript:alert(1))',
    ];
    bodies.forEach((body, i) => {
      const index = this.count(ch);
      ch.appendedCount++;
      ch.overrides.set(index, {
        id: this.messageId(ch.channel.id, index),
        channelId: ch.channel.id,
        index,
        authorId: added[i].id,
        body,
        createdAt: Date.now() - (bodies.length - i) * 60_000,
      });
    });
  }

  /**
   * The test table of docs/ux/specs/B17-mixed-direction.md §2, as messages:
   * Hebrew that starts with English, links, mentions, an explicit RLM, a tie
   * and two paragraphs in different directions.
   */
  private addBidi(serverId: Id): void {
    const s = this.servers.get(serverId)!;
    const ch = s.channels[0];
    const RLM = String.fromCharCode(0x200f);
    const bodies = [
      'lol זה היה מטורף',
      'GG על המשחק אתמול, 3:1 לנו!',
      '@Itamar תבדוק את ה-patch החדש',
      'version 2.4.1 fixed the crash',
      '🎉🎉',
      '3:1',
      'https://youtu.be/abcdefg תראו את זה',
      `${RLM}ok`,
      'שלום לכולם\nnpm run build',
    ];
    bodies.forEach((body, i) => {
      const index = this.count(ch);
      ch.appendedCount++;
      ch.overrides.set(index, {
        id: this.messageId(ch.channel.id, index),
        channelId: ch.channel.id,
        index,
        authorId: ch.memberIds[i % ch.memberIds.length],
        body,
        createdAt: Date.now() - (bodies.length - i) * 60_000,
      });
    });
  }

  private personId(i: number): Id {
    return `u-${i}`;
  }

  private addSeed(seed: ServerSeed): void {
    const me = this.identity!;
    const members: Member[] = [
      {
        id: me.id,
        serverId: seed.id,
        displayName: me.displayName,
        shortCode: me.shortCode,
        avatarColor: me.avatarColor,
        presence: 'online',
        isOwner: seed.owner === -1,
      },
    ];
    const offset = hashString(seed.id) % PEOPLE.length;
    for (let k = 0; k < seed.members; k++) {
      const p = (offset + k) % PEOPLE.length;
      members.push({
        id: this.personId(p),
        serverId: seed.id,
        displayName: PEOPLE[p],
        shortCode: shortCodeFor(this.personId(p)),
        avatarColor: AVATAR_COLORS[p % AVATAR_COLORS.length],
        presence: k < seed.online ? 'online' : 'offline',
        // A few on the same network, the rest through the relay (demo only).
        connection: k < seed.online ? (k % 3 === 0 ? 'direct' : 'relay') : null,
        isOwner: seed.owner === p,
      });
    }
    const summary: ServerSummary = {
      id: seed.id,
      name: seed.name,
      initials: initialsOf(seed.name),
      color: seed.color,
      ageRestriction: seed.ageRestriction,
      ownerId: seed.owner === -1 ? me.id : this.personId(seed.owner),
      inviteLink: `mvp://join/${seed.id.slice(2)}-${shortCodeFor(seed.id).toLowerCase()}`,
      unread: false,
      mentions: 0,
    };
    const state: ServerState = { summary, members, channels: [] };
    const now = Date.now();
    seed.channels.forEach((c, ci) => {
      const ch: ChannelState = {
        channel: { id: c.id, serverId: seed.id, name: c.name, adult: !!c.adult, isDefault: ci === 0, unread: false, mentions: 0, ...(c.topic ? { topic: c.topic } : {}) },
        baseCount: c.count,
        baseStart: now - 3_600_000 - c.count * this.gapMs,
        seedOffset: hashString(c.id),
        memberIds: members.slice(1).map((m) => m.id),
        overrides: new Map(),
        appendedCount: 0,
      };
      // A little unread state so the badges show up in the demo.
      // G-21: where the unread start, as the core reports it (12 here, 300 in #clips).
      const unreadFrom = (n: number) => ({ unread: true, unreadCount: n, firstUnreadIndex: Math.max(0, c.count - n) });
      if (ci === 1) ch.channel = { ...ch.channel, ...unreadFrom(12) };
      if (ci === 2 && seed.id === 's-gamers') {
        ch.channel = { ...ch.channel, ...unreadFrom(300), mentions: 2 };
      }
      state.channels.push(ch);
      this.channelIndex.set(c.id, ch);
    });
    this.servers.set(seed.id, state);
    this.refreshServerUnread(state);
    if (this.options.closedServer && seed.name === 'Minecraft IL') state.summary = { ...state.summary, closed: true };
  }

  private addOwnServer(id: Id, name: string, ageRestriction: AgeRestriction, inviteLink: string): ServerState {
    const me = this.identity!;
    const state: ServerState = {
      summary: {
        id,
        name,
        initials: initialsOf(name),
        color: AVATAR_COLORS[hashString(id) % AVATAR_COLORS.length],
        ageRestriction,
        ownerId: me.id,
        inviteLink,
        unread: false,
        mentions: 0,
      },
      members: [
        {
          id: me.id,
          serverId: id,
          displayName: me.displayName,
          shortCode: me.shortCode,
          avatarColor: me.avatarColor,
          presence: 'online',
          isOwner: true,
        },
      ],
      channels: [],
    };
    const ch: ChannelState = {
      channel: { id: `${id}-general`, serverId: id, name: 'general', adult: false, isDefault: true, unread: false, mentions: 0 },
      baseCount: 0,
      baseStart: Date.now(),
      seedOffset: 0,
      memberIds: [],
      overrides: new Map(),
      appendedCount: 0,
    };
    state.channels.push(ch);
    this.channelIndex.set(ch.channel.id, ch);
    this.servers.set(id, state);
    return state;
  }

  private refreshServerUnread(s: ServerState): void {
    s.summary = {
      ...s.summary,
      unread: s.channels.some((c) => c.channel.unread),
      mentions: s.channels.reduce((n, c) => n + c.channel.mentions, 0),
    };
  }

  // ---- messages ------------------------------------------------------------

  private messageId(channelId: Id, index: number): Id {
    return `${channelId}#${index}`;
  }

  private parseId(id: Id): { ch: ChannelState; index: number } {
    const at = id.lastIndexOf('#');
    const ch = this.channelIndex.get(id.slice(0, at));
    if (!ch) throw err({ code: 'not-found' });
    return { ch, index: Number(id.slice(at + 1)) };
  }

  private count(ch: ChannelState): number {
    return ch.baseCount + ch.appendedCount;
  }

  private generated(ch: ChannelState, index: number): Message {
    const h = hash(index + ch.seedOffset);
    const authorId = ch.memberIds.length ? ch.memberIds[h % ch.memberIds.length] : this.identity!.id;
    const body = BODIES[hash(h) % BODIES.length];
    const msg: Message = {
      id: this.messageId(ch.channel.id, index),
      channelId: ch.channel.id,
      index,
      authorId,
      body,
      createdAt: ch.baseStart + index * this.gapMs + (h % 20_000),
    };
    if (index > 3 && h % 11 === 0) {
      const target = index - 1 - (h % 3);
      const t = this.messageAt(ch, target);
      msg.replyTo = { id: t.id, index: target, authorId: t.authorId, excerpt: t.deleted ? '' : t.body.slice(0, 80) };
    }
    if (h % 17 === 0) msg.editedAt = msg.createdAt + 60_000;
    if (h % 401 === 0) msg.mentionsMe = true;
    return msg;
  }

  /** Mock only (core #527): turn a message into a placeholder, or open it again (kind null). */
  simulateUnreadable(channelId: Id, index: number, kind: 'no-key' | 'untrusted' | null): void {
    const ch = this.channelIndex.get(channelId);
    if (!ch) return;
    const m = this.generated(ch, index);
    if (kind === null) {
      ch.overrides.delete(index);
      this.emit('message.updated', m);
      return;
    }
    const { reactions: _r, mentions: _m, replyTo: _t, sendState: _s, ...rest } = m;
    this.put(ch, { ...rest, body: '', unreadable: kind, ...(kind === 'untrusted' ? { authorId: '' } : {}) }, false);
  }

  private messageAt(ch: ChannelState, index: number): Message {
    return ch.overrides.get(index) ?? this.generated(ch, index);
  }

  private put(ch: ChannelState, msg: Message, isNew: boolean): void {
    ch.overrides.set(msg.index, msg);
    this.emit(isNew ? 'message.added' : 'message.updated', msg);
  }

  private serverOf(ch: ChannelState): ServerState {
    return this.servers.get(ch.channel.serverId)!;
  }

  private someoneOnline(s: ServerState): boolean {
    return s.members.some((m) => m.id !== this.identity?.id && m.presence === 'online');
  }

  /**
   * #288: a message held for its key. It is listed at once as `pending-…`; then
   * the key comes (the real message replaces it) or, after the wait (2 minutes
   * in the core, ~2 s here), it fails with a rekey-waiting notice.
   */
  private heldSeq = 0;

  private sendHeld(ch: ChannelState, index: number, body: string): Message {
    const held: Message = {
      id: `pending-${(++this.heldSeq).toString(16).padStart(16, '0')}`,
      channelId: ch.channel.id,
      index,
      authorId: this.identity!.id,
      body,
      createdAt: Date.now(),
      sendState: 'pending',
    };
    this.put(ch, held, true);
    if (this.options.keyPending === 'wait') return held;
    if (this.options.keyPending === 'fail') {
      this.later(2000, () => {
        this.put(ch, { ...held, sendState: 'failed' }, false);
        this.emit('notice', { kind: 'rekey-waiting', serverId: ch.channel.serverId });
      });
    } else {
      this.later(900, () => {
        const real: Message = { ...held, id: this.messageId(ch.channel.id, index), sendState: 'sent' };
        ch.overrides.set(index, real);
        this.emit('message.updated', { ...real, replaces: held.id });
        this.later(700, () => this.put(ch, { ...real, sendState: 'received' }, false));
      });
    }
    return held;
  }

  /** Walks a local message through pending → sent → received. */
  private deliver(ch: ChannelState, index: number): void {
    const s = this.serverOf(ch);
    if (!this.someoneOnline(s)) return; // stays pending until someone connects
    this.later(250, () => {
      const m = ch.overrides.get(index);
      if (!m || m.sendState !== 'pending') return;
      this.put(ch, { ...m, sendState: 'sent' }, false);
      this.later(700, () => {
        const m2 = ch.overrides.get(index);
        if (m2 && m2.sendState === 'sent') this.put(ch, { ...m2, sendState: 'received' }, false);
      });
    });
  }

  // ---- identity ------------------------------------------------------------

  async getIdentity(): Promise<Identity | null> {
    return this.identity;
  }

  async createIdentity(input: NewIdentityInput): Promise<{ identity: Identity; words: string[] }> {
    const id = `me-${Date.now().toString(36)}`;
    const steps: CoreEvents['identity.progress'][] = [
      { step: 'keys', percent: 25 },
      { step: 'storage', percent: 55 },
      { step: 'encryption', percent: 85 },
      { step: 'done', percent: 100 },
    ];
    for (const s of steps) {
      await this.wait(450);
      this.emit('identity.progress', s);
    }
    this.identity = this.makeIdentity(id, input);
    this.words = this.makeWords(id);
    this.persisted = { identity: this.identity, createdServers: [], joinedDemo: false, demo: false };
    this.save();
    return { identity: this.identity, words: [...this.words] };
  }

  async getRecoveryChallenge(): Promise<{ positions: number[] }> {
    if (this.challenge?.burned) throw err({ code: 'too-many-attempts' });
    if (!this.challenge) {
      const all = Array.from({ length: 12 }, (_, i) => i + 1);
      for (let i = all.length - 1; i > 0; i--) {
        const j = Math.floor(Math.random() * (i + 1));
        [all[i], all[j]] = [all[j], all[i]];
      }
      this.challenge = { positions: all.slice(0, 3).sort((a, b) => a - b), failures: 0, burned: false };
    }
    return { positions: [...this.challenge.positions] };
  }

  async checkRecoveryWords(answers: Record<number, string>): Promise<RecoveryCheckResult> {
    await this.wait(150);
    const c = this.challenge;
    if (c?.burned) throw err({ code: 'too-many-attempts' });
    const given = Object.keys(answers).map(Number).sort((a, b) => a - b);
    if (!c || given.join() !== c.positions.join()) throw err({ code: 'not-allowed' });
    const wrong = c.positions.filter((p) => this.words[p - 1] !== (answers[p] ?? '').trim().toLowerCase());
    if (wrong.length) {
      // The 5th failure locks at once, so nobody types the words a 6th time to find out.
      if (++c.failures >= MAX_CHECK_FAILURES) {
        c.burned = true;
        throw err({ code: 'too-many-attempts' });
      }
      return { ok: false, wrong };
    }
    this.challenge = null;
    if (this.identity) {
      this.identity = { ...this.identity, recoveryChecked: true };
      this.save();
      this.emit('identity.changed', this.identity);
    }
    return { ok: true };
  }

  async getRecoveryWords(): Promise<string[]> {
    if (this.options.wordsError) throw err({ code: 'not-found' });
    // The real core asks for OS authentication here; success lifts a burned challenge.
    if (this.challenge?.burned) this.challenge = null;
    return [...this.words];
  }

  async restoreIdentity(words: string[], input?: NewIdentityInput): Promise<Identity> {
    await this.wait(600);
    const clean = words.map((w) => w.trim().toLowerCase());
    const bad = clean.flatMap((w, i) => (WORDS.includes(w) ? [] : [i + 1]));
    if (clean.length !== 12 || bad.length) throw err({ code: 'invalid-words', positions: bad });
    const id = `me-${hashString(clean.join(' ')).toString(36)}`;
    this.identity = {
      ...this.makeIdentity(id, input ?? { locale: 'he', country: 'IL', birthDate: '1995-01-01' }),
      displayName: '',
      recoveryChecked: true,
    };
    this.words = clean;
    this.persisted = { identity: this.identity, createdServers: [], joinedDemo: false, demo: false };
    this.save();
    this.playRestore();
    return this.identity;
  }

  // ---- device link (device-link-slice.md) ---------------------------------------

  private deviceLinkCode: string | null = null;
  private approval: DeviceApproval | null = null;

  async startDeviceLink(): Promise<DeviceLinkOffer> {
    await this.wait(100);
    const code = 'K7QX2MZRF4';
    this.deviceLinkCode = code;
    this.deviceLinkConfirmed = false;
    const expiresAt = Date.now() + 5 * 60_000;
    this.emit('deviceLink.state', { state: 'waiting' });
    const then = this.options.deviceLink;
    if (then) {
      setTimeout(() => {
        if (this.deviceLinkCode !== code) return;
        if (then === 'confirm') this.emit('deviceLink.state', { state: 'confirm', sas: '482913' });
        else this.emit('deviceLink.state', { state: then, ...(then === 'failed' ? { reason: 'network' as const } : {}) });
      }, 50);
    }
    return { qr: `mvs-link:v1:${code.toLowerCase()}:demo`, code, expiresAt };
  }

  private deviceLinkConfirmed = false;

  async confirmDeviceLink(match: boolean): Promise<null> {
    await this.wait(100);
    if (!this.deviceLinkCode) throw err({ code: 'not-found' });
    this.deviceLinkConfirmed = match;
    if (!match) {
      this.deviceLinkCode = null;
      this.emit('deviceLink.state', { state: 'failed', reason: 'refused' });
    }
    return null;
  }

  /** Mock only: a device was linked to this account elsewhere. */
  simulateDeviceAdded(label: string, at = Date.now()): void {
    this.emit('account.deviceAdded', { at, ...(label ? { label } : {}) });
  }

  async ackDeviceNotice(): Promise<null> {
    return null;
  }

  async cancelDeviceLink(): Promise<null> {
    this.deviceLinkCode = null;
    return null;
  }

  /**
   * Mock only, for tests and demos: the other device's side of a link. "confirm"
   * shows the digits; "done" signs this device in as a linked account.
   */
  simulateDeviceLink(state: 'confirm' | 'done' | 'expired' | 'failed', reason?: 'refused' | 'network' | 'timeout' | 'keyring' | 'restore'): void {
    if (state === 'done') {
      // As the core: nothing is applied before this device confirmed the digits.
      if (!this.deviceLinkConfirmed) return;
      this.identity = { ...this.makeIdentity('me-linked', { locale: 'he', country: 'IL', birthDate: '1998-04-12' }), displayName: 'מורן', recoveryChecked: true };
      this.persisted = { identity: this.identity, createdServers: [], joinedDemo: false, demo: false };
      this.save();
      this.emit('deviceLink.state', { state: 'done' });
      this.emit('identity.changed', this.identity);
      this.playRestore();
      return;
    }
    this.emit('deviceLink.state', { state, ...(state === 'confirm' ? { sas: '482913' } : {}), ...(reason ? { reason } : {}) });
  }

  async beginDeviceApproval(qrOrCode: string): Promise<DeviceApproval> {
    await this.wait(300);
    const code = qrOrCode.trim().toUpperCase().replace(/[\s-]/g, '');
    // Demo: any well-formed code reaches a device, except "ZZZZZZZZZZ" (expired).
    if (!/^[A-Z2-7]{10}$/.test(code) && !qrOrCode.startsWith('mvs-link:v1:')) throw err({ code: 'not-found' });
    if (code === 'ZZZZZZZZZZ') throw err({ code: 'not-found' });
    if (code === 'RRRRRRRRRR') throw err({ code: 'rate-limited' });
    if (code === 'LLLLLLLLLL') throw err({ code: 'locked-out' });
    this.approval = { sas: '482913', expiresAt: Date.now() + 5 * 60_000 };
    return this.approval;
  }

  async confirmDeviceApproval(_approve: boolean): Promise<null> {
    await this.wait(200);
    if (!this.approval) throw err({ code: 'bad-request' });
    this.approval = null;
    return null;
  }

  // ---- G-30: links to a message -------------------------------------------------

  async locateMessage(serverId: Id, channelId: Id, messageId: Id): Promise<{ index: number }> {
    // One answer for all I can't see (SL R1): not a member, a hidden or missing channel, a mismatch.
    if (!this.servers.has(serverId)) throw err({ code: 'not-found' });
    const ch = this.channelIndex.get(channelId);
    if (!ch || ch.channel.serverId !== serverId) throw err({ code: 'not-found' });
    const at = messageId.lastIndexOf('#');
    const index = Number(messageId.slice(at + 1));
    if (at < 0 || messageId.slice(0, at) !== channelId || !Number.isInteger(index) || index < 0 || index >= this.count(ch)) {
      throw err({ code: 'not-found' });
    }
    return { index };
  }

  /** Mock only: as if the OS opened an mvs://m/… link. */
  simulateMessageLink(serverId: Id, channelId: Id, messageId: Id): void {
    this.emit('link.message', { serverId, channelId, messageId });
  }

  // ---- G-91: servers coming back after a restore ---------------------------------

  private serverRestore: ServerRestore = { state: 'none', found: 0, waiting: 0 };

  async getServerRestore(): Promise<ServerRestore> {
    return { ...this.serverRestore };
  }

  /** Mock only: set the restore progress (and announce it). */
  simulateServerRestore(next: ServerRestore): void {
    this.serverRestore = next;
    this.emit('serverRestore.changed', { ...next });
  }

  /** After a restore or a device link: searching, then 3 found with 2 waiting, then done. */
  private playRestore(): void {
    const hold = this.options.restore;
    const states: ServerRestore[] = [
      { state: 'searching', found: 0, waiting: 0 },
      { state: 'waiting', found: 3, waiting: 2 },
      { state: 'done', found: 3, waiting: 0 },
    ];
    const last = hold ? states.findIndex((s) => s.state === hold) : states.length - 1;
    states.slice(0, last + 1).forEach((s, i) => this.timers.push(setTimeout(() => this.simulateServerRestore(s), i === 0 ? 0 : i * 1500)));
  }

  async signOut(words?: string[], withoutWords?: boolean): Promise<null> {
    await this.wait(300);
    if (!this.identity) throw err({ code: 'not-found' });
    if (words) {
      const clean = words.map((w) => w.trim().toLowerCase());
      const bad = clean.flatMap((w, i) => (WORDS.includes(w) ? [] : [i + 1]));
      if (clean.length !== 12 || bad.length) throw err({ code: 'invalid-words', positions: bad });
      if (clean.join(' ') !== this.words.join(' ')) throw err({ code: 'not-allowed' });
    } else if (withoutWords !== true) throw err({ code: 'bad-request' });
    if (this.options.signOutKeyring) throw err({ code: 'keyring-unavailable' }); // nothing changed
    this.leaveCall();
    this.identity = null;
    this.words = [];
    this.persisted = null;
    this.servers.clear();
    this.channelIndex.clear();
    this.options.storage?.removeItem(STORAGE_KEY);
    return null;
  }

  async updateProfile(input: ProfileInput): Promise<Identity> {
    if (!this.identity) throw err({ code: 'not-found' });
    await this.wait(150);
    if (this.options.profileError) throw err({ code: 'internal' });
    // Like the core: every field is replaced (no avatar or bio = removed).
    const color = input.color === undefined ? this.identity.color : input.color || undefined;
    this.identity = { ...this.identity, displayName: input.displayName, bio: input.bio, avatarDataUrl: input.avatarDataUrl, color };
    const small = input.avatarSmall === undefined ? undefined : input.avatarSmall || null;
    for (const s of this.servers.values()) {
      s.members = s.members.map((m) =>
        m.id === this.identity!.id
          ? { ...m, displayName: input.displayName, bio: input.bio, color, ...(small === undefined ? {} : { avatarDataUrl: small ?? undefined }) }
          : m,
      );
      this.emit('members.changed', { serverId: s.summary.id, members: s.members });
    }
    try {
      this.save();
    } catch {
      throw err({ code: 'internal' }); // e.g. storage full (QA-03): say so, don't hang
    }
    this.emit('identity.changed', this.identity);
    return this.identity;
  }

  // ---- servers -------------------------------------------------------------

  async listServers(): Promise<ServerSummary[]> {
    return [...this.servers.values()].map((s) => s.summary);
  }

  async listChannels(serverId: Id): Promise<Channel[]> {
    const s = this.servers.get(serverId);
    if (!s) throw err({ code: 'not-found' });
    return s.channels.map((c) => c.channel);
  }

  // ---- channels (B11c, owner only) ----------------------------------------------

  private ownedServer(serverId: Id): ServerState {
    const s = this.servers.get(serverId);
    if (!s) throw err({ code: 'not-found' });
    if (s.summary.ownerId !== this.identity?.id) throw err({ code: 'not-allowed' });
    return s;
  }

  /** The core's channel-name rule: spaces become '-', runs of '-' collapse. */
  private channelName(s: ServerState, raw: string, except?: Id): string {
    const name = normalizeChannelName(raw);
    if (!name || /[\u0000-\u001f\u200b-\u200f\u202a-\u202e\u2066-\u2069]/.test(name)) throw err({ code: 'bad-request' });
    if (s.channels.some((c) => c.channel.id !== except && c.channel.name === name)) throw err({ code: 'name-taken' });
    return name;
  }

  async createChannel(serverId: Id, input: { name: string; adult: boolean }): Promise<Channel> {
    await this.wait(200);
    const s = this.ownedServer(serverId);
    const name = this.channelName(s, input.name);
    const id = `${serverId}-c${Date.now().toString(36)}${s.channels.length}`;
    const ch: ChannelState = {
      channel: { id, serverId, name, adult: input.adult === true, isDefault: false, unread: false, mentions: 0 },
      baseCount: 0,
      baseStart: Date.now(),
      seedOffset: 0,
      memberIds: s.members.filter((m) => m.id !== this.identity!.id).map((m) => m.id),
      overrides: new Map(),
      appendedCount: 0,
    };
    s.channels.push(ch);
    this.channelIndex.set(id, ch);
    this.emit('channel.added', ch.channel);
    return ch.channel;
  }

  async moveChannel(serverId: Id, channelId: Id, before?: Id, after?: Id): Promise<Channel[]> {
    await this.wait(80);
    const s = this.servers.get(serverId);
    if (!s) throw err({ code: 'not-found' });
    if (s.summary.ownerId !== this.identity?.id || s.summary.closed) throw err({ code: 'not-allowed' });
    const from = s.channels.findIndex((c) => c.channel.id === channelId);
    if (from < 0) throw err({ code: 'not-found' });
    const moving = s.channels[from];
    const rest = s.channels.filter((c) => c !== moving);
    const at = before ? rest.findIndex((c) => c.channel.id === before) : after ? rest.findIndex((c) => c.channel.id === after) + 1 : rest.length;
    if ((before || after) && at < 0 + (after ? 1 : 0)) throw err({ code: 'bad-request' });
    rest.splice(at, 0, moving);
    s.channels = rest;
    // Like the core's rebalance: short evenly spread keys, none ending in 0.
    const digits = '123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz';
    s.channels.forEach((c, i) => {
      c.channel = { ...c.channel, position: digits[Math.min(i * 2, digits.length - 1)] + (i * 2 >= digits.length ? 'z'.repeat(1 + i) : '') };
      this.emit('channel.updated', c.channel);
    });
    return s.channels.map((c) => c.channel);
  }

  async updateChannel(channelId: Id, input: { name?: string; adult?: boolean }): Promise<Channel> {
    await this.wait(200);
    const ch = this.channelIndex.get(channelId);
    if (!ch) throw err({ code: 'not-found' });
    const s = this.ownedServer(ch.channel.serverId);
    const name = input.name === undefined ? ch.channel.name : this.channelName(s, input.name, channelId);
    ch.channel = { ...ch.channel, name, adult: input.adult ?? ch.channel.adult };
    this.emit('channel.updated', ch.channel);
    return ch.channel;
  }

  /** G-14: the core's rules: owner (admins in the real core), one line, 256 code points; empty clears. */
  async setChannelTopic(channelId: Id, topic: string): Promise<Channel> {
    await this.wait(200);
    const ch = this.channelIndex.get(channelId);
    if (!ch) throw err({ code: 'not-found' });
    this.ownedServer(ch.channel.serverId);
    const t = topic.trim();
    if ([...t].length > 256 || new TextEncoder().encode(t).length > 1024 || /[\u0000-\u001f\u007f\u2028\u2029]/.test(t)) {
      throw err({ code: 'bad-request' });
    }
    if ((ch.channel.topic ?? '') === t) return ch.channel;
    const { topic: _old, ...rest } = ch.channel;
    ch.channel = t ? { ...rest, topic: t } : rest;
    this.emit('channel.updated', ch.channel);
    return ch.channel;
  }

  async deleteChannel(channelId: Id): Promise<void> {
    await this.wait(200);
    const ch = this.channelIndex.get(channelId);
    if (!ch) throw err({ code: 'not-found' });
    const s = this.ownedServer(ch.channel.serverId);
    if (ch.channel.isDefault) throw err({ code: 'not-allowed' });
    s.channels = s.channels.filter((c) => c !== ch);
    this.channelIndex.delete(channelId);
    this.emit('channel.removed', { serverId: s.summary.id, channelId, name: ch.channel.name });
  }

  async listMembers(serverId: Id): Promise<Member[]> {
    const s = this.servers.get(serverId);
    if (!s) throw err({ code: 'not-found' });
    return s.members;
  }

  async createServer(input: { name: string; ageRestriction: AgeRestriction }): Promise<ServerSummary> {
    if (!this.identity?.recoveryChecked) throw err({ code: 'recovery-check-required' });
    await this.wait(300);
    const id = `s-${Date.now().toString(36)}`;
    const link = `mvp://join/${id.slice(2)}-${shortCodeFor(id).toLowerCase()}`;
    const s = this.addOwnServer(id, input.name.trim(), input.ageRestriction, link);
    this.persisted?.createdServers.push({ id, name: s.summary.name, ageRestriction: input.ageRestriction, inviteLink: link });
    this.save();
    this.emit('server.added', s.summary);
    return s.summary;
  }

  async joinServer(link: string): Promise<JoinStatus> {
    const clean = link.trim();
    if (!/join\/[\w-]+/i.test(clean)) return { phase: 'invalid', link: clean };
    const searching: JoinStatus = { phase: 'searching', link: clean };
    this.emit('join.status', searching);
    const t = setTimeout(() => {
      this.pendingJoins.delete(clean);
      if (/offline/i.test(clean)) {
        this.emit('join.status', { phase: 'nobody-online', link: clean });
      } else if (/closed/i.test(clean)) {
        // #261: a link with "closed" in it plays a server its owner closed.
        this.emit('join.status', { phase: 'closed', link: clean });
      } else if (/removed/i.test(clean)) {
        // G-53: a link with "removed" in it plays an account the owner removed.
        this.emit('join.status', { phase: 'removed', link: clean });
      } else if (/adult/i.test(clean) && this.ageOf(this.identity!.birthDate) < 18) {
        this.emit('join.status', { phase: 'age-blocked', link: clean, required: '18+' });
      } else {
        if (!this.servers.has(JOINABLE_SERVER.id)) {
          this.addSeed(JOINABLE_SERVER);
          if (this.persisted) this.persisted.joinedDemo = true;
          this.save();
          this.emit('server.added', this.servers.get(JOINABLE_SERVER.id)!.summary);
        }
        this.emit('join.status', { phase: 'joined', link: clean, serverId: JOINABLE_SERVER.id });
      }
    }, 2200 * this.speed);
    this.pendingJoins.set(clean, t);
    return searching;
  }

  async cancelJoin(link: string): Promise<void> {
    const t = this.pendingJoins.get(link.trim());
    if (t) clearTimeout(t);
    this.pendingJoins.delete(link.trim());
  }

  private invitesOf(serverId: Id): (Invite & { link: string; forKey?: Id })[] {
    const s = this.servers.get(serverId);
    if (!s) throw err({ code: 'not-found' });
    if (s.summary.ownerId !== this.identity?.id) throw err({ code: 'not-allowed' });
    let list = this.invites.get(serverId);
    if (!list) {
      list = s.summary.inviteLink
        ? [{ id: 'a'.repeat(64), createdBy: s.summary.ownerId, maxUses: 0, uses: 3, revoked: false, link: s.summary.inviteLink }]
        : [];
      this.invites.set(serverId, list);
    }
    return list;
  }

  /** The server's link names the newest open invite (empty once none is left). */
  private relink(serverId: Id): void {
    const s = this.servers.get(serverId)!;
    // GAP-29: a personal invite is never the server's own link.
    const open = this.invitesOf(serverId).filter((i) => !i.revoked && !i.forKey);
    s.summary = { ...s.summary, inviteLink: open[open.length - 1]?.link ?? '' };
    this.emit('server.updated', s.summary);
  }

  async createInvite(serverId: Id, input?: { expiresMs?: number; maxUses?: number }): Promise<CreatedInvite> {
    const list = this.invitesOf(serverId);
    if (input?.expiresMs !== undefined && input.expiresMs <= Date.now()) throw err({ code: 'bad-request' });
    await this.wait(150);
    const id = Array.from(crypto.getRandomValues(new Uint8Array(32)), (b) => b.toString(16).padStart(2, '0')).join('');
    const link = `mvp://join/${serverId.slice(2)}-${id.slice(0, 8)}`;
    list.push({ id, createdBy: this.identity!.id, expiresAt: input?.expiresMs, maxUses: input?.maxUses ?? 0, uses: 0, revoked: false, link });
    this.relink(serverId);
    return { id, link, expiresAt: input?.expiresMs, maxUses: input?.maxUses };
  }

  /** GAP-29 RA-5: as the core: single use, for that key only, 24 h by default and 72 h at most. */
  async createPersonalInvite(serverId: Id, userId: Id, input?: { expiresMs?: number }): Promise<CreatedInvite> {
    const list = this.invitesOf(serverId);
    const now = Date.now();
    const expiresAt = input?.expiresMs ?? now + 24 * 3600_000;
    if (expiresAt <= now || expiresAt > now + 72 * 3600_000) throw err({ code: 'bad-request' });
    // A key: 64 hex, or the demo's short member ids.
    if (!/^[0-9a-f]{64}$/.test(userId) && !/^[a-z0-9][a-z0-9-]{0,63}$/.test(userId)) throw err({ code: 'bad-request' });
    await this.wait(150);
    const id = Array.from(crypto.getRandomValues(new Uint8Array(32)), (b) => b.toString(16).padStart(2, '0')).join('');
    const link = `mvs://join/${serverId.slice(2)}-${id.slice(0, 8)}`;
    const inv = { id, createdBy: this.identity!.id, expiresAt, maxUses: 1, uses: 0, revoked: false, link, forKey: userId };
    list.push(inv);
    this.relink(serverId);
    const useMs = this.options.personalInviteUseMs;
    if (useMs !== undefined) {
      setTimeout(() => {
        inv.uses = 1;
        this.emit('server.updated', this.servers.get(serverId)!.summary);
      }, useMs);
    }
    return { id, link, expiresAt, maxUses: 1 };
  }

  async listInvites(serverId: Id): Promise<Invite[]> {
    return this.invitesOf(serverId).map(({ link: _link, forKey: _forKey, ...i }) => i);
  }

  async revokeInvite(serverId: Id, inviteId: Id): Promise<void> {
    const inv = this.invitesOf(serverId).find((i) => i.id === inviteId && !i.revoked);
    if (!inv) throw err({ code: 'not-found' });
    await this.wait(150);
    inv.revoked = true;
    this.relink(serverId);
  }
  // ---- server lifecycle (#261) ----------------------------------------------

  /**
   * The rollout gate: with `outdatedMembers`, two members still run an old MVS.
   * 0.7.0 (#706): only rename, close and the age limit still refuse for them;
   * topic, reactions, icon and description work (always-required-update §3.2).
   */
  private outdatedOf(s: ServerState): Id[] {
    if (!this.options.outdatedMembers) return [];
    return s.members.filter((m) => m.id !== this.identity?.id).slice(0, 2).map((m) => m.id);
  }

  private lifecycleGate(s: ServerState): void {
    if (this.outdatedOf(s).length) throw err({ code: 'update-needed' });
  }

  async getUpdateNeeded(serverId: Id, cap?: 'reactions-v1' | 'server-meta-v1'): Promise<Id[]> {
    const s = this.servers.get(serverId);
    if (!s) throw err({ code: 'not-found' });
    // As the core: only cap names it knows.
    if (cap !== undefined && cap !== 'reactions-v1') throw err({ code: 'bad-request' });
    return this.outdatedOf(s);
  }

  /** G-51: as the core (owner here; admins too in the core), with its limits. */
  private lastIconSet = new Map<Id, number>();
  async setServerIcon(serverId: Id, dataUrl: string | null): Promise<ServerSummary> {
    const s = this.servers.get(serverId);
    if (!s) throw err({ code: 'not-found' });
    if (s.summary.ownerId !== this.identity?.id || s.summary.closed) throw err({ code: 'not-allowed' });
    if (dataUrl !== null) {
      if (!/^data:image\/(?:png|webp);base64,[A-Za-z0-9+/]+={0,2}$/.test(dataUrl) || dataUrl.length > 11_000) throw err({ code: 'bad-request' });
      const last = this.lastIconSet.get(serverId) ?? 0;
      if (this.options.serverIconRateLimited || Date.now() - last < 10 * 60_000) throw err({ code: 'rate-limited' });
    }
    await this.wait(150);
    if (dataUrl !== null) this.lastIconSet.set(serverId, Date.now());
    const { iconDataUrl: _old, ...rest } = s.summary;
    s.summary = dataUrl === null ? rest : { ...rest, iconDataUrl: dataUrl };
    this.emit('server.updated', s.summary);
    return s.summary;
  }

  async setServerDescription(serverId: Id, description: string): Promise<ServerSummary> {
    const s = this.servers.get(serverId);
    if (!s) throw err({ code: 'not-found' });
    if (s.summary.ownerId !== this.identity?.id || s.summary.closed) throw err({ code: 'not-allowed' });
    const text = description.trim();
    const lines = text.split('\n');
    if (
      [...text].length > 500 ||
      lines.length > 5 ||
      /[\r\u2028\u2029]/.test(text) ||
      lines.some((l) => l !== l.trimEnd()) ||
      /\n\n\n/.test(text)
    ) {
      throw err({ code: 'bad-request' });
    }
    await this.wait(150);
    const { description: _old, ...rest } = s.summary;
    s.summary = text ? { ...rest, description: text } : rest;
    this.emit('server.updated', s.summary);
    return s.summary;
  }

  async renameServer(serverId: Id, name: string): Promise<ServerSummary> {
    const s = this.servers.get(serverId);
    if (!s) throw err({ code: 'not-found' });
    if (s.summary.ownerId !== this.identity?.id || s.summary.closed) throw err({ code: 'not-allowed' });
    const clean = name.trim();
    // As the core: 1–100 code points, no bidi, control or zero-width characters.
    if (!clean || [...clean].length > 100 || /[\u0000-\u001f\u007f-\u009f\u200b-\u200f\u202a-\u202e\u2066-\u2069\ufeff]/.test(clean)) {
      throw err({ code: 'bad-request' });
    }
    this.lifecycleGate(s);
    await this.wait(150);
    s.summary = { ...s.summary, name: clean, initials: initialsOf(clean) };
    this.emit('server.updated', s.summary);
    return s.summary;
  }

  async setAgeRestriction(serverId: Id, ageRestriction: AgeRestriction): Promise<ServerSummary> {
    const s = this.servers.get(serverId);
    if (!s) throw err({ code: 'not-found' });
    if (s.summary.ownerId !== this.identity?.id || s.summary.closed) throw err({ code: 'not-allowed' });
    if (!['none', '16+', '18+'].includes(ageRestriction)) throw err({ code: 'bad-request' });
    // As the core: the current value signs nothing.
    if (ageRestriction === s.summary.ageRestriction) return s.summary;
    // G-52 (PO, #512): an owner under 18 can't make a server 18+.
    if (ageRestriction === '18+' && this.ageOf(this.identity!.birthDate) < 18) throw err({ code: 'too-young' });
    this.lifecycleGate(s);
    await this.wait(150);
    s.summary = { ...s.summary, ageRestriction };
    // G-52: at 18+ the owner sees who has no 18+ claim (every third other member, as countAgeAffected).
    const me = this.identity?.id;
    let i = 0;
    s.members = s.members.map((m) => {
      const { notAdult: _, ...rest } = m;
      if (m.id === me || ageRestriction !== '18+') return rest;
      return i++ % 3 === 0 ? { ...rest, notAdult: true as const } : rest;
    });
    this.emit('members.changed', { serverId, members: s.members });
    this.emit('server.updated', s.summary);
    return s.summary;
  }

  /** G-52: the demo's members without an 18+ claim (every third other member). */
  async countAgeAffected(serverId: Id, ageRestriction: AgeRestriction): Promise<{ count: number }> {
    const s = this.servers.get(serverId);
    if (!s) throw err({ code: 'not-found' });
    // Owner here; admins too in the core (the mock has no admins).
    if (s.summary.ownerId !== this.identity?.id) throw err({ code: 'not-allowed' });
    if (ageRestriction !== '18+') return { count: 0 };
    return { count: s.members.filter((m) => m.id !== this.identity?.id).filter((_, i) => i % 3 === 0).length };
  }

  /** Relay health (#663): the last tick's snapshot for staff (the relayHealth option, else none); null below admin. */
  async relayHealth(serverId: Id): Promise<RelayHealth | null> {
    const s = this.servers.get(serverId);
    if (!s) throw err({ code: 'not-found' });
    if (s.summary.ownerId !== this.identity?.id) return null;
    if (this.relayHealthBy.has(serverId)) return this.relayHealthBy.get(serverId) ?? null;
    return this.options.relayHealth ?? null;
  }

  private relayHealthBy = new Map<Id, RelayHealth | null>();

  /** Tests: a tick's snapshot for one server; with emit, its 'relayHealth.changed' too. */
  simulateRelayHealth(serverId: Id, health: unknown, emit = true): void {
    this.relayHealthBy.set(serverId, health as RelayHealth | null);
    if (emit) this.emit('relayHealth.changed', { serverId, health: health as RelayHealth | null });
  }

  async leaveServer(serverId: Id): Promise<void> {
    const s = this.servers.get(serverId);
    if (!s) throw err({ code: 'not-found' });
    // A leave is never gated: it always succeeds here (CONFORMANCE).
    if (s.summary.ownerId === this.identity?.id) throw err({ code: 'not-allowed' });
    await this.wait(150);
    this.servers.delete(serverId);
    for (const c of s.channels) this.channelIndex.delete(c.channel.id);
    this.emit('server.removed', { serverId, reason: 'left' });
  }

  async closeServer(serverId: Id): Promise<void> {
    const s = this.servers.get(serverId);
    if (!s) throw err({ code: 'not-found' });
    if (s.summary.ownerId !== this.identity?.id || s.summary.closed) throw err({ code: 'not-allowed' });
    this.lifecycleGate(s);
    await this.wait(200);
    // The 30-day purge (then `server.removed { reason: 'closed' }`) is not simulated.
    s.summary = { ...s.summary, closed: true };
    this.emit('server.closed', { serverId });
    this.emit('server.updated', s.summary);
  }


  private ageOf(birthDate: string): number {
    const [y, m, d] = birthDate.split('-').map(Number);
    const now = new Date();
    let age = now.getFullYear() - y;
    if (now.getMonth() + 1 < m || (now.getMonth() + 1 === m && now.getDate() < d)) age--;
    return age;
  }

  // ---- messages ------------------------------------------------------------

  async getMessageCount(channelId: Id): Promise<number> {
    const ch = this.channelIndex.get(channelId);
    if (!ch) throw err({ code: 'not-found' });
    return this.count(ch);
  }

  async getMessages(channelId: Id, start: number, end: number): Promise<MessageRange> {
    const ch = this.channelIndex.get(channelId);
    if (!ch) throw err({ code: 'not-found' });
    const from = Math.max(0, start);
    const to = Math.min(this.count(ch), end);
    const messages: Message[] = [];
    for (let i = from; i < to; i++) messages.push(this.messageAt(ch, i));
    return { channelId, start: from, messages };
  }

  async sendMessage(channelId: Id, body: string, replyToId?: Id): Promise<Message> {
    const ch = this.channelIndex.get(channelId);
    if (!ch || !this.identity) throw err({ code: 'not-found' });
    if (this.servers.get(ch.channel.serverId)?.summary.closed) throw err({ code: 'not-allowed' });
    const index = this.count(ch);
    ch.appendedCount++;
    if (this.options.keyPending) return this.sendHeld(ch, index, body);
    const memberIds = new Set(this.serverOf(ch).members.map((m) => m.id));
    const mentions = [...new Set([...body.matchAll(/<@([0-9A-Za-z_-]{1,64})>/g)].map((x) => x[1]))].filter((id) => memberIds.has(id));
    const msg: Message = {
      id: this.messageId(channelId, index),
      channelId,
      index,
      authorId: this.identity.id,
      body,
      createdAt: Date.now(),
      sendState: 'pending',
      ...(mentions.length ? { mentions } : {}),
    };
    if (replyToId) {
      const { ch: rch, index: ri } = this.parseId(replyToId);
      const t = this.messageAt(rch, ri);
      msg.replyTo = { id: t.id, index: ri, authorId: t.authorId, excerpt: t.body.slice(0, 80) };
    }
    this.put(ch, msg, true);
    if (body.includes('/fail')) {
      this.later(400, () => this.put(ch, { ...ch.overrides.get(index)!, sendState: 'failed' }, false));
    } else {
      this.deliver(ch, index);
    }
    return msg;
  }

  async editMessage(messageId: Id, body: string): Promise<void> {
    const { ch, index } = this.parseId(messageId);
    const m = this.messageAt(ch, index);
    if (m.authorId !== this.identity?.id) throw err({ code: 'not-allowed' });
    this.put(ch, { ...m, body, editedAt: Date.now() }, false);
  }

  async deleteMessage(messageId: Id): Promise<void> {
    const { ch, index } = this.parseId(messageId);
    const m = this.messageAt(ch, index);
    const s = this.serverOf(ch);
    const mine = m.authorId === this.identity?.id;
    if (!mine && s.summary.ownerId !== this.identity?.id) throw err({ code: 'not-allowed' });
    this.put(ch, { ...m, body: '', deleted: true, replyTo: undefined }, false);
  }

  /** G-26, as the core: the same emoji check, gate and per-author cap (no fold, no rate). */
  async react(messageId: Id, emoji: string, on: boolean): Promise<void> {
    const e = normalizeEmoji(emoji);
    if (e === null) throw err({ code: 'bad-request' });
    const { ch, index } = this.parseId(messageId);
    const m = this.messageAt(ch, index);
    if (m.deleted) throw err({ code: 'not-found' });
    const chips = [...(m.reactions ?? [])];
    const at = chips.findIndex((c) => c.emoji === e);
    if ((at >= 0 && chips[at].mine) === on) return;
    if (on) {
      if (chips.filter((c) => c.mine).length >= 10) throw err({ code: 'bad-request' });
      if (at >= 0) chips[at] = { ...chips[at], count: chips[at].count + 1, mine: true };
      else chips.push({ emoji: e, count: 1, mine: true });
    } else {
      const count = chips[at].count - 1;
      if (count > 0) chips[at] = { ...chips[at], count, mine: false };
      else chips.splice(at, 1);
    }
    this.put(ch, { ...m, reactions: chips.length ? chips : undefined }, false);
  }

  async discardMessage(messageId: Id): Promise<null> {
    for (const ch of this.channelIndex.values()) {
      const at = [...ch.overrides.values()].find((m) => m.id === messageId && /^pending-/.test(m.id))?.index;
      if (at === undefined) continue;
      const later = [...ch.overrides.values()].filter((m) => m.index > at).sort((a, b) => a.index - b.index);
      ch.overrides.delete(at);
      for (const m of later) {
        ch.overrides.delete(m.index);
        const index = m.index - 1;
        ch.overrides.set(index, { ...m, index, id: /^pending-/.test(m.id) ? m.id : this.messageId(ch.channel.id, index) });
      }
      ch.appendedCount--;
      return null;
    }
    throw err({ code: 'not-found' });
  }

  async retryMessage(messageId: Id): Promise<void> {
    const { ch, index } = this.parseId(messageId);
    const m = this.messageAt(ch, index);
    if (m.sendState !== 'failed') return;
    this.put(ch, { ...m, body: m.body.replace('/fail', '').trim() || m.body, sendState: 'pending' }, false);
    this.deliver(ch, index);
  }

  async markRead(channelId: Id): Promise<void> {
    const ch = this.channelIndex.get(channelId);
    if (!ch || (!ch.channel.unread && ch.channel.mentions === 0)) return;
    const { firstUnreadIndex: _first, unreadCount: _n, ...read } = ch.channel;
    ch.channel = { ...read, unread: false, mentions: 0 };
    const s = this.serverOf(ch);
    this.refreshServerUnread(s);
    this.emit('channel.updated', ch.channel);
    this.emit('server.updated', s.summary);
  }

  // ---- safety --------------------------------------------------------------

  async blockUser(rawId: Id): Promise<void> {
    const userId = this.memberIdOf(rawId);
    const now = this.blockedIds().has(userId);
    for (const s of this.servers.values()) {
      if (!s.members.some((m) => m.id === userId)) continue;
      s.members = s.members.map((m) => (m.id === userId ? { ...m, blocked: !now } : m));
      this.emit('members.changed', { serverId: s.summary.id, members: s.members });
    }
    this.emit('blocks.changed', { blocked: this.blockedList() });
  }

  /** G-47: the blocked members of my servers, once each, ordered by id (like the core). */
  private blockedIds(): Map<Id, string> {
    const out = new Map<Id, string>();
    for (const s of this.servers.values()) for (const m of s.members) if (m.blocked && !out.has(m.id)) out.set(m.id, m.displayName);
    return out;
  }

  async listBlocked(): Promise<BlockedUser[]> {
    return this.blockedList();
  }

  /** Like the core, by 64-hex account id (the sanitizer drops anything else). */
  private blockedList(): BlockedUser[] {
    const codes = new Map<Id, string>();
    for (const s of this.servers.values()) for (const m of s.members) codes.set(m.id, m.shortCode);
    return [...this.blockedIds()]
      .map(([id, name]) => [asAccountId(id), name, codes.get(id) ?? ''] as const)
      .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
      .map(([userId, name, shortCode]) => ({ userId, shortCode, ...(name ? { name } : {}) }));
  }

  /** A demo member id, given as itself or as its 64-hex account id. */
  private memberIdOf(id: Id): Id {
    for (const s of this.servers.values()) for (const m of s.members) if (m.id === id || asAccountId(m.id) === id) return m.id;
    return id;
  }

  async setBlocked(rawId: Id, blocked: boolean): Promise<null> {
    const userId = this.memberIdOf(rawId);
    if (userId === this.identity?.id) throw err({ code: 'bad-request' });
    if (this.blockedIds().has(userId) !== blocked) await this.blockUser(userId);
    return null;
  }

  // ---- voice rooms (0.4.3): calls only, no audio in the mock ---------------------

  private call: CallState | null = null;
  /** Each server's live rooms, oldest first. Made on first use. */
  private rooms = new Map<Id, MockRoom[]>();
  private roomSeq = 0;

  /** Demo rooms: the first has two online people (the second muted), or 5 with ?roomFull; the rest 1–3 each. */
  private roomsOf(serverId: Id): MockRoom[] {
    let list = this.rooms.get(serverId);
    if (!list) {
      list = [];
      const others = (this.servers.get(serverId)?.members ?? []).filter((m) => m.id !== this.identity?.id);
      const online = others.filter((m) => m.presence === 'online');
      const pool = [...online, ...others.filter((m) => m.presence !== 'online')];
      const count = Math.min(10, this.options.voiceRooms ?? 1);
      const t0 = Date.now() - 60 * 60_000;
      let next = 0;
      for (let i = 0; i < count; i++) {
        const n = i === 0 ? (this.options.roomFull ? 5 : 2) : 1 + (i % 3);
        const people = pool.slice(next, next + n);
        next += n;
        if (!people.length) break;
        const createdAt = t0 + i * 60_000;
        list.push({
          roomId: `${serverId}-room-${++this.roomSeq}`,
          creatorId: people[0].id,
          createdAt,
          // Demo: the second room has a name of its own.
          ...(i === 1 ? { name: 'גיימינג' } : {}),
          limit: 5,
          members: people.map((m, j) => ({ userId: m.id, muted: j === 1, joinedAt: createdAt + j * 1000 })),
        });
      }
      this.rooms.set(serverId, list);
    }
    return list;
  }

  /** The earliest joined; ties to the smaller id (design §4). */
  private masterOf(r: MockRoom): Id {
    return [...r.members].sort((a, b) => a.joinedAt - b.joinedAt || (a.userId < b.userId ? -1 : 1))[0].userId;
  }

  private view(serverId: Id, r: MockRoom): VoiceRoom {
    return {
      serverId,
      roomId: r.roomId,
      creatorId: r.creatorId,
      createdAt: r.createdAt,
      ...(r.name ? { name: r.name } : {}),
      limit: r.limit,
      masterId: this.masterOf(r),
      members: r.members.map((p) => ({ ...p })),
      ...(this.relayOnly ? { relayOnly: true } : {}),
    };
  }

  private emitRooms(serverId: Id): void {
    // An empty room is gone at once (spec §4).
    const list = this.roomsOf(serverId).filter((r) => r.members.length > 0);
    this.rooms.set(serverId, list);
    this.emit('voice.rooms', { serverId, rooms: list.map((r) => this.view(serverId, r)) });
  }

  private findRoom(roomId: Id): { serverId: Id; room: MockRoom } | null {
    for (const serverId of this.servers.keys()) {
      const room = this.roomsOf(serverId).find((r) => r.roomId === roomId);
      if (room) return { serverId, room };
    }
    return null;
  }

  private emitCall(): void {
    this.emit('call.state', this.call ?? { channelId: '', participants: [], full: false });
  }

  /** The call as seen from the room it is in. */
  private callOf(room: MockRoom): CallState {
    return {
      channelId: room.roomId,
      participants: room.members.map((p) => ({ identity: p.userId, muted: p.muted, ...(p.deafened && p.muted ? { deafened: true } : {}) })),
      full: room.members.length >= room.limit,
    };
  }

  private callRoom(): { serverId: Id; room: MockRoom } | null {
    return this.call ? this.findRoom(this.call.channelId) : null;
  }

  async listVoiceRooms(serverId: Id): Promise<VoiceRoom[]> {
    await this.wait(50);
    if (!this.servers.has(serverId)) throw err({ code: 'not-found' });
    return this.roomsOf(serverId).map((r) => this.view(serverId, r));
  }

  async createVoiceRoom(serverId: Id): Promise<CallState> {
    await this.wait(200);
    // Like the core with G-81 2a: relay-only refuses calls unless B (voiceP2p) is on; then they go over our circuits.
    if (this.relayOnly && !this.options.voiceP2p) throw err({ code: 'relay-only' });
    if (this.options.callError) throw err({ code: this.options.callError });
    if (!this.servers.has(serverId)) throw err({ code: 'not-found' });
    if (this.roomsOf(serverId).length >= 10) throw err({ code: 'room-cap' });
    await this.leaveCall();
    const me = this.identity!.id;
    const now = Date.now();
    const room: MockRoom = {
      roomId: `${serverId}-room-${++this.roomSeq}`,
      creatorId: me,
      createdAt: now,
      limit: 5,
      members: [{ userId: me, muted: false, joinedAt: now }],
    };
    this.roomsOf(serverId).push(room);
    this.emitRooms(serverId);
    this.call = this.callOf(room);
    this.emitCall();
    return this.call;
  }

  async joinCall(channelId: Id): Promise<CallState> {
    await this.wait(200);
    // Like the core with G-81 2a: relay-only refuses calls unless B (voiceP2p) is on; then they go over our circuits.
    if (this.relayOnly && !this.options.voiceP2p) throw err({ code: 'relay-only' });
    if (this.options.callError) throw err({ code: this.options.callError });
    const found = this.findRoom(channelId);
    // Text channels don't carry calls (voice-room amendment); a room that is gone is not-found.
    if (!found) throw err({ code: this.channelIndex.has(channelId) ? 'not-allowed' : 'not-found' });
    if (this.call?.channelId === channelId) return this.call;
    if (found.room.members.length >= found.room.limit) throw err({ code: 'call-full' });
    await this.leaveCall();
    const me = this.identity!.id;
    const joinedAt = Math.max(Date.now(), ...found.room.members.map((p) => p.joinedAt + 1));
    found.room.members.push({ userId: me, muted: false, joinedAt });
    this.emitRooms(found.serverId);
    this.call = this.callOf(found.room);
    this.emitCall();
    if (this.options.requiredInCallMs !== undefined) {
      // As main does (#626): the gate ends the call, the page hears it, then the leave.
      this.timers.push(
        setTimeout(() => {
          this.gateEnded = true;
          this.emit('update.gate', { required: true, version: '0.6.0', active: true, phase: 'gated', endedCall: true, downloadPercent: null });
          void this.leaveCall();
        }, this.options.requiredInCallMs),
      );
    }
    return this.call;
  }

  async leaveCall(): Promise<null> {
    const here = this.callRoom();
    if (this.call) {
      this.call = { ...this.call, participants: [], full: false };
      this.emitCall();
      this.call = null;
    }
    if (here) {
      here.room.members = here.room.members.filter((p) => p.userId !== this.identity!.id);
      this.emitRooms(here.serverId);
    }
    return null;
  }

  async editVoiceRoom(roomId: Id, name?: string, limit?: number): Promise<null> {
    const edit = { name, limit };
    await this.wait(100);
    const found = this.findRoom(roomId);
    if (!found) throw err({ code: 'not-found' });
    const me = this.identity!.id;
    const owner = this.servers.get(found.serverId)?.summary.ownerId === me;
    if (this.masterOf(found.room) !== me && !owner) throw err({ code: 'not-allowed' });
    if (edit.limit !== undefined) {
      const ok = Number.isInteger(edit.limit) && edit.limit >= 2 && edit.limit <= 5 && edit.limit >= found.room.members.length;
      if (!ok) throw err({ code: 'bad-request' });
      found.room.limit = edit.limit;
    }
    if (edit.name !== undefined) {
      const name = edit.name.trim();
      if ([...name].length > 32) throw err({ code: 'bad-request' });
      found.room.name = name || undefined;
    }
    this.emitRooms(found.serverId);
    return null;
  }

  /** Mock only, for tests and screenshots: someone else leaves a room (a host leaving hands off). */
  simulateVoiceLeave(roomId: Id, userId: Id): void {
    const found = this.findRoom(roomId);
    if (!found) return;
    found.room.members = found.room.members.filter((p) => p.userId !== userId);
    if (this.call?.channelId === roomId) {
      this.call = this.callOf(found.room);
      this.emitCall();
    }
    this.emitRooms(found.serverId);
  }

  async setMuted(muted: boolean): Promise<null> {
    const here = this.callRoom();
    if (!this.call || !here) throw err({ code: 'not-allowed' });
    here.room.members = here.room.members.map((p) => (p.userId === this.identity!.id ? { ...p, muted } : p));
    this.emitRooms(here.serverId);
    this.call = this.callOf(here.room);
    this.emitCall();
    return null;
  }

  // ---- G-29 typing ---------------------------------------------------------------

  private typingIndicator = true;
  /** What this device last said about typing, by channel (for tests). */
  typingSent: Record<Id, boolean> = {};

  async setTyping(channelId: Id, on: boolean): Promise<null> {
    if (!this.channelIndex.has(channelId)) throw err({ code: 'not-found' });
    if (this.typingIndicator) this.typingSent[channelId] = on;
    return null;
  }

  async getSettings(): Promise<CoreSettings> {
    return { typingIndicator: this.typingIndicator };
  }

  async setTypingIndicator(on: boolean): Promise<null> {
    this.typingIndicator = on;
    return null;
  }

  /** Mock only: members typing in a channel (an empty list stops them). */
  simulateTyping(channelId: Id, userIds: Id[]): void {
    this.emit('typing', { channelId, userIds });
  }

  async setDeafened(deafened: boolean): Promise<null> {
    const here = this.callRoom();
    if (!this.call || !here) throw err({ code: 'not-allowed' });
    here.room.members = here.room.members.map((p) => (p.userId === this.identity!.id ? { ...p, deafened } : p));
    this.emitRooms(here.serverId);
    this.call = this.callOf(here.room);
    this.emitCall();
    return null;
  }

  async sendSignal(): Promise<null> {
    if (!this.call) throw err({ code: 'not-allowed' });
    return null;
  }

  /** G-81 B (#556): the LAN-WebRTC participants; kept so tests can read it. At most 5, or bad-request. */
  webrtcPeers: Id[] = [];
  async setCallWebrtcPeers(identities: Id[]): Promise<null> {
    if (!Array.isArray(identities) || identities.length > 5) throw err({ code: 'bad-request' });
    this.webrtcPeers = [...identities];
    return null;
  }

  async kickMember(serverId: Id, userId: Id): Promise<void> {
    const s = this.servers.get(serverId);
    if (!s) throw err({ code: 'not-found' });
    if (s.summary.ownerId !== this.identity?.id || userId === this.identity.id) throw err({ code: 'not-allowed' });
    await this.wait(200);
    const gone = s.members.find((m) => m.id === userId);
    s.members = s.members.filter((m) => m.id !== userId);
    for (const c of s.channels) c.memberIds = c.memberIds.filter((id) => id !== userId);
    if (gone) {
      const id = asAccountId(gone.id);
      s.removed = (s.removed ?? []).filter((r) => r.id !== id);
      s.removed.push({ id, shortCode: gone.shortCode, displayName: gone.displayName, removedAt: Date.now(), member: gone });
    }
    // Like the core: members.changed, no server.updated.
    this.emit('members.changed', { serverId, members: s.members });
    this.emit('notice', { kind: 'encryption-renewed', serverId });
  }

  // ---- G-48: report to the owners (as core #515) -------------------------------

  /** Reports I hold as owner, per server (evidence kept beside, never in the summary). */
  private reports = new Map<Id, { summary: ReportSummary; evidence?: ReportEvidence }[]>();
  /** What I reported, for already-reported. */
  private reported = new Set<string>();
  private reportSeq = 0;

  async reportContent(serverId: Id, target: ReportTargetInput, reason: ReportReason, text?: string): Promise<ReportReceipt> {
    const s = this.servers.get(serverId);
    if (!s) throw err({ code: 'not-found' });
    if (!REPORT_REASONS.includes(reason) || (text !== undefined && [...text].length > 280)) throw err({ code: 'bad-request' });
    const me = this.identity?.id;
    let reportedId: Id;
    if (target.kind === 'message') {
      const { ch, index } = this.parseId(target.messageId);
      if (this.serverOf(ch) !== s) throw err({ code: 'not-found' });
      reportedId = this.messageAt(ch, index).authorId;
    } else {
      if (!s.members.some((m) => m.id === target.userId)) throw err({ code: 'not-found' });
      reportedId = target.userId;
    }
    if (reportedId === me) throw err({ code: 'not-allowed' });
    const key = `${serverId}|${target.kind === 'message' ? target.messageId : target.userId}`;
    if (this.reported.has(key)) throw err({ code: 'already-reported' });
    // The owner, unless they're the one reported (the mock has no admins).
    if (reportedId === s.summary.ownerId || this.options.reportNoRecipient) throw err({ code: 'no-recipient' });
    this.reported.add(key);
    const reportId = `r-${++this.reportSeq}`;
    this.emit('report.status', { reportId, delivered: 0, pending: 1 });
    setTimeout(() => this.emit('report.status', { reportId, delivered: 1, pending: 0 }), 1500 * this.speed);
    return { reportId, recipients: 1 };
  }

  /** Demo reports in a server I own: a spam message, a member, and a reason-5 message. */
  private reportsOf(s: ServerState): { summary: ReportSummary; evidence?: ReportEvidence }[] {
    let list = this.reports.get(s.summary.id);
    if (list) return list;
    list = [];
    const others = s.members.filter((m) => m.id !== this.identity?.id);
    const ch = s.channels[0];
    if (this.persisted?.demo && ch && others.length >= 3) {
      const now = Date.now();
      const msg = (back: number) => {
        const index = this.count(ch) - back;
        const m = this.messageAt(ch, index);
        return { id: this.messageId(ch.channel.id, index), m };
      };
      const adult = this.ageOf(this.identity!.birthDate) >= 18;
      const a = msg(3);
      const c = msg(6);
      const make = (n: number, reporter: Member, target: ReportTarget, reportedId: Id, reason: ReportReason, text: string | undefined, evidence?: ReportEvidence) => ({
        summary: {
          id: `demo-report-${n}`,
          serverId: s.summary.id,
          reporterId: reporter.id,
          target,
          reportedId,
          reason,
          ...(text ? { text } : {}),
          ts: now - n * 3_600_000,
          receivedAt: now - n * 3_600_000 + 2000,
          dismissed: false,
          evidenceValid: target.kind === 'message',
          evidenceWithheld: (reason === 'sexual' || reason === 'minor') && !adult,
        },
        evidence,
      });
      list.push(
        make(1, others[0]!, { kind: 'message', messageId: a.id, channelId: ch.channel.id }, a.m.authorId, 'spam', 'Posting the same link in every channel', {
          authorId: a.m.authorId,
          channelId: ch.channel.id,
          ts: a.m.createdAt,
          text: a.m.body,
        }),
        make(2, others[1]!, { kind: 'member', userId: others[2]!.id }, others[2]!.id, 'impersonation', undefined),
        make(3, others[2]!, { kind: 'message', messageId: c.id, channelId: ch.channel.id }, c.m.authorId, 'sexual', undefined, {
          authorId: c.m.authorId,
          channelId: ch.channel.id,
          ts: c.m.createdAt,
          text: c.m.body,
        }),
      );
    }
    this.reports.set(s.summary.id, list);
    return list;
  }

  async listReports(serverId: Id): Promise<ReportSummary[]> {
    const s = this.servers.get(serverId);
    if (!s) throw err({ code: 'not-found' });
    if (s.summary.ownerId !== this.identity?.id) throw err({ code: 'not-allowed' });
    return this.reportsOf(s)
      .map((r) => ({ ...r.summary }))
      .sort((a, b) => b.receivedAt - a.receivedAt);
  }

  async dismissReport(reportId: Id): Promise<null> {
    for (const list of this.reports.values()) {
      const r = list.find((x) => x.summary.id === reportId);
      if (r) {
        r.summary = { ...r.summary, dismissed: true };
        return null;
      }
    }
    throw err({ code: 'not-found' });
  }

  async getReportEvidence(reportId: Id): Promise<ReportEvidence> {
    for (const list of this.reports.values()) {
      const r = list.find((x) => x.summary.id === reportId);
      if (!r) continue;
      if (r.summary.evidenceWithheld) throw err({ code: 'not-allowed' });
      if (!r.evidence || !r.summary.evidenceValid) throw err({ code: 'bad-request' });
      return { ...r.evidence };
    }
    throw err({ code: 'not-found' });
  }

  async listRemovedMembers(serverId: Id): Promise<RemovedMember[]> {
    const s = this.servers.get(serverId);
    if (!s) throw err({ code: 'not-found' });
    if (s.summary.ownerId !== this.identity?.id) throw err({ code: 'not-allowed' });
    return (s.removed ?? []).map(({ member: _, ...r }) => ({ ...r }));
  }

  async undoKick(serverId: Id, userId: Id): Promise<void> {
    const s = this.servers.get(serverId);
    if (!s) throw err({ code: 'not-found' });
    if (s.summary.ownerId !== this.identity?.id || !s.removed?.some((r) => r.id === userId)) throw err({ code: 'not-allowed' });
    await this.wait(200);
    // Let back, not made a member: they may join again with an invite.
    s.removed = s.removed.filter((r) => r.id !== userId);
    this.emit('server.updated', s.summary);
  }

  // ---- app -----------------------------------------------------------------

  async getStorageUsage(): Promise<StorageUsage> {
    const messagesBytes = [...this.channelIndex.values()].reduce((n, c) => n + this.count(c) * 380, 0);
    const filesBytes = 412 * 1024 ** 2;
    return { usedBytes: messagesBytes + filesBytes, limitBytes: this.storageLimit, messagesBytes, filesBytes };
  }

  async setStorageLimit(bytes: number): Promise<void> {
    this.storageLimit = bytes;
  }

  async clearCache(): Promise<void> {
    await this.wait(300);
  }

  async exportDiagnostics(): Promise<string> {
    const info = await this.getAppInfo();
    return JSON.stringify(
      {
        app: info,
        exportedAt: new Date().toISOString(),
        platform: typeof navigator !== 'undefined' ? navigator.userAgent : 'unknown',
        servers: this.servers.size,
        // Never include message text, words or the birth date.
        log: ['mock core started', 'connections: simulated'],
      },
      null,
      2,
    );
  }

  async getAppInfo(): Promise<AppInfo> {
    return {
      version: '0.1.0-alpha',
      updateChannel: this.releaseChannel,
      relayOnly: this.relayOnly,
      ...(this.options.abuseAddress ? { abuseAddress: 'abuse@example.org' } : {}),
    };
  }

  /** Relay-only (#272): on ends my call; every room then says so (the core: at the next sync round). */
  private relayOnlySet: boolean | null = null;
  private get relayOnly(): boolean {
    return this.relayOnlySet ?? !!this.options.relayOnly;
  }

  async setRelayOnly(on: boolean): Promise<void> {
    await this.wait(100);
    this.relayOnlySet = on;
    const here = this.callRoom();
    if (on && this.call) {
      this.emit('call.state', { ...this.call, participants: [], full: false, relayOnly: true });
      this.call = null;
      if (here) here.room.members = here.room.members.filter((p) => p.userId !== this.identity?.id);
    }
    for (const id of this.servers.keys()) this.emitRooms(id);
    this.emitMemberRelay();
  }

  // ---- member relays, slice 1 (#368) -------------------------------------------

  private memberRelaySetting: MemberRelaySetting = 'auto';
  private memberRelaySeen: boolean | null = null;
  private memberRelayCap = 2048;
  /** R1b: the person's port-map choice; null until they choose (the one-time ask). */
  private portMapChoice: boolean | null = null;

  private memberRelay(): MemberRelay {
    const me = this.identity?.id;
    // auto: on for an owner (the core: or an admin) of a server I'm in.
    const role = [...this.servers.values()].some((s) => !s.summary.closed && s.summary.ownerId === me);
    const reason = this.options.memberRelayReason ?? (this.relayOnly ? 'relay-only' : undefined);
    const wanted = this.memberRelaySetting === 'auto' ? role : this.memberRelaySetting === 'on';
    const seen = this.memberRelaySeen ?? !this.options.memberRelayUnseen;
    return {
      setting: this.memberRelaySetting,
      // As the core: nothing relays before the disclosure was acknowledged (PO).
      effective: !reason && wanted && seen,
      ...(reason ? { reason } : {}),
      role,
      disclosureSeen: seen,
      dailyCapMb: this.memberRelayCap,
      reachable: !reason && wanted && seen && !this.options.unreachable,
      portMap: this.portMap(!reason && wanted && seen),
    };
  }

  /** As the core (#647): the router is asked only while chosen and relaying; the ask until a choice. */
  private portMap(effective: boolean): PortMap {
    const on = this.portMapChoice ?? !!this.options.portMapOn;
    const kind = this.options.portMapState ?? 'on';
    const state: PortMapState = !(on && effective) ? { kind: 'off' } : kind === 'on' ? { kind: 'on', port: 4100 }
      : (kind === 'refused' || kind === 'unavailable') && !this.options.noListenPort ? { kind, port: 4100 } : { kind };
    const unanswered = this.portMapChoice === null && !this.options.portMapOn;
    const ask = unanswered && effective && (this.memberRelaySetting === 'on' || !!this.options.portMapAsk);
    return { on, state, ask };
  }

  async setPortMap(on: boolean): Promise<MemberRelay> {
    await this.wait(100);
    if (typeof on !== 'boolean') throw err({ code: 'bad-request' });
    this.portMapChoice = on;
    this.emitMemberRelay();
    return this.memberRelay();
  }

  private emitMemberRelay(): void {
    this.emit('memberRelay.changed', this.memberRelay());
  }

  async getMemberRelay(): Promise<MemberRelay> {
    return this.memberRelay();
  }

  async setMemberRelay(setting: MemberRelaySetting): Promise<MemberRelay> {
    await this.wait(100);
    if (setting !== 'auto' && setting !== 'on' && setting !== 'off') throw err({ code: 'bad-request' });
    this.memberRelaySetting = setting;
    this.emitMemberRelay();
    return this.memberRelay();
  }

  async setMemberRelayCap(mb: number): Promise<MemberRelay> {
    await this.wait(100);
    if (!Number.isInteger(mb) || mb < 256 || mb > 51200) throw err({ code: 'bad-request' });
    this.memberRelayCap = mb;
    this.emitMemberRelay();
    return this.memberRelay();
  }

  async markMemberRelayDisclosureSeen(): Promise<null> {
    this.memberRelaySeen = true;
    this.emitMemberRelay();
    return null;
  }

  async setUpdateChannel(channel: UpdateChannel): Promise<void> {
    this.releaseChannel = channel;
  }

  /** 0.7.0: main holds the app for the launch check, or past the grace; null: not held. */
  private launch: 'checking' | 'unverified' | null = null;

  /** 0.7.0 demo: the last check that worked, 9 days ago at a fixed time of day. */
  private static readonly LAST_VERIFIED = Date.UTC(2026, 10, 24, 8, 30);

  async getUpdateGate(): Promise<UpdateGate> {
    const r = this.options.updateRequired ?? (this.gateEnded ? 'downloading' : undefined);
    if (!r && this.launch) {
      const lastVerifiedAt = this.launch === 'unverified' ? MockCore.LAST_VERIFIED : null;
      // As main (#727): a hold is active with phase 'none' (phase is the required case's).
      return { required: false, version: null, active: true, phase: 'none', endedCall: false, downloadPercent: null, reason: this.launch, lastVerifiedAt };
    }
    if (!r) return { required: false, version: null, active: false, phase: 'none', endedCall: false, downloadPercent: null };
    const downloadPercent = r === 'downloading' ? (this.options.requiredPercent ?? null) : null;
    return { required: true, version: r === 'not-available' ? null : '0.6.0', active: true, phase: 'gated', endedCall: this.gateEnded, downloadPercent };
  }

  async checkUpdate(): Promise<string> {
    if (this.launch === 'unverified') {
      const how = this.options.unverifiedRetry ?? 'fail';
      if (how === 'hang') return new Promise(() => {});
      await this.wait(150);
      if (how === 'fail') return 'offline';
      this.launch = null;
      this.emit('update.gate', await this.getUpdateGate());
      return 'ok';
    }
    await this.wait(150);
    const r = this.options.updateRequired;
    return r === 'offline' || r === 'check-clock' ? r : r === 'failed' ? 'invalid-update' : 'ok';
  }

  async restartToUpdate(): Promise<void> {
    if (this.options.inCall) throw err({ code: 'not-allowed' });
    if (typeof location !== 'undefined') location.reload();
  }

  // ---- simulation ----------------------------------------------------------

  private simulateIncoming(): void {
    const live = [...this.servers.values()].filter((s) => this.someoneOnline(s) && s.channels.some((c) => c.baseCount));
    if (!live.length || !this.identity) return;
    const r = Math.floor(Math.random() * 1e9);
    const s = live[r % live.length];
    const ch = s.channels[hash(r) % s.channels.length];
    const authors = s.members.filter((m) => m.presence === 'online' && m.id !== this.identity!.id);
    const author = authors[hash(r + 1) % authors.length];
    const mention = hash(r + 2) % 7 === 0;
    const index = this.count(ch);
    ch.appendedCount++;
    const body = BODIES[hash(r + 3) % BODIES.length];
    this.put(
      ch,
      {
        id: this.messageId(ch.channel.id, index),
        channelId: ch.channel.id,
        index,
        authorId: author.id,
        body: mention ? `@${this.identity.displayName || this.identity.shortCode} ${body}` : body,
        createdAt: Date.now(),
        mentionsMe: mention,
      },
      true,
    );
    ch.channel = { ...ch.channel, unread: true, mentions: ch.channel.mentions + (mention ? 1 : 0) };
    this.refreshServerUnread(s);
    this.emit('channel.updated', ch.channel);
    this.emit('server.updated', s.summary);
  }

  private simulatePresence(): void {
    for (const s of this.servers.values()) {
      if (s.summary.id === 's-friends') continue; // the "nobody online" example
      const others = s.members.filter((m) => m.id !== this.identity?.id);
      if (!others.length) continue;
      const m = others[Math.floor(Math.random() * others.length)];
      s.members = s.members.map((x) =>
        x.id === m.id
          ? x.presence === 'online'
            ? { ...x, presence: 'offline', connection: null }
            : { ...x, presence: 'online', connection: 'relay' }
          : x,
      );
      this.emit('members.changed', { serverId: s.summary.id, members: s.members });
    }
  }
}

/**
 * G-53: a demo member id ('u-…') as a 64-hex account id, the form the core
 * uses (the sanitizer drops anything else from listRemovedMembers).
 */
function asAccountId(demoId: string): string {
  if (/^[0-9a-f]{64}$/.test(demoId)) return demoId;
  const hex = Array.from(new TextEncoder().encode(demoId), (b) => b.toString(16).padStart(2, '0')).join('');
  return hex.slice(0, 64).padEnd(64, '0');
}
