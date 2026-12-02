// Member relays, slice 1 (design #368, member-relays-slice1.md): the Settings →
// Privacy toggle, and the one-time disclosure the first time relaying is on.

import { useEffect, useId, useRef, useState } from 'react';
import { FormattedMessage, useIntl } from 'react-intl';
import { useAppStore } from '../../app/App';
import { useStore } from '../../app/store';
import { Dialog } from '../../components/common';
import { useCore, type MemberRelay, type MemberRelaySetting, type PortMapState } from '../../core';
import { MEMBER_RELAY_CAP_MAX_MB, MEMBER_RELAY_CAP_MIN_MB } from '../../core/sanitize';

/** The owner's choices for the daily limit (MB); 2 GB is the default. */
const CAPS = [1024, 2048, 5120, 10240, 20480];
const DEFAULT_CAP = 2048;

/** "2 GB", "512 MB", "2.5 GB". */
export function capText(mb: number): string {
  if (mb < 1024) return `${mb} MB`;
  const gb = mb / 1024;
  return `${Number.isInteger(gb) ? gb : Number(gb.toFixed(2))} GB`;
}

/** The reasons that turn the switch off (and say why). */
const REASON_TEXT = {
  minor: 'memberRelay.reason.minor',
  'relay-only': 'memberRelay.reason.relayOnly',
  'global-off': 'memberRelay.reason.globalOff',
} as const;

/** UX #574 (SL): battery and metered change during the day, so they pause relaying; the switch keeps the choice. */
export const isPause = (reason: MemberRelay['reason']): boolean => reason === 'metered' || reason === 'on-battery';

/** "Relay for your members is on": OK acknowledges it, Turn off sets "off". */
export function MemberRelayDisclosure({ open, onClose }: { open: boolean; onClose: () => void }) {
  const core = useCore();
  const store = useAppStore();
  const intl = useIntl();
  const bodyId = useId();
  const okRef = useRef<HTMLButtonElement>(null);
  const quota = useStore(store, (s) => s.memberRelay?.dailyCapMb ?? DEFAULT_CAP);
  useEffect(() => {
    if (open) okRef.current?.focus();
  }, [open]);
  const finish = async (turnOff: boolean) => {
    onClose();
    try {
      if (turnOff) store.setMemberRelay(await core.setMemberRelay('off'));
      await core.markMemberRelayDisclosureSeen();
      const now = store.getState().memberRelay;
      if (now) store.setMemberRelay({ ...now, disclosureSeen: true });
    } catch {
      store.showFlash('error.generic');
    }
  };
  return (
    <Dialog open={open} onClose={onClose} title={intl.formatMessage({ id: 'memberRelay.disclosure.title' })} describedBy={bodyId} className="member-relay-disclosure">
      <p id={bodyId}>
        <FormattedMessage id="memberRelay.disclosure.body" values={{ quota: capText(quota) }} />
      </p>
      <div className="actions">
        <button type="button" className="primary" ref={okRef} onClick={() => void finish(false)}>
          <FormattedMessage id="memberRelay.disclosure.ok" />
        </button>
        <button type="button" className="secondary" onClick={() => void finish(true)}>
          <FormattedMessage id="memberRelay.disclosure.turnOff" />
        </button>
      </div>
    </Dialog>
  );
}

/**
 * PO: relaying must not start before the disclosure was shown once, so the
 * core keeps `effective` false until it is acknowledged (any setting). The
 * toggle, the daily limit and the disclosure follow what the setting would
 * do: no reason, and "on", or "auto" for an owner or admin.
 */
export function wouldRelay(r: MemberRelay): boolean {
  return r.effective || ((!r.reason || isPause(r.reason)) && (r.setting === 'on' || (r.setting === 'auto' && r.role)));
}

