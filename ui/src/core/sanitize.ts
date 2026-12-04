// Everything that reaches the UI from the core may have been written by another
// person: names, server and channel names, message text, bios, colours, avatar
// images, invite links. `guardCore` wraps the core once (in App) so every
// command result and every event passes through the cleaners below before any
// screen sees it. React already escapes text, so this is not about HTML; it is
// about text that lies about itself (direction overrides, invisible letters,
// look-alike names), values that reach CSS or <img>, and sizes that freeze the
// renderer.

import { cleanStunUrl } from '../voice/sdp';
import type { CoreApi, CoreEventName, CoreEvents } from './api';
import { normalizeEmoji } from './emoji';
import type {
  AgeRestriction,
  Channel,
  Identity,
  Invite,
  RemovedMember,
  BlockedUser,
  ReportEvidence,
  ReportSummary,
  ReportTarget,
  JoinStatus,
  Member,
  Message,
  MessageRange,
  ServerSummary,
  CallPath,
  CallState,
  VoiceRoom,
  CoreSettings,
  TypingState,
  ServerRestore,
  DeviceApproval,
  DeviceLinkOffer,
  DeviceLinkState,
  DeviceAdded,
  MemberRelay,
  PortMap,
  Id,
  UpdateGate,
  RelayHealth,
} from './types';
import { REPORT_REASONS } from './types';

export const NAME_MAX = 32;
export const SERVER_NAME_MAX = 48;
export const CHANNEL_NAME_MAX = 32;
/** Message length limit, in code points (an emoji counts as one, QA-17). */
export const BODY_MAX = 4000;
/** The core's limit for a message record body (`records`, Kind::Message), in UTF-8 bytes. */
export const BODY_MAX_BYTES = 16 * 1024;
export const BODY_MAX_LINES = 100;
export const BIO_MAX = 300;
export const BIO_MAX_LINES = 8;
export const EXCERPT_MAX = 140;
export const LINK_MAX = 512;
/** About 512 KB of image once base64-decoded. */
export const AVATAR_DATA_URL_MAX = 700_000;
/** Combining marks kept on one letter: enough for Hebrew vowels and cantillation, not for "zalgo". */
const MARKS_PER_LETTER = 4;
const FALLBACK_COLOR = '#868e96';

/** Embeddings, overrides and isolates (U+202A–202E, U+2066–2069): they reorder text around them. */
const BIDI_CONTROLS = /[\u202A-\u202E\u2066-\u2069]/g;
/** Direction marks: fine inside a message, never needed in a name. */
const BIDI_MARKS = /[\u200E\u200F\u061C]/g;
/**
 * Invisible or "blank" characters that let a name look empty or identical to
 * another one: C0/C1 controls (except tab and newline), soft hyphen, fillers,
 * zero-width spaces, word joiner, invisible operators, BOM, interlinear
 * annotations, tag characters and most variation selectors.
 */
const INVISIBLE =
  /[\u0000-\u0008\u000B-\u001F\u007F-\u009F\u00AD\u034F\u115F\u1160\u17B4\u17B5\u180B-\u180F\u200B\u200C\u2028\u2029\u2060-\u2064\u206A-\u206F\u2800\u3164\uFE00-\uFE0D\uFEFF\uFFA0\uFFF9-\uFFFB]|[\u{E0000}-\u{E007F}\u{E0100}-\u{E01EF}]/gu;
/** A zero-width joiner is only kept inside an emoji sequence (👩‍💻). */
const STRAY_ZWJ = /(?<!\p{Extended_Pictographic}\uFE0F?)\u200D|\u200D(?!\p{Extended_Pictographic})/gu;
const MARK_RUN = new RegExp(`(\\p{M}{${MARKS_PER_LETTER}})\\p{M}+`, 'gu');
const ODD_SPACES = /[\s\u00A0\u1680\u2000-\u200A\u202F\u205F\u3000]+/gu;
/** Something that looks like an identity code (K7QM-2XPA) inside a name. */
const CODE_LIKE = /[\p{Lu}\d]{4}[-\u2010-\u2015][\p{Lu}\d]{4}/gu;
const VISIBLE = /[\p{L}\p{N}\p{S}\p{P}]/u;

const segmenter = typeof Intl !== 'undefined' && 'Segmenter' in Intl ? new Intl.Segmenter() : null;

function graphemes(s: string): string[] {
  return segmenter ? Array.from(segmenter.segment(s), (x) => x.segment) : Array.from(s);
}

/** Cuts a UTF-16 string without leaving half a surrogate pair at the end. */
function cut(s: string, max: number): string {
  if (s.length <= max) return s;
  const end = /[\uD800-\uDBFF]/.test(s[max - 1]) ? max - 1 : max;
  return s.slice(0, end);
}

function stripCommon(s: string): string {
  return s.replace(BIDI_CONTROLS, '').replace(INVISIBLE, '').replace(STRAY_ZWJ, '').replace(MARK_RUN, '$1');
}

/**
 * A display name, server or channel name: one line, no direction tricks, no
 * invisible letters, no fake identity code, at most `max` user-perceived
 * characters. Returns '' when nothing visible is left (callers fall back to the
 * identity code).
 */
export function cleanName(raw: unknown, max = NAME_MAX): string {
  if (typeof raw !== 'string') return '';
  // Cap before the regexes so a megabyte "name" costs nothing.
  let s = cut(raw, max * 16).normalize('NFKC');
  s = stripCommon(s).replace(BIDI_MARKS, '').replace(CODE_LIKE, '').replace(ODD_SPACES, ' ').trim();
  if (!VISIBLE.test(s)) return '';
  const g = graphemes(s);
  return g.length > max ? g.slice(0, max).join('').trim() : s;
}

/** The first `max` code points of a string, and whether anything was left out. */
function cutCodePoints(s: string, max: number): { head: string; cut: boolean } {
  if (s.length <= max) return { head: s, cut: false };
  // A code point is at most 2 UTF-16 units, so 2·max units always hold max code points.
  const head = cut(s, max * 2);
  const points = Array.from(head);
  if (points.length <= max && head.length === s.length) return { head: s, cut: false };
  return { head: points.slice(0, max).join(''), cut: true };
}

/** Multi-line text (messages, bios): keeps newlines and direction marks, drops the rest. Limits are in code points. */
export function cleanText(raw: unknown, maxChars = BODY_MAX, maxLines = BODY_MAX_LINES): { text: string; clipped: boolean } {
  if (typeof raw !== 'string') return { text: '', clipped: false };
  const capped = cutCodePoints(raw, maxChars);
  let clipped = capped.cut;
  let s = stripCommon(capped.head.replace(/\r\n?/g, '\n'));
  let lines = 0;
  for (let i = s.indexOf('\n'); i !== -1; i = s.indexOf('\n', i + 1)) {
    if (++lines === maxLines) {
      s = s.slice(0, i);
      clipped = true;
      break;
    }
  }
  return { text: s, clipped };
}

