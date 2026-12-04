import { createContext, useContext, useEffect } from 'react';
import type { CoreApi, CoreEventName, CoreEvents } from './api';
import { createIpcCore, hasDesktopBridge } from './ipc';
import { MockCore, type MockOptions } from './mock';
import type { RelayHealth } from './types';

/** The demo's relay-health chip (screenshots): an exact value, else none. */
function relayHealthParam(params: URLSearchParams): RelayHealth | undefined {
  const colour = (['good', 'fair', 'low'] as const).find((c) => c === params.get('relayHealth'));
  if (!colour) return undefined;
  const n = Number.parseInt(params.get('relays') ?? '6', 10);
  const countBucket = n >= 6 ? '6+' : ([0, 1, 2, 3, 4, 5] as const).find((b) => b === n) ?? 0;
  return { countBucket, colour, measuring: params.has('measuring') };
}

export type { CoreApi } from './api';
export * from './types';

/**
 * Picks the core implementation. In the desktop app (B1, Electron) the preload
 * script exposes `window.mvs` and the real core is reached over IPC; the URL
 * flags are ignored there. Anywhere else (browser, tests, screenshots) it is
 * the mock. Either way App (src/app/App.tsx) wraps the result in guardCore()
 * once, so what the core returns is cleaned before the UI sees it. Don't wrap
 * it again here, and don't hand App a core any other way.
 *
 * URL flags for the mock (handy for demos and screenshots):
 *   ?demo=1          start signed in with sample servers
 *   ?demo=unchecked  same, but recovery words not checked yet
 *   ?update=<ms>     announce a ready update after <ms>
 *   ?installed=1     a new version was just installed, with release notes
 *   ?rolledBack=1    the last update failed and the previous version is back
 *   ?coreDown=<detail> the desktop shell reports the core down (missing, start-failed, crashed, crash-loop)
 *   ?callError=<code> joinCall/createVoiceRoom fail with call-full, relay-only, in-call-elsewhere, not-implemented or room-cap
 *   ?keyPending=arrive|fail|wait  sends wait for the channel key, then go out, fail or keep waiting (#288)
 *   ?pendingDob=1    a birth-date correction waits its 30 days (B7, #306)
 *   ?signOutKeyring=1 signOut fails with keyring-unavailable (#304)
 *   ?profileError=1  updateProfile fails (B11e)
 *   ?memberRelay=minor|metered|global-off  member relaying is forced off for that reason
 *   ?memberRelayUnseen=1  the member-relay disclosure is not seen yet (shows at start)
 *   ?roomFull=1      the first demo voice room already has 5 people
 *   ?voiceRooms=<n>  each demo server starts with n live voice rooms (default 1, 0–10)
 *   ?stun=<url>      the desktop shell's STUN URL for voice (stun:host:port)
 *   ?inCall=1        restartToUpdate is refused as during a call (not-allowed)
 *   ?fresh=1         forget the stored mock account
 *   ?hostile=1       add attacker-style names and messages (security demo)
 *   ?wordsError=1    showing the recovery words fails (load error state)
 *   ?bidi=1          add the mixed-direction messages of B17 §2 to "כללי"
 */