/** At start or on a change: the disclosure, once, the first time relaying is (or would be) on; then R1b's port-map ask. */
export function MemberRelayFirstRun() {
  const store = useAppStore();
  const due = useStore(store, (s) => !!s.memberRelay && wouldRelay(s.memberRelay) && !s.memberRelay.disclosureSeen);
  // Never to a minor, in relay-only, under global off, or while paused (UX #649).
  const ask = useStore(store, (s) => !!s.memberRelay?.portMap?.ask && !blockingReason(s.memberRelay) && !isPause(s.memberRelay?.reason));
  const [dismissed, setDismissed] = useState(false);
  const [askDismissed, setAskDismissed] = useState(false);
  return (
    <>
      <MemberRelayDisclosure open={due && !dismissed} onClose={() => setDismissed(true)} />
      <PortMapAsk open={ask && !due && !askDismissed} onClose={() => setAskDismissed(true)} />
    </>
  );
}

const blockingReason = (r: MemberRelay | null): boolean => !!r?.reason && !isPause(r.reason);

/**
 * R1b (owner v2 §1, SL on #639): asked once, while no choice has been made and
 * relaying is on: the "on" setting's upgrade prompt, or under "auto" when this
 * computer hasn't been reachable for 5 minutes. Either answer is the choice
 * (setPortMap); closing it only hides it until the next start.
 */
function PortMapAsk({ open, onClose }: { open: boolean; onClose: () => void }) {
  const core = useCore();
  const store = useAppStore();
  // The upgrade prompt for "on"; under "auto" the ask means this computer hasn't been reachable.
  const chosenOn = useStore(store, (st) => st.memberRelay?.setting === 'on');
  // PO: a yes shows the home IP, so the safe choice has the focus (after showModal moves it).
  const notNowRef = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (!open) return;
    const t = setTimeout(() => notNowRef.current?.focus());
    return () => clearTimeout(t);
  }, [open]);
  const intl = useIntl();
  const bodyId = useId();
  const answer = async (on: boolean) => {
    onClose();
    try {
      store.setMemberRelay(await core.setPortMap(on));
    } catch {
      store.showFlash('error.generic');
    }
  };
  return (
    <Dialog open={open} onClose={onClose} title={intl.formatMessage({ id: 'portMap.ask.title' })} describedBy={bodyId}>
      <div id={bodyId}>
        <p>
          <FormattedMessage id={chosenOn ? 'portMap.ask.upgrade' : 'portMap.ask.unreachable'} />
        </p>
        <p className="muted small port-map-ask-hint">
          <FormattedMessage id="portMap.hint" />
        </p>
      </div>
      <div className="actions">
        <button type="button" className="primary" onClick={() => void answer(true)}>
          <FormattedMessage id="portMap.ask.yes" />
        </button>
        {/* "Not now" only records that it was asked (setPortMap(false) = the default off); the switch stays the way in. */}
        <button ref={notNowRef} type="button" className="secondary" onClick={() => void answer(false)}>
          <FormattedMessage id="portMap.ask.no" />
        </button>
      </div>
    </Dialog>
  );
}

const PORT_STATUS = {
  asking: 'portMap.status.asking',
  on: 'portMap.status.on',
  refused: 'portMap.status.refused',
  'not-possible': 'portMap.status.notPossible',
  unavailable: 'portMap.status.unavailable',
} as const;

/** The status line's string: "on" isn't "reachable" (PM5), so checking until R1 proves it; refused/unavailable name the listen port when the core has one (#657). */
function portStatusId(state: Exclude<PortMapState, { kind: 'off' }>, reachable: boolean): string {
  if (state.kind === 'on') return reachable ? 'portMap.status.on' : 'portMap.status.onChecking';
  if (state.kind === 'refused' && state.port !== undefined) return 'portMap.status.refusedPort';
  if (state.kind === 'unavailable' && state.port !== undefined) return 'portMap.status.unavailablePort';
  return PORT_STATUS[state.kind];
}