/** One-line excerpt of a message, for reply previews. */
export function cleanExcerpt(raw: unknown): string {
  const { text } = cleanText(raw, EXCERPT_MAX * 4, Infinity);
  const one = text.replace(ODD_SPACES, ' ').trim();
  const g = graphemes(one);
  return g.length > EXCERPT_MAX ? `${g.slice(0, EXCERPT_MAX).join('')}…` : one;
}

/** Only `#rrggbb`: these values end up in inline CSS, where `url(...)` would load a remote image. */
export function safeColor(raw: unknown): string {
  return typeof raw === 'string' && /^#[0-9a-fA-F]{6}$/.test(raw) ? raw : FALLBACK_COLOR;
}

/**
 * Avatars are inline raster images only. A remote URL would tell its owner
 * the IP address of everyone who scrolls past; SVG can carry scripts when
 * opened on its own.
 */
export function safeImageSrc(raw: unknown): string | undefined {
  if (typeof raw !== 'string' || raw.length > AVATAR_DATA_URL_MAX) return undefined;
  return /^data:image\/(?:png|jpeg|webp|gif);base64,[A-Za-z0-9+/]+={0,2}$/.test(raw) ? raw : undefined;
}

/** Invite links are shown and copied as plain text, so they must stay one honest line. */
export function cleanLink(raw: unknown): string {
  if (typeof raw !== 'string') return '';
  return stripCommon(cut(raw, LINK_MAX)).replace(BIDI_MARKS, '').replace(/\s+/g, '');
}

function cleanCode(raw: unknown): string {
  return typeof raw === 'string' ? raw.replace(/[^A-Z0-9-]/g, '').slice(0, 9) : '';
}

function count(raw: unknown): number {
  return typeof raw === 'number' && Number.isFinite(raw) ? Math.max(0, Math.min(9999, Math.floor(raw))) : 0;
}

function oneOf<T extends string>(raw: unknown, allowed: readonly T[], fallback: T): T {
  return allowed.includes(raw as T) ? (raw as T) : fallback;
}

// Unknown age limits are treated as the strictest one.
const age = (raw: unknown): AgeRestriction => oneOf(raw, ['none', '16+', '18+'] as const, '18+');

/** A real calendar date as YYYY-MM-DD, or '' when it isn't one. */
function cleanBirthDate(raw: unknown): string {
  if (typeof raw !== 'string' || !/^\d{4}-\d{2}-\d{2}$/.test(raw)) return '';
  const [y, m, d] = raw.split('-').map(Number);
  const t = new Date(Date.UTC(y, m - 1, d));
  return t.getUTCFullYear() === y && t.getUTCMonth() === m - 1 && t.getUTCDate() === d ? raw : '';
}

/** B7 §9: a pending correction, or undefined when it's missing or malformed. */
function cleanPendingBirthDate(raw: unknown): Identity['pendingBirthDate'] {
  if (!raw || typeof raw !== 'object') return undefined;
  const { date, effectiveAt } = raw as Record<string, unknown>;
  const d = cleanBirthDate(date);
  if (!d || typeof effectiveAt !== 'number' || !Number.isFinite(effectiveAt) || effectiveAt <= 0) return undefined;
  return { date: d, effectiveAt };
}

/** #359: a member's small picture: WebP or PNG base64 only, within the core's cap. */
const SMALL_AVATAR = /^data:image\/(?:webp|png);base64,[A-Za-z0-9+/]+={0,2}$/;
export function cleanSmallAvatar(raw: unknown): string | undefined {
  return typeof raw === 'string' && raw.length <= 3500 && SMALL_AVATAR.test(raw) ? raw : undefined;
}
/** #359: a chosen colour, #rrggbb only. */
export function cleanHexColor(raw: unknown): string | undefined {
  return typeof raw === 'string' && /^#[0-9a-f]{6}$/i.test(raw) ? raw.toLowerCase() : undefined;
}

export function cleanIdentity(i: Identity): Identity {
  const { pendingBirthDate, color: _color, ...rest } = i;
  const pending = cleanPendingBirthDate(pendingBirthDate);
  return {
    ...(cleanHexColor(i.color) ? { color: cleanHexColor(i.color) } : {}),
    ...rest,
    ...(pending ? { pendingBirthDate: pending } : {}),
    shortCode: cleanCode(i.shortCode),
    displayName: cleanName(i.displayName),
    avatarColor: safeColor(i.avatarColor),
    avatarDataUrl: safeImageSrc(i.avatarDataUrl),
    bio: i.bio === undefined ? undefined : cleanText(i.bio, BIO_MAX, BIO_MAX_LINES).text,
  };
}

/** G-51: a server icon the core could have accepted: PNG or WebP, base64, at most 8 KiB of data. */
const serverIcon = (raw: unknown): string | undefined =>
  typeof raw === 'string' && raw.length <= 11_000 && /^data:image\/(?:png|webp);base64,[A-Za-z0-9+/]+={0,2}$/.test(raw) ? raw : undefined;

/** G-51: plain text, up to 500 code points and 5 lines; controls other than line breaks dropped. */
function serverDescription(raw: unknown): string | undefined {
  if (typeof raw !== 'string') return undefined;
  const lines = cut(raw, 4000)
    .replace(/\r\n?/g, '\n')
    .split('\n')
    .slice(0, 5)
    .map((l) => stripCommon(l).replace(BIDI_MARKS, '').trimEnd());
  const text = [...lines.join('\n').trim()].slice(0, 500).join('');
  return text || undefined;
}

export function cleanServer(s: ServerSummary): ServerSummary {
  const name = cleanName(s.name, SERVER_NAME_MAX);
  // G-51: the raw icon and description never pass through; only their cleaned forms below.
  const { iconDataUrl: _icon, description: _desc, ...rest } = s;
  return {
    ...rest,
    name,
    initials: cleanName(s.initials, 2) || graphemes(name)[0] || '?',
    color: safeColor(s.color),
    ageRestriction: age(s.ageRestriction),
    inviteLink: cleanLink(s.inviteLink),
    unread: s.unread === true,
    mentions: count(s.mentions),
    closed: s.closed === true,
    updateNeeded: s.updateNeeded === true,
    // G-51: only a still PNG or WebP data URL is an icon; anything else is dropped.
    ...(serverIcon(s.iconDataUrl) ? { iconDataUrl: serverIcon(s.iconDataUrl) } : {}),
    ...(serverDescription(s.description) ? { description: serverDescription(s.description) } : {}),
  };
}