export function createCore(search = typeof location !== 'undefined' ? location.search : ''): CoreApi {
  if (hasDesktopBridge()) return createIpcCore();
  const params = new URLSearchParams(search);
  const demo = params.get('demo');
  const storage = typeof localStorage !== 'undefined' ? localStorage : undefined;
  if (params.has('fresh')) storage?.removeItem('mvp.mock.v1');
  const update = params.get('update');
  return new MockCore({
    demo: !!demo,
    demoUnchecked: demo === 'unchecked',
    simulateActivity: !!demo && !params.has('still'),
    hostile: params.has('hostile'),
    wordsError: params.has('wordsError'),
    bidi: params.has('bidi'),
    updateAfterMs: update !== null ? Number(update) || 0 : 45_000,
    updateInstalled: params.has('installed'),
    updateRolledBack: params.has('rolledBack'),
    inCall: params.has('inCall'),
    updateRequired: (['downloading', 'ready', 'offline', 'check-clock', 'not-available', 'failed'] as const).find((s) => s === params.get('required')),
    requiredPercent: ([0, 25, 50, 75, 100] as const).find((n) => String(n) === params.get('requiredPercent')),
    requiredNotes: params.has('requiredNotes'),
    ageRemoved: params.has('ageRemoved'),
    // 0.7.0: ?launchCheck=<ms>[&launchOutcome=unverified], ?unverified[&unverifiedRetry=ok|hang].
    launchCheckMs: params.has('launchCheck') ? Number(params.get('launchCheck')) || 0 : undefined,
    launchOutcome: params.get('launchOutcome') === 'unverified' ? 'unverified' : undefined,
    unverified: params.has('unverified'),
    unverifiedRetry: (['fail', 'ok', 'hang'] as const).find((x) => x === params.get('unverifiedRetry')),
    // GAP-29: ?personalInviteUse=<ms>: a personal invite is used that long after it's made.
    personalInviteUseMs: params.has('personalInviteUse') ? Number(params.get('personalInviteUse')) || 0 : undefined,
    // Relay health: ?relayHealth=good|fair|low&relays=0..6&measuring=1 (6 is "6+").
    relayHealth: relayHealthParam(params),
    requiredInCallMs: params.has('requiredInCall') ? Number(params.get('requiredInCall')) || 0 : undefined,
    coreDown: (params.get('coreDown') as MockOptions['coreDown']) ?? undefined,
    callError: (params.get('callError') as MockOptions['callError']) ?? undefined,
    roomFull: params.has('roomFull'),
    voiceRooms: params.has('voiceRooms') ? Math.max(0, Math.min(10, Number(params.get('voiceRooms')) || 0)) : undefined,
    profileError: params.has('profileError'),
    serverIconRateLimited: params.has('serverIconRateLimited'),
    signOutKeyring: params.has('signOutKeyring'),
    pendingDob: params.has('pendingDob'),
    keyPending: (params.get('keyPending') as MockOptions['keyPending']) ?? undefined,
    relayOnly: params.has('relayOnly'),
    abuseAddress: params.has('abuse'),
    reportNoRecipient: params.has('noRecipient'),
    unreadable: params.has('unreadable'),
    typing: params.has('typing') ? Number(params.get('typing')) || 1 : undefined,
    restore: (['searching', 'waiting', 'done'] as const).find((s) => s === params.get('restore')),
    messageGapMs: params.has('gapHours') ? Math.max(0.01, Number(params.get('gapHours')) || 1) * 3_600_000 : undefined,
    deviceLinked: params.has('deviceLinked') ? (params.get('deviceLinked') ?? '') : undefined,
    deviceLink: (['confirm', 'expired', 'failed'] as const).find((s) => s === params.get('deviceLink')),
    portMapState: (['asking', 'on', 'refused', 'not-possible', 'unavailable'] as const).find((s) => s === params.get('portMap')),
    portMapOn: params.has('portMap'),
    portMapAsk: params.has('portMapAsk'),
    unreachable: params.has('unreachable'),
    noListenPort: params.has('noListenPort'),
    memberRelayReason: (['minor', 'metered', 'on-battery', 'global-off'] as const).find((r) => r === params.get('memberRelay')),
    memberRelayUnseen: params.has('memberRelayUnseen'),
    outdatedMembers: params.has('outdated'),
    closedServer: params.has('closed'),
    stunUrl: params.get('stun') ?? undefined,
    voiceP2p: params.has('voiceP2p'),
    storage,
  });
}

export const CoreContext = createContext<CoreApi | null>(null);

export function useCore(): CoreApi {
  const core = useContext(CoreContext);
  if (!core) throw new Error('CoreContext missing');
  return core;
}

/** Subscribes to a core event for the lifetime of the component. */
export function useCoreEvent<E extends CoreEventName>(
  event: E,
  handler: (payload: CoreEvents[E]) => void,
  deps: unknown[] = [],
): void {
  const core = useCore();
  useEffect(() => core.on(event, handler), [core, event, ...deps]); // eslint-disable-line react-hooks/exhaustive-deps
}