/**
 * R1b (relay-in-app §3): "Open a port on my router", a child of the relay
 * switch. Shown while relaying is chosen (or turned off by a reason, then
 * disabled); off by default; its hint is the consent text and always shows.
 * The status line only while it's on and relaying isn't paused (no port is
 * mapped then). No address anywhere (PM11): the port is the one detail.
 */
function PortMapSetting({ relay }: { relay: MemberRelay }) {
  const store = useAppStore();
  const core = useCore();
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  const pm = relay.portMap;
  const blocked = blockingReason(relay);
  if (!pm || !(wouldRelay(relay) || blocked)) return null;
  const set = async (on: boolean) => {
    setBusy(true);
    setFailed(false);
    try {
      store.setMemberRelay(await core.setPortMap(on));
    } catch {
      setFailed(true);
    } finally {
      setBusy(false);
    }
  };
  const showStatus = pm.on && !blocked && !isPause(relay.reason) && pm.state.kind !== 'off';
  return (
    <div className="stack port-map">
      <label className="switch-row">
        <span>
          <FormattedMessage id="portMap.label" />
        </span>
        <input
          type="checkbox"
          role="switch"
          className="switch"
          checked={pm.on && !blocked}
          disabled={busy || blocked}
          aria-describedby={`port-map-hint${blocked ? ' member-relay-reason' : ''}${showStatus ? ' port-map-status' : ''}`}
          onChange={(e) => void set(e.target.checked)}
        />
      </label>
      <p id="port-map-hint" className="muted small">
        <FormattedMessage id="portMap.hint" />
      </p>
      {showStatus && pm.state.kind !== 'off' && (
        <p id="port-map-status" className="small" role="status">
          <FormattedMessage
            // "on" isn't "reachable" (PM5): checking until R1 proves it.
            id={portStatusId(pm.state, relay.reachable)}
            values={{ port: 'port' in pm.state && pm.state.port !== undefined ? String(pm.state.port) : '', ltr: (c) => <bdi dir="ltr">{c}</bdi> }}
          />
        </p>
      )}
      {failed && (
        <p className="error small" role="alert">
          <FormattedMessage id="portMap.failed" />
        </p>
      )}
    </div>
  );
}

/**
 * Settings → Privacy: the toggle shows what is on now; a reason turns it off and
 * says why. A pause (battery, metered) keeps the choice and says "paused".
 */
export function MemberRelaySetting() {
  const store = useAppStore();
  const core = useCore();
  const relay = useStore(store, (s) => s.memberRelay);
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  const [explain, setExplain] = useState(false);
  if (!relay) return null;
  const set = async (setting: MemberRelaySetting) => {
    setBusy(true);
    setFailed(false);
    try {
      store.setMemberRelay(await core.setMemberRelay(setting));
    } catch {
      setFailed(true);
    } finally {
      setBusy(false);
    }
  };
  const paused = isPause(relay.reason) && wouldRelay(relay);
  const blocked = !!relay.reason && !isPause(relay.reason);
  return (
    <div className="stack member-relay">
      <label className="switch-row">
        <span>
          <FormattedMessage id="memberRelay.label" />
        </span>
        <input
          type="checkbox"
          role="switch"
          className="switch"
          checked={wouldRelay(relay)}
          disabled={busy || blocked}
          aria-describedby={`member-relay-hint${blocked || paused ? ' member-relay-reason' : ''}`}
          onChange={(e) => void set(e.target.checked ? 'on' : 'off')}
        />
      </label>
      {paused && (
        <p id="member-relay-reason" className="muted small" role="status">
          <FormattedMessage id="memberRelay.paused" />
        </p>
      )}
      {blocked && (
        <p id="member-relay-reason" className="muted small">
          <FormattedMessage id={REASON_TEXT[relay.reason as keyof typeof REASON_TEXT]} />
          {relay.reason === 'relay-only' && (
            <>
              {' '}
              <button type="button" className="link small" onClick={() => store.openSettings('privacy')}>
                <FormattedMessage id="privacy.relayOnly.open" />
              </button>
            </>
          )}
        </p>
      )}
      <p id="member-relay-hint" className="muted small">
        <FormattedMessage id={relay.role ? 'memberRelay.hintRole' : 'memberRelay.hint'} />{' '}
        <button type="button" className="link small" onClick={() => setExplain(true)}>
          <FormattedMessage id="memberRelay.disclosure.show" />
        </button>
      </p>
      {wouldRelay(relay) && <DailyCap relay={relay} />}
      <PortMapSetting relay={relay} />
      {relay.setting !== 'auto' && !blocked && (
        <button type="button" className="link small member-relay-default" disabled={busy} onClick={() => void set('auto')}>
          <FormattedMessage id="memberRelay.backToDefault" />
        </button>
      )}
      {failed && (
        <p className="error small" role="alert">
          <FormattedMessage id="invite.failed" />
        </p>
      )}
      <MemberRelayDisclosure open={explain} onClose={() => setExplain(false)} />
    </div>
  );
}