const when = (raw: unknown): number | undefined => (typeof raw === 'number' && Number.isFinite(raw) && raw > 0 ? raw : undefined);
const id = (raw: unknown): string => String(raw ?? '').slice(0, 128);

export function cleanInvite(i: Invite): Invite {
  return {
    id: id(i.id),
    createdBy: id(i.createdBy),
    expiresAt: when(i.expiresAt),
    maxUses: count(i.maxUses),
    uses: count(i.uses),
    revoked: i.revoked === true,
  };
}

/**
 * G-47: a blocked account from the core, or null when its id isn't 64
 * lower-case hex (SL, as for removed accounts): setBlocked only ever gets a
 * real account id.
 */
export function cleanBlockedUser(b: BlockedUser): BlockedUser | null {
  if (typeof b?.userId !== 'string' || !/^[0-9a-f]{64}$/.test(b.userId)) return null;
  const name = cleanName(b.name);
  const shortCode = cleanCode(b.shortCode);
  return { userId: b.userId, ...(shortCode ? { shortCode } : {}), ...(name ? { name } : {}) };
}
const cleanBlockedList = (l: unknown): BlockedUser[] =>
  Array.isArray(l) ? l.map(cleanBlockedUser).filter((b): b is BlockedUser => b !== null) : [];

/**
 * G-53: a removed account from the core, or null when its id isn't 64
 * lower-case hex (SL): undoKick is only ever sent a real account id.
 */
export function cleanRemovedMember(r: RemovedMember): RemovedMember | null {
  if (typeof r?.id !== 'string' || !/^[0-9a-f]{64}$/.test(r.id)) return null;
  return {
    id: r.id,
    shortCode: cleanCode(r.shortCode),
    displayName: cleanName(r.displayName),
    removedAt: when(r.removedAt) ?? 0,
  };
}

/** G-48: the reporter's note, as the core allows it: one line, 280 characters. */
export const REPORT_TEXT_MAX = 280;
const reportText = (raw: unknown): string | undefined => {
  if (typeof raw !== 'string') return undefined;
  const t = cleanText(raw.replace(/\s+/g, ' '), REPORT_TEXT_MAX, 1).text.trim();
  return t || undefined;
};

/**
 * G-48 (TL on #531): a report's ids are rejected, not truncated, when they
 * aren't a plain id: 1–128 of letters, digits, '-', '_', ':' or '#' (the
 * core's are 64 hex; the mock's are named).
 */
const REPORT_ID = /^[A-Za-z0-9_:#-]{1,128}$/;
const reportId = (raw: unknown): string | null => (typeof raw === 'string' && REPORT_ID.test(raw) ? raw : null);

function cleanReportTarget(t: unknown): ReportTarget | null {
  const x = t as Record<string, unknown> | null;
  if (x?.kind === 'message') {
    const messageId = reportId(x.messageId);
    const channelId = reportId(x.channelId);
    return messageId && channelId ? { kind: 'message', messageId, channelId } : null;
  }
  if (x?.kind === 'member' && typeof x.userId === 'string') return { kind: 'member', userId: cleanHexId(x.userId) };
  return null;
}

/** G-48: a report for staff, or null when its reason or target isn't one we know. Never evidence. */
export function cleanReportSummary(r: ReportSummary): ReportSummary | null {
  if (!r || typeof r !== 'object') return null;
  const rid = reportId(r.id);
  const serverId = reportId(r.serverId);
  const target = cleanReportTarget(r.target);
  const reason = REPORT_REASONS.find((x) => x === r.reason);
  if (!rid || !serverId || !target || !reason) return null;
  const text = reportText(r.text);
  return {
    id: rid,
    serverId,
    reporterId: cleanHexId(r.reporterId),
    target,
    reportedId: cleanHexId(r.reportedId),
    reason,
    ...(text ? { text } : {}),
    ts: when(r.ts) ?? 0,
    receivedAt: when(r.receivedAt) ?? 0,
    dismissed: r.dismissed === true,
    evidenceValid: r.evidenceValid === true,
    // Withheld unless the core says otherwise: the safe default for reasons 5 and 6.
    evidenceWithheld: r.evidenceWithheld !== false,
  };
}
const cleanReports = (l: unknown): ReportSummary[] =>
  Array.isArray(l) ? l.map(cleanReportSummary).filter((r): r is ReportSummary => r !== null) : [];

/** G-48: the reported message, as plain text (the UI never parses it as Markdown or HTML). */
export function cleanReportEvidence(e: ReportEvidence): ReportEvidence {
  const text = typeof e?.text === 'string' ? cleanText(e.text).text : undefined;
  return {
    authorId: cleanHexId(e?.authorId),
    channelId: id(e?.channelId),
    ts: when(e?.ts) ?? 0,
    ...(text !== undefined ? { text } : {}),
  };
}

/** G-11 (#323): an order key, base-62, 1–32 characters, never ending in 0. */
const POSITION = /^[0-9A-Za-z]{0,31}[1-9A-Za-z]$/;

/** A non-negative whole number below 2^31, or undefined. */
const index = (v: unknown): number | undefined => (Number.isInteger(v) && (v as number) >= 0 && (v as number) < 2 ** 31 ? (v as number) : undefined);

/** G-14: at most 256 code points (the core's MAX_CHANNEL_TOPIC). */
export const CHANNEL_TOPIC_MAX = 256;

export function cleanChannel(c: Channel): Channel {
  const { position, firstUnreadIndex, unreadCount, topic: rawTopic, ...rest } = c;
  // G-14: one line of plain text, cleaned like a name (no controls, bidi or line breaks).
  const topic = cleanName(rawTopic, CHANNEL_TOPIC_MAX);
  const first = index(firstUnreadIndex);
  const n = index(unreadCount);
  return {
    ...rest,
    // G-21: kept only as sane numbers; dropped otherwise.
    ...(first !== undefined ? { firstUnreadIndex: first } : {}),
    ...(n !== undefined ? { unreadCount: n } : {}),
    ...(typeof position === 'string' && POSITION.test(position) ? { position } : {}),
    ...(topic ? { topic } : {}),
    name: cleanName(c.name, CHANNEL_NAME_MAX) || '…',
    adult: c.adult === true,
    isDefault: c.isDefault === true,
    unread: c.unread === true,
    mentions: count(c.mentions),
  };
}

export function cleanMember(m: Member): Member {
  const { avatarDataUrl: rawAvatar, color: rawColor, notAdult: rawNotAdult, ...m0 } = m;
  const avatar = cleanSmallAvatar(rawAvatar);
  const color = cleanHexColor(rawColor);
  m = m0 as Member;
  return {
    ...(avatar ? { avatarDataUrl: avatar } : {}),
    ...(color ? { color } : {}),
    // G-52: only exactly true is kept.
    ...(rawNotAdult === true ? { notAdult: true as const } : {}),
    ...m,
    displayName: cleanName(m.displayName),
    shortCode: cleanCode(m.shortCode),
    avatarColor: safeColor(m.avatarColor),
    presence: oneOf(m.presence, ['online', 'offline'] as const, 'offline'),
    connection: m.presence === 'online' ? (['direct', 'relay'] as const).find((c) => c === m.connection) ?? null : null,
    isOwner: m.isOwner === true,
    blocked: m.blocked === true,
    bio: m.bio === undefined ? undefined : cleanText(m.bio, BIO_MAX, BIO_MAX_LINES).text,
  };
}

/** A message held for its channel key (#288): `pending-` and 16 lower-case hex. */
export const HELD_ID = /^pending-[0-9a-f]{16}$/;
export const isHeld = (m: Pick<Message, 'id'>): boolean => HELD_ID.test(m.id);

/**
 * G-24 (#330): the members a message mentions, as 64-hex user ids, at most 100,
 * no repeats. Anything else in the list, or a list that isn't one, is dropped:
 * names come from the member list, never from here.
 */
function cleanMentions(raw: unknown): string[] | undefined {
  if (!Array.isArray(raw)) return undefined;
  const ids = [...new Set(raw.filter((x): x is string => typeof x === 'string' && /^[0-9a-f]{64}$/.test(x)))].slice(0, 100);
  return ids.length ? ids : undefined;
}

/**
 * G-26: at most 20 chips, each an emoji the core's check accepts in its
 * stored form, a whole count of at least 1, and no emoji twice. Anything
 * else is dropped.
 */
function cleanReactions(raw: unknown): Message['reactions'] {
  if (!Array.isArray(raw)) return undefined;
  const seen = new Set<string>();
  const chips = raw
    .filter(
      (r): r is { emoji: string; count: number; mine: unknown } =>
        typeof r?.emoji === 'string' &&
        normalizeEmoji(r.emoji) === r.emoji &&
        Number.isSafeInteger(r.count) &&
        r.count >= 1,
    )
    .filter((r) => !seen.has(r.emoji) && !!seen.add(r.emoji))
    .slice(0, 20)
    .map((r) => ({ emoji: r.emoji, count: r.count, mine: r.mine === true }));
  return chips.length ? chips : undefined;
}

export function cleanMessage(m: Message): Message {
  // Core #527: a placeholder carries no text, author (untrusted) or extras.
  const unreadable = m.unreadable === 'no-key' || m.unreadable === 'untrusted' ? m.unreadable : undefined;
  if (unreadable) {
    return {
      id: id(m.id),
      channelId: id(m.channelId),
      index: typeof m.index === 'number' && Number.isInteger(m.index) && m.index >= 0 ? m.index : 0,
      authorId: unreadable === 'untrusted' ? '' : id(m.authorId),
      createdAt: typeof m.createdAt === 'number' && Number.isFinite(m.createdAt) ? m.createdAt : 0,
      body: '',
      unreadable,
      mentionsMe: false,
    };
  }
  const { text, clipped } = cleanText(m.body);
  // Only the exact held-id shape is a replacement; anything else is dropped.
  const replaces = typeof m.replaces === 'string' && HELD_ID.test(m.replaces) ? m.replaces : undefined;
  // An unknown unreadable kind is dropped: the message is shown as a message.
  const { replaces: _ignored, mentions: rawMentions, reactions: rawReactions, unreadable: _unknown, ...rest } = m;
  const mentions = cleanMentions(rawMentions);
  const reactions = cleanReactions(rawReactions);
  return {
    ...rest,
    ...(replaces ? { replaces } : {}),
    ...(mentions ? { mentions } : {}),
    ...(reactions ? { reactions } : {}),
    body: text,
    clipped: clipped || undefined,
    replyTo: m.replyTo && { ...m.replyTo, excerpt: cleanExcerpt(m.replyTo.excerpt) },
    sendState: m.sendState && oneOf(m.sendState, ['pending', 'sent', 'received', 'failed'] as const, 'failed'),
    mentionsMe: m.mentionsMe === true,
  };
}

/**
 * A join status with only the fields of its phase. A phase this version
 * doesn't know (a newer core) becomes 'invalid', so the join dialog always
 * ends with something to say instead of waiting forever.
 */
export function cleanJoin(j: JoinStatus): JoinStatus {
  const link = cleanLink(j?.link);
  switch (j?.phase) {
    case 'searching':
    case 'nobody-online':
    case 'invalid':
    case 'removed':
    case 'closed':
      return { phase: j.phase, link };
    case 'joined':
      return { phase: 'joined', link, serverId: id(j.serverId) };
    case 'age-blocked':
      return { phase: 'age-blocked', link, required: age(j.required) };
    default:
      return { phase: 'invalid', link };
  }
}

const cleanRange = (r: MessageRange): MessageRange => ({ ...r, messages: r.messages.map(cleanMessage) });

/**
 * mvs://join/<server id>/<invite record id>/<server secret>, each 32 bytes in
 * hex (GAP-4: the secret is required to sync the server). The secret is a
 * bearer credential: the link is never logged, only shown, copied and passed
 * to joinServer.
 */
/** G-30: a core id (64 lower-case hex), or the demo core's short ids (letters, digits, - and #). */
const isLinkId = (v: unknown): v is string => typeof v === 'string' && (/^[0-9a-f]{64}$/.test(v) || /^[a-z0-9][a-z0-9#-]{0,63}$/.test(v));

const INVITE_LINK = /^mvs:\/\/join\/([0-9a-f]{64})\/([0-9a-f]{64})\/([0-9a-f]{64})\/?$/;

/** The canonical invite link, or '' when it is not exactly that format. */
export function cleanInviteLink(raw: unknown): string {
  if (typeof raw !== 'string' || raw.length > 256) return '';
  const m = INVITE_LINK.exec(raw.trim().toLowerCase());
  return m ? `mvs://join/${m[1]}/${m[2]}/${m[3]}` : '';
}

/** A member / identity id from the core: 64 lower-case hex, or '' (demo ids pass as cleaned names). */
function cleanHexId(raw: unknown): Id {
  if (typeof raw !== 'string') return '';
  return /^[0-9a-f]{64}$/.test(raw) ? raw : cleanName(raw, 64);
}

/** At most 5 people in a call (#223); anything else is dropped. */
export function cleanCall(c: CallState): CallState {
  const participants = Array.isArray(c?.participants) ? c.participants : [];
  return {
    channelId: cleanHexId(c?.channelId),
    participants: participants
      .slice(0, 5)
      .map((p) => ({
        identity: cleanHexId(p?.identity),
        muted: p?.muted === true,
        // G-84b: shown only together with muted.
        ...(p?.deafened === true && p?.muted === true ? { deafened: true } : {}),
        // G-81 B: one of the known paths, or nothing.
        ...(CALL_PATHS.includes(p?.path as CallPath) ? { path: p.path } : {}),
      }))
      .filter((p) => p.identity),
    full: c?.full === true,
    ...(c?.relayOnly === true ? { relayOnly: true } : {}),
    ...(typeof c?.callId === 'string' && /^[0-9a-f]{32}$/.test(c.callId) ? { callId: c.callId } : {}),
  };
}

const CALL_PATHS: readonly CallPath[] = ['lan', 'direct', 'circuit', 'member-circuit', 'none'];

/**
 * An id the UI accepts in a voice room: 64 lower-case hex from the real core, or a
 * short (≤ 40) word-character id from the mock. Nothing else gets through.
 */
const ROOM_ID = /^(?:[0-9a-f]{64}|[A-Za-z0-9_-]{1,40})$/;
const isRoomId = (v: unknown): v is Id => typeof v === 'string' && ROOM_ID.test(v);
const onlyKeys = (o: object, keys: string[]) => Object.keys(o).every((k) => keys.includes(k));

/** Voice rooms (0.4.3): what the UI accepts from the core (design §5). */
export const VOICE_ROOMS_MAX = 10;
export const VOICE_ROOM_LIMIT_MAX = 5;
export const VOICE_ROOM_NAME_MAX = 32;
const isTime = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v) && v >= 0;

/**
 * One voice room, or null to drop it: a bad id, a limit outside 2–5, more
 * people than the limit, a person twice, a host who isn't in the room, a
 * non-boolean `muted`, or any unknown field. A name that cleans to nothing
 * is the default name.
 */
export function cleanVoiceRoom(r: unknown): VoiceRoom | null {
  const KEYS = ['serverId', 'roomId', 'creatorId', 'createdAt', 'name', 'limit', 'masterId', 'members', 'relayOnly'];
  if (!r || typeof r !== 'object' || !onlyKeys(r, KEYS)) return null;
  const { serverId, roomId, creatorId, createdAt, name, limit, masterId, members, relayOnly } = r as Record<string, unknown>;
  if (!isRoomId(serverId) || !isRoomId(roomId) || !isRoomId(creatorId) || !isRoomId(masterId) || !isTime(createdAt)) return null;
  if (typeof limit !== 'number' || !Number.isInteger(limit) || limit < 2 || limit > VOICE_ROOM_LIMIT_MAX) return null;
  if (!Array.isArray(members) || members.length === 0 || members.length > limit) return null;
  if (name !== undefined && typeof name !== 'string') return null;
  if (relayOnly !== undefined && typeof relayOnly !== 'boolean') return null;
  const out: VoiceRoom['members'] = [];
  for (const p of members as unknown[]) {
    if (!p || typeof p !== 'object' || !onlyKeys(p, ['userId', 'muted', 'deafened', 'joinedAt'])) return null;
    const { userId, muted, deafened, joinedAt } = p as Record<string, unknown>;
    if (!isRoomId(userId) || typeof muted !== 'boolean' || !isTime(joinedAt) || out.some((x) => x.userId === userId)) return null;
    if (deafened !== undefined && typeof deafened !== 'boolean') return null;
    out.push({ userId, muted, ...(deafened === true && muted ? { deafened: true } : {}), joinedAt });
  }
  if (!out.some((p) => p.userId === masterId)) return null;
  const clean = cleanName(name, VOICE_ROOM_NAME_MAX);
  return {
    serverId,
    roomId,
    creatorId,
    createdAt,
    ...(clean ? { name: clean } : {}),
    limit,
    masterId,
    members: out,
    ...(relayOnly === true ? { relayOnly: true } : {}),
  };
}

/**
 * A server's rooms, oldest first. Null (drop) for more than 10 rooms, a room
 * twice, or one from another server; a malformed room alone is left out.
 */
export function cleanVoiceRooms(serverId: unknown, rooms: unknown): VoiceRoom[] | null {
  if (!isRoomId(serverId) || !Array.isArray(rooms) || rooms.length > VOICE_ROOMS_MAX) return null;
  const out: VoiceRoom[] = [];
  for (const raw of rooms as unknown[]) {
    const room = cleanVoiceRoom(raw);
    if (!room) continue;
    if (room.serverId !== serverId || out.some((x) => x.roomId === room.roomId)) return null;
    out.push(room);
  }
  return out.sort((a, b) => a.createdAt - b.createdAt);
}

/** Member relays: the daily cap range in MB (256 MB–50 GB). */
export const MEMBER_RELAY_CAP_MIN_MB = 256;
export const MEMBER_RELAY_CAP_MAX_MB = 51200;

/** Member relays (slice 1): the whole object, or null to drop it (anything unknown or mistyped). */
export function cleanMemberRelay(r: unknown): MemberRelay | null {
  // Unknown fields are ignored (only the known ones are read), so a newer core's
  // additions can't blank the Privacy row; unknown values of known fields still drop it.
  if (!r || typeof r !== 'object') return null;
  const { setting, effective, reason, role, disclosureSeen, dailyCapMb, reachable, portMap: rawPortMap } = r as Record<string, unknown>;
  if (typeof dailyCapMb !== 'number' || !Number.isInteger(dailyCapMb) || dailyCapMb < MEMBER_RELAY_CAP_MIN_MB || dailyCapMb > MEMBER_RELAY_CAP_MAX_MB) return null;
  if (setting !== 'auto' && setting !== 'on' && setting !== 'off') return null;
  if (typeof effective !== 'boolean' || typeof role !== 'boolean' || typeof disclosureSeen !== 'boolean') return null;
  const REASONS = ['global-off', 'minor', 'relay-only', 'metered', 'on-battery'] as const;
  const why = REASONS.find((x) => x === reason);
  if (reason !== undefined && reason !== null && !why) return null;
  // A reason means off, whatever the setting.
  if (why && effective) return null;
  // R1b: a mistyped port map is dropped on its own (no switch), not the whole state.
  const portMap = cleanPortMap(rawPortMap);
  // R1 (#647): only an exact true, and never while not relaying.
  return { setting, effective, ...(why ? { reason: why } : {}), role, disclosureSeen, dailyCapMb, reachable: effective && reachable === true, ...(portMap ? { portMap } : {}) };
}

/**
 * R1b: { on, state, ask }. Unknown fields are ignored (only the known ones are read and copied),
 * so a newer core's additions can't hide the switch (as #650); unknown values of known fields drop it.
 * The state's kind is from the list; 'on' needs its port (1–65535); refused/unavailable may carry the
 * listen port (#657), kept only when it's 1–65535. Nothing else is copied, so never an address.
 */
export function cleanPortMap(p: unknown): PortMap | null {
  if (!p || typeof p !== 'object') return null;
  const { on, state, ask } = p as Record<string, unknown>;
  if (typeof on !== 'boolean' || typeof ask !== 'boolean' || !state || typeof state !== 'object') return null;
  const st = state as Record<string, unknown>;
  const port = typeof st.port === 'number' && Number.isInteger(st.port) && st.port >= 1 && st.port <= 65535 ? st.port : undefined;
  if (st.kind === 'on') return port === undefined ? null : { on, state: { kind: 'on', port }, ask };
  const KINDS = ['off', 'asking', 'refused', 'not-possible', 'unavailable'] as const;
  const kind = KINDS.find((k) => k === st.kind);
  if (!kind) return null;
  // A port that isn't a real one is ignored: the line without it still helps.
  if ((kind === 'refused' || kind === 'unavailable') && port !== undefined) return { on, state: { kind, port }, ask };
  return { on, state: { kind }, ask };
}

const mustRelay = (r: unknown): MemberRelay => {
  const clean = cleanMemberRelay(r);
  if (!clean) throw { code: 'internal' };
  return clean;
};

/** Device link: base32 codes (10), 6-digit digits, a printable QR payload. */
const LINK_CODE = /^[A-Z2-7]{10}$/;
const SAS = /^\d{6}$/;
const QR_PAYLOAD = /^[\x21-\x7e]{1,1024}$/;

export function cleanDeviceLinkOffer(r: unknown): DeviceLinkOffer | null {
  if (!r || typeof r !== 'object' || !onlyKeys(r, ['qr', 'code', 'expiresAt'])) return null;
  const { qr, code, expiresAt } = r as Record<string, unknown>;
  if (typeof qr !== 'string' || !QR_PAYLOAD.test(qr) || typeof code !== 'string' || !LINK_CODE.test(code) || !isTime(expiresAt)) return null;
  return { qr, code, expiresAt };
}

export function cleanDeviceApproval(r: unknown): DeviceApproval | null {
  if (!r || typeof r !== 'object' || !onlyKeys(r, ['sas', 'expiresAt'])) return null;
  const { sas, expiresAt } = r as Record<string, unknown>;
  return typeof sas === 'string' && SAS.test(sas) && isTime(expiresAt) ? { sas, expiresAt } : null;
}

/** deviceLink.state, or null to drop it: an unknown state or reason, bad digits, digits outside "confirm", unknown keys. */
export function cleanDeviceLinkState(r: unknown): DeviceLinkState | null {
  if (!r || typeof r !== 'object' || !onlyKeys(r, ['state', 'sas', 'reason'])) return null;
  const { state, sas, reason } = r as Record<string, unknown>;
  const st = (['waiting', 'confirm', 'done', 'expired', 'failed'] as const).find((x) => x === state);
  if (!st) return null;
  if (sas !== undefined && (typeof sas !== 'string' || !SAS.test(sas) || st !== 'confirm')) return null;
  if (st === 'confirm' && sas === undefined) return null;
  const why = (['cancelled', 'timeout', 'refused', 'network', 'keyring', 'restore'] as const).find((x) => x === reason);
  if (reason !== undefined && !why) return null;
  return { state: st, ...(sas !== undefined ? { sas: sas as string } : {}), ...(why ? { reason: why } : {}) };
}

/** account.deviceAdded: a time and an optional plain label (cleaned like a name, at most 64; empty = none); anything else drops it. */
export function cleanDeviceAdded(r: unknown): DeviceAdded | null {
  if (!r || typeof r !== 'object' || !onlyKeys(r, ['at', 'label'])) return null;
  const { at, label } = r as Record<string, unknown>;
  if (!isTime(at) || (label !== undefined && typeof label !== 'string')) return null;
  const clean = cleanName(label, 64);
  return { at, ...(clean ? { label: clean } : {}) };
}

/** G-29: a channel id and at most 5 distinct member ids; anything else drops the event. */
export function cleanTyping(t: unknown): TypingState | null {
  if (!t || typeof t !== 'object' || !onlyKeys(t, ['channelId', 'userIds'])) return null;
  const { channelId, userIds } = t as Record<string, unknown>;
  if (!isRoomId(channelId) || !Array.isArray(userIds) || userIds.length > 5) return null;
  if (!userIds.every(isRoomId) || new Set(userIds).size !== userIds.length) return null;
  return { channelId, userIds: [...userIds] as Id[] };
}

/** Core settings: a boolean, or the default (on). */
export function cleanCoreSettings(s: unknown): CoreSettings {
  const v = s && typeof s === 'object' ? (s as Record<string, unknown>).typingIndicator : undefined;
  return { typingIndicator: typeof v === 'boolean' ? v : true };
}

/** G-91: a known state, whole counts, and no more waiting than found; anything else is dropped. */
export function cleanServerRestore(r: unknown): ServerRestore | null {
  if (!r || typeof r !== 'object' || !onlyKeys(r, ['state', 'found', 'waiting'])) return null;
  const { state, found, waiting } = r as Record<string, unknown>;
  const st = (['none', 'searching', 'waiting', 'done'] as const).find((x) => x === state);
  const count = (n: unknown): n is number => typeof n === 'number' && Number.isInteger(n) && n >= 0 && n <= 10_000;
  if (!st || !count(found) || !count(waiting) || waiting > found) return null;
  return { state: st, found, waiting };
}

/** Relay health (#663): exact values only, else no chip. */
function cleanRelayHealth(h: unknown): RelayHealth | null {
  if (!h || typeof h !== 'object') return null;
  const r = h as Record<string, unknown>;
  const buckets: unknown[] = [0, 1, 2, 3, 4, 5, '6+', null];
  const colours: unknown[] = ['good', 'fair', 'low'];
  if (!buckets.includes(r.countBucket) || !colours.includes(r.colour) || typeof r.measuring !== 'boolean') return null;
  if (r.measuring && r.colour === 'good') return null;
  return { countBucket: r.countBucket as RelayHealth['countBucket'], colour: r.colour as RelayHealth['colour'], measuring: r.measuring };
}

/** A cleaner may return null to drop the event altogether. */
const EVENT_CLEANERS: { [E in CoreEventName]?: (p: CoreEvents[E]) => CoreEvents[E] | null } = {
  'identity.changed': cleanIdentity,
  'server.added': cleanServer,
  'server.updated': cleanServer,
  'relayHealth.changed': (p) => ({ serverId: id(p.serverId), health: cleanRelayHealth(p.health) }),
  'server.removed': (p) => ({ serverId: id(p.serverId), reason: p.reason === 'left' || p.reason === 'closed' || p.reason === 'age' ? p.reason : undefined }),
  'server.closed': (p) => ({ serverId: id(p.serverId) }),
  'channel.updated': cleanChannel,
  'channel.added': cleanChannel,
  'channel.removed': (p) => ({ serverId: p.serverId, channelId: p.channelId, name: cleanName(p.name, CHANNEL_NAME_MAX) || '…' }),
  'members.changed': (p) => ({ ...p, members: p.members.map(cleanMember) }),
  'blocks.changed': (p) => ({ blocked: cleanBlockedList(p?.blocked) }),
  // A report that doesn't clean up becomes an empty list's worth of nothing: dropped by the listener.
  'report.received': (p) => ({ serverId: id(p?.serverId), report: cleanReportSummary(p?.report) as ReportSummary }),
  'report.status': (p) => ({ reportId: id(p?.reportId), delivered: count(p?.delivered), pending: count(p?.pending) }),
  'message.added': cleanMessage,
  'message.updated': cleanMessage,
  // Only the kinds the UI knows; anything else is dropped.
  'notice': (n) =>
    (n?.kind === 'encryption-renewed' || n?.kind === 'rekey-waiting') && typeof n.serverId === 'string'
      ? { kind: n.kind, serverId: id(n.serverId) }
      : null,
  'join.status': cleanJoin,
  'link.open': (p) => ({ link: cleanInviteLink(p?.link) }),
  // G-30: three ids, like notify.click; a missing one drops the event.
  // G-30: three ids or nothing. Main sends only what deeplink.js parsed as
  // 64 lower-case hex (SL); the demo core's short ids are the one other shape.
  'link.message': (p) =>
    isLinkId(p?.serverId) && isLinkId(p.channelId) && isLinkId(p.messageId)
      ? { serverId: p.serverId, channelId: p.channelId, messageId: p.messageId }
      : null,
  'window.state': (p) => ({ maximized: p?.maximized === true, fullScreen: p?.fullScreen === true }),
  'window.closeRequest': () => ({}),
  'notify.click': (p) => (typeof p?.channelId === 'string' ? { channelId: id(p.channelId), messageId: typeof p.messageId === 'string' ? id(p.messageId) : null } : null),
  'call.state': (c) => cleanCall(c),
  'memberRelay.changed': (r) => cleanMemberRelay(r),
  'deviceLink.state': (r) => cleanDeviceLinkState(r),
  'account.deviceAdded': (r) => cleanDeviceAdded(r),
  typing: (t) => cleanTyping(t),
  'serverRestore.changed': (r) => cleanServerRestore(r),
  'voice.rooms': (p) => {
    const rooms = cleanVoiceRooms(p?.serverId, p?.rooms);
    return rooms ? { serverId: p.serverId, rooms } : null;
  },
  // For the voice engine: anything malformed is dropped, never coerced.
  'call.signal': (s) => {
    const kind = (['offer', 'answer', 'ice'] as const).find((k) => k === s?.kind);
    if (!kind || typeof s?.from !== 'string' || !/^[0-9a-f]{64}$/.test(s.from)) return null;
    if (typeof s.payload !== 'string' || s.payload.length > 12 * 1024) return null;
    if (kind !== 'ice' && s.fingerprintVerified !== true) return null;
    return { from: s.from, kind, payload: s.payload, fingerprintVerified: s.fingerprintVerified === true };
  },
  'core.status': (s) => {
    // The STUN URL only if it is a plain stun:/stuns: one (TURN, credentials: dropped).
    const stunUrl = cleanStunUrl(s?.stunUrl);
    return {
      state: s?.state === 'up' || s?.state === 'down' ? s.state : 'starting',
      detail: (['missing', 'start-failed', 'crashed', 'crash-loop', 'keyring'] as const).find((d) => d === s?.detail),
      ...(stunUrl ? { stunUrl } : {}),
      // G-81 B: on only for an exact true.
      ...(s?.voiceP2p === true ? { voiceP2p: true } : {}),
    };
  },
  // 0.7.0: the notes for the required-update banner's "What's new", the same
  // plain text rule as update.installed.
  'update.ready': (u) => ({
    version: cleanName(u.version, 32),
    waitingForCall: u.waitingForCall === true,
    notes: typeof u.notes === 'string' ? cleanText(u.notes, 2000, 30).text : null,
  }),
  // Release notes come from the signed manifest, but they are still shown as
  // plain text only, clipped like a message.
  'update.installed': (u) => ({
    version: cleanName(u.version, 32),
    notes: typeof u.notes === 'string' ? cleanText(u.notes, 2000, 30).text : null,
  }),
  'update.rolledBack': (u) => ({ failed: cleanName(u.failed, 32), running: cleanName(u.running, 32) }),
  'update.gate': (g) => cleanUpdateGate(g),
};

/** #577: main's gate. Only exact booleans count; the version is a plain short name or null. */
export function cleanUpdateGate(g: UpdateGate | null | undefined): UpdateGate {
  return {
    required: g?.required === true,
    version: typeof g?.version === 'string' ? cleanName(g.version, 32) || null : null,
    active: g?.active === true,
    phase: g?.phase === 'gated' ? 'gated' : 'none',
    endedCall: g?.endedCall === true,
    // Only main's 25 % steps; anything else reads as "not downloading".
    downloadPercent: [0, 25, 50, 75, 100].includes(g?.downloadPercent as number) ? (g?.downloadPercent as number) : null,
    // 0.7.0: only the known reasons; an older main sends none, which is 'required'.
    reason: g?.reason === 'checking' || g?.reason === 'unverified' ? g.reason : 'required',
    lastVerifiedAt: typeof g?.lastVerifiedAt === 'number' && Number.isFinite(g.lastVerifiedAt) && g.lastVerifiedAt >= 0 ? g.lastVerifiedAt : null,
  };
}

/** The core as the UI sees it: same API, every peer-supplied value cleaned. */
export function guardCore(core: CoreApi): CoreApi {
  const wrap =
    <A extends unknown[], R>(fn: (...a: A) => Promise<R>, clean: (r: R) => R) =>
    async (...a: A) =>
      clean(await fn.apply(core, a));
  const maybe = <T>(clean: (x: T) => T) => (x: T | null) => (x ? clean(x) : x);

  const overrides: Partial<CoreApi> = {
    getIdentity: wrap(core.getIdentity, maybe(cleanIdentity)),
    createIdentity: wrap(core.createIdentity, (r) => ({ ...r, identity: cleanIdentity(r.identity) })),
    restoreIdentity: wrap(core.restoreIdentity, cleanIdentity),
    updateProfile: wrap(core.updateProfile, cleanIdentity),
    listServers: wrap(core.listServers, (l) => l.map(cleanServer)),
    listChannels: wrap(core.listChannels, (l) => l.map(cleanChannel)),
    moveChannel: wrap(core.moveChannel, (l) => l.map(cleanChannel)),
    createChannel: wrap(core.createChannel, cleanChannel),
    updateChannel: wrap(core.updateChannel, cleanChannel),
    setChannelTopic: wrap(core.setChannelTopic, cleanChannel),
    listMembers: wrap(core.listMembers, (l) => l.map(cleanMember)),
    createServer: wrap(core.createServer, cleanServer),
    renameServer: wrap(core.renameServer, cleanServer),
    setAgeRestriction: wrap(core.setAgeRestriction, cleanServer),
    countAgeAffected: wrap(core.countAgeAffected, (r) => ({ count: count(r?.count) })),
    relayHealth: wrap(core.relayHealth, cleanRelayHealth),
    setServerIcon: wrap(core.setServerIcon, cleanServer),
    setServerDescription: wrap(core.setServerDescription, cleanServer),
    getUpdateNeeded: wrap(core.getUpdateNeeded, (l) => (Array.isArray(l) ? l.filter((x): x is string => typeof x === 'string').map(id) : [])),
    createInvite: wrap(core.createInvite, (r) => ({ ...r, id: id(r.id), link: cleanLink(r.link), expiresAt: when(r.expiresAt) })),
    createPersonalInvite: wrap(core.createPersonalInvite, (r) => ({ ...r, id: id(r.id), link: cleanLink(r.link), expiresAt: when(r.expiresAt), maxUses: 1 })),
    listInvites: wrap(core.listInvites, (l) => l.map(cleanInvite)),
    listBlocked: wrap(core.listBlocked, cleanBlockedList),
    listReports: wrap(core.listReports, cleanReports),
    getUpdateGate: wrap(core.getUpdateGate, cleanUpdateGate),
    checkUpdate: wrap(core.checkUpdate, (r) => (typeof r === 'string' && /^[a-z][a-z-]{0,39}$/.test(r) ? r : 'internal')),
    getReportEvidence: wrap(core.getReportEvidence, cleanReportEvidence),
    reportContent: wrap(core.reportContent, (r) => ({ reportId: id(r?.reportId), recipients: count(r?.recipients) })),
    listRemovedMembers: wrap(core.listRemovedMembers, (l) =>
      Array.isArray(l) ? l.map(cleanRemovedMember).filter((r): r is RemovedMember => r !== null) : [],
    ),
    joinServer: wrap(core.joinServer, cleanJoin),
    joinCall: wrap(core.joinCall, cleanCall),
    listVoiceRooms: (serverId: Id) =>
      core.listVoiceRooms(serverId).then((l) => {
        const rooms = cleanVoiceRooms(serverId, l);
        if (!rooms) throw { code: 'internal' };
        return rooms;
      }),
    createVoiceRoom: wrap(core.createVoiceRoom, cleanCall),
    getSettings: () => core.getSettings().then(cleanCoreSettings),
    // G-30: an index, nothing else; anything malformed is the core's error.
    locateMessage: (serverId: Id, channelId: Id, messageId: Id) =>
      core.locateMessage(serverId, channelId, messageId).then((r) => {
        const index = r?.index;
        if (typeof index !== 'number' || !Number.isInteger(index) || index < 0) throw { code: 'internal' };
        return { index };
      }),
    getServerRestore: () =>
      core.getServerRestore().then((r) => {
        const clean = cleanServerRestore(r);
        if (!clean) throw { code: 'internal' };
        return clean;
      }),
    startDeviceLink: () =>
      core.startDeviceLink().then((r) => {
        const clean = cleanDeviceLinkOffer(r);
        if (!clean) throw { code: 'internal' };
        return clean;
      }),
    beginDeviceApproval: (qrOrCode: string) =>
      core.beginDeviceApproval(qrOrCode).then((r) => {
        const clean = cleanDeviceApproval(r);
        if (!clean) throw { code: 'internal' };
        return clean;
      }),
    getMemberRelay: () => core.getMemberRelay().then(mustRelay),
    setMemberRelay: (setting) => core.setMemberRelay(setting).then(mustRelay),
    setMemberRelayCap: (mb) => core.setMemberRelayCap(mb).then(mustRelay),
    setPortMap: (on) => core.setPortMap(on).then(mustRelay),
    getMessages: wrap(core.getMessages, cleanRange),
    sendMessage: wrap(core.sendMessage, cleanMessage),
    on: <E extends CoreEventName>(event: E, handler: (p: CoreEvents[E]) => void) => {
      const clean = EVENT_CLEANERS[event] as ((p: CoreEvents[E]) => CoreEvents[E] | null) | undefined;
      return core.on(
        event,
        clean
          ? (p) => {
              const c = clean(p);
              if (c !== null) handler(c);
            }
          : handler,
      );
    },
  };
  // Everything else (commands that only send) goes straight to the core.
  return new Proxy(core, {
    get(target, prop, receiver) {
      if (Object.hasOwn(overrides, prop)) return overrides[prop as keyof CoreApi];
      const v = Reflect.get(target, prop, receiver);
      return typeof v === 'function' ? v.bind(target) : v;
    },
  });
}

/**
 * Reduces a name to how it looks rather than what it is, so "Μοrаn" (Greek
 * Mu, Cyrillic a) and "Moran" compare equal. Used to warn about members whose
 * name copies the owner's; the identity code next to every name is the real
 * proof of who someone is.
 */
export function nameSkeleton(name: string): string {
  let s = name.normalize('NFKD').replace(/\p{M}/gu, '').toLowerCase();
  s = Array.from(s, (ch) => CONFUSABLE[ch] ?? ch).join('');
  return s
    .replace(/[^\p{L}\p{N}]/gu, '')
    .replace(/rn/g, 'm')
    .replace(/vv/g, 'w')
    .replace(/cl/g, 'd');
}

const CONFUSABLE: Record<string, string> = {
  // Cyrillic
  а: 'a', в: 'b', е: 'e', ё: 'e', з: '3', і: 'l', ї: 'l', ј: 'j', к: 'k', м: 'm', н: 'h', о: 'o', р: 'p',
  с: 'c', т: 't', у: 'y', х: 'x', ѕ: 's', һ: 'h', ԁ: 'd', ԛ: 'q', ԝ: 'w', ь: 'b', ӏ: 'l',
  // Greek
  α: 'a', β: 'b', γ: 'y', ε: 'e', ζ: 'z', η: 'n', ι: 'l', κ: 'k', μ: 'm', ν: 'v', ο: 'o', ρ: 'p',
  τ: 't', υ: 'u', χ: 'x', ω: 'w',
  // Latin and digits that pass for each other
  i: 'l', '1': 'l', '|': 'l', '0': 'o',
  // Hebrew letters that are easy to mix up at small sizes
  ן: 'ו', ר: 'ד', ח: 'ה', ם: 'ס',
};