/** Under the toggle while relaying: the daily limit, a preset or a custom number of GB. */
function DailyCap({ relay }: { relay: MemberRelay }) {
  const store = useAppStore();
  const core = useCore();
  const intl = useIntl();
  const preset = CAPS.includes(relay.dailyCapMb);
  const [custom, setCustom] = useState(!preset);
  const [gb, setGb] = useState(String(relay.dailyCapMb / 1024));
  const [failed, setFailed] = useState(false);
  const save = async (mb: number) => {
    setFailed(false);
    try {
      store.setMemberRelay(await core.setMemberRelayCap(mb));
    } catch {
      setFailed(true);
    }
  };
  const saveCustom = () => {
    const mb = Math.round(Number(gb) * 1024);
    if (!Number.isFinite(mb) || mb < MEMBER_RELAY_CAP_MIN_MB || mb > MEMBER_RELAY_CAP_MAX_MB) return setFailed(true);
    if (mb !== relay.dailyCapMb) void save(mb);
  };
  return (
    <div className="member-relay-cap">
      <label className="field">
        <span>
          <FormattedMessage id="memberRelay.cap" />
        </span>
        <select
          value={custom ? 'custom' : String(relay.dailyCapMb)}
          onChange={(e) => {
            if (e.target.value === 'custom') return setCustom(true);
            setCustom(false);
            void save(Number(e.target.value));
          }}
        >
          {CAPS.map((mb) => (
            <option key={mb} value={mb}>
              {mb === DEFAULT_CAP ? intl.formatMessage({ id: 'memberRelay.capDefault' }, { size: capText(mb) }) : capText(mb)}
            </option>
          ))}
          <option value="custom">{intl.formatMessage({ id: 'memberRelay.capCustom' })}</option>
        </select>
      </label>
      {custom && (
        <label className="field">
          <span>
            <FormattedMessage id="memberRelay.capCustomLabel" />
          </span>
          <input
            type="number"
            inputMode="decimal"
            dir="ltr"
            min={MEMBER_RELAY_CAP_MIN_MB / 1024}
            max={MEMBER_RELAY_CAP_MAX_MB / 1024}
            step={0.25}
            value={gb}
            aria-describedby="member-relay-cap-range"
            aria-invalid={failed || undefined}
            onChange={(e) => setGb(e.target.value)}
            onBlur={saveCustom}
            onKeyDown={(e) => e.key === 'Enter' && saveCustom()}
          />
        </label>
      )}
      <p id="member-relay-cap-range" className={failed ? 'error small' : 'muted small'} role={failed ? 'alert' : undefined}>
        {/* UX: each value isolated LTR; "מ-" and "עד" stay outside (en's string has no tags). */}
        <FormattedMessage id="memberRelay.capRange" values={{ ltr: (c) => <bdi dir="ltr">{c}</bdi> }} />
      </p>
    </div>
  );
}
