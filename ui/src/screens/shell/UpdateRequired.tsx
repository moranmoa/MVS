// #577 / #622 (docs/ux/specs/update-required.md §1–3): my running version was
// revoked, so main allows only reads and the update. The app stays open on its
// own content, read-only, under a banner with no close and no "later".
// 0.7.0 (docs/ux/specs/launch-update-check.md): main also holds the app while
// the launch check runs ('checking': a slim bar after 2 s, the draft typeable),
// and when no check has worked for over 7 days ('unverified': the same banner
// layout, "Can't check for updates", never saying an update exists).

import { useEffect, useState } from 'react';
import { FormattedMessage, useIntl } from 'react-intl';
import { useAppStore } from '../../app/App';
import { useStore } from '../../app/store';
import { isCoreError, useCore } from '../../core';
import { RefreshIcon, WarningIcon } from '../../components/icons';
import { paragraphs, useUiDir } from '../../app/textDir';

/** The hidden reason every disabled control points at (aria-describedby). */
export const UPDATE_REASON_ID = 'update-required-reason';

/** Re-check every 15 minutes while nothing is staged ("not available yet" keeps checking). */
const RECHECK_MS = 15 * 60_000;

/** launch-update-check §1: the slim bar shows only if the check takes longer than this. */
const CHECKING_BAR_AFTER_MS = 2000;

export type GateMode = 'none' | 'required' | 'checking' | 'unverified';

/** Why main holds the app, if it does. */
export function useGateMode(): GateMode {
  return useStore(useAppStore(), (s) => {
    const g = s.gate;
    if (g?.required === true) return 'required';
    if (g?.active && g.reason === 'unverified') return 'unverified';
    // TL: main holds the app (active, not required) for a reason this UI doesn't
    // know: fail closed, read-only like 'checking' (main sends only the two today).
    if (g?.active) return 'checking';
    return 'none';
  });
}

/** The reason every disabled control gives, per mode. */
export function gateReasonId(mode: GateMode): string {
  return mode === 'checking' ? 'update.checking.disabled' : mode === 'unverified' ? 'update.unverified.disabled' : 'update.required.disabled';
}

/** Is main holding the app (required, checking or unverified)? Everything that writes or connects is off then. */
export function useUpdateRequired(): boolean {
  return useGateMode() !== 'none';
}

/**
 * Props for a control that writes or connects: while an update is required it
 * stays in place and focusable, with `aria-disabled` and the reason on hover
 * and focus, and a click does nothing.
 */
export function useReadOnlyProps() {
  const mode = useGateMode();
  const intl = useIntl();
  if (mode === 'none') return {};
  const block = (e: { preventDefault(): void; stopPropagation(): void }) => {
    e.preventDefault();
    e.stopPropagation();
  };
  return {
    'aria-disabled': true as const,
    'aria-describedby': UPDATE_REASON_ID,
    title: intl.formatMessage({ id: gateReasonId(mode) }),
    onClickCapture: block,
  };
}

type Line = 'downloading' | 'ready' | 'offline' | 'checkClock' | 'notAvailable' | 'failed';

/** The window's own close (the desktop app quits with its last window). */
function quit() {
  const b = window.mvs as unknown as { windowControl?: (a: 'close') => Promise<boolean> } | undefined;
  if (typeof b?.windowControl === 'function') void b.windowControl('close');
  else window.close();
}

/** The banner in the app's top slot for whatever main holds the app for. */
export function UpdateRequiredBanner() {
  const mode = useGateMode();
  if (mode === 'checking') return <CheckingBar />;
  if (mode === 'unverified') return <UnverifiedBanner />;
  return <RequiredBanner />;
}

/** §1: nothing for 2 s (most checks end sooner), then a neutral one-line bar; the reason is there from the start. */
function CheckingBar() {
  const intl = useIntl();
  const [shown, setShown] = useState(false);
  useEffect(() => {
    const t = setTimeout(() => setShown(true), CHECKING_BAR_AFTER_MS);
    return () => clearTimeout(t);
  }, []);
  return (
    <>
      {shown && (
        <section className="banner update-checking" aria-label={intl.formatMessage({ id: 'update.checking' })}>
          <span className="update-checking-spinner" aria-hidden="true" />
          <p role="status">
            <FormattedMessage id="update.checking" />
          </p>
        </section>
      )}
      <span id={UPDATE_REASON_ID} hidden>
        {intl.formatMessage({ id: 'update.checking.disabled' })}
      </span>
    </>
  );
}

/** §2: no check has worked for over 7 days. The required banner's layout; it never says an update exists. */
function UnverifiedBanner() {
  const store = useAppStore();
  const intl = useIntl();
  const gate = useStore(store, (s) => s.gate);
  const check = useStore(store, (s) => s.updateCheck);
  const checking = useStore(store, (s) => s.checkingUpdate);
  // A Try again ended and the gate is still unverified: "didn't work".
  const [failed, setFailed] = useState(false);
  const retry = async () => {
    setFailed(false);
    await store.checkUpdate();
    setFailed(true);
  };
  const line = checking ? 'update.unverified.checking' : check === 'check-clock' ? 'update.required.checkClock' : failed ? 'update.unverified.failed' : 'update.unverified.hint';
  const last = gate?.lastVerifiedAt ?? null;
  return (
    <section className="banner update-required update-unverified" aria-labelledby="update-unverified-title">
      {/* UX: ⚠, not the update icon: this state never says an update exists. */}
      <WarningIcon />
      <div className="update-required-text">
        <p id="update-unverified-title" className="update-required-title">
          <FormattedMessage id="update.unverified.title" />
        </p>
        <p>
          <FormattedMessage id="update.unverified.body" />
        </p>
        <p className="update-required-line" role="status">
          <FormattedMessage id={line} />
        </p>
        {last !== null && (
          <details className="update-required-details">
            <summary>
              <FormattedMessage id="update.required.details" />
            </summary>
            <FormattedMessage id="update.unverified.lastCheck" values={{ date: intl.formatDate(last, { dateStyle: 'long' }) }} />
          </details>
        )}
        <p className="update-required-manual">
          {/* The same fixed releases page as update-required §1 (another network may reach it). */}
          <a href="https://github.com/moranmoa/MVS/releases" target="_blank" rel="noopener noreferrer">
            <FormattedMessage id="update.required.manual" />
          </a>
        </p>
        <span id={UPDATE_REASON_ID} hidden>
          {intl.formatMessage({ id: 'update.unverified.disabled' })}
        </span>
      </div>
      <div className="update-required-actions">
        <button type="button" className="primary small" disabled={checking} onClick={() => void retry()}>
          <FormattedMessage id="update.required.retry" />
        </button>
        <button type="button" className="secondary small" onClick={quit}>
          <FormattedMessage id="update.required.quit" />
        </button>
      </div>
    </section>
  );
}

function RequiredBanner() {
  const store = useAppStore();
  const core = useCore();
  const intl = useIntl();
  const gate = useStore(store, (s) => s.gate);
  const staged = useStore(store, (s) => s.update);
  const check = useStore(store, (s) => s.updateCheck);
  const checking = useStore(store, (s) => s.checkingUpdate);
  const uiDir = useUiDir();
  const [running, setRunning] = useState<string | null>(null);

  useEffect(() => {
    let live = true;
    core
      .getAppInfo()
      .then((i) => live && setRunning(i.version))
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [core]);

  // Until something is staged: a check now, then every 15 minutes (main throttles to 30 s).
  const required = gate?.required === true;
  useEffect(() => {
    if (!required || staged) return;
    void store.checkUpdate();
    const t = setInterval(() => void store.checkUpdate(), RECHECK_MS);
    return () => clearInterval(t);
  }, [required, staged, store]);

  if (!required) return null;

  const line: Line = staged
    ? 'ready'
    : check === 'offline'
      ? 'offline'
      : check === 'check-clock'
        ? 'checkClock'
        : check === 'failed'
          ? 'failed'
          : !gate.version
            ? 'notAvailable'
            : 'downloading';
  const canRetry = line === 'offline' || line === 'checkClock' || line === 'failed';
  // §2: the states where waiting may not help (a clock fix does, so not check-clock).
  const manual = line === 'offline' || line === 'notAvailable' || line === 'failed';

  return (
    <section className="banner update-required" aria-labelledby="update-required-title">
      <RefreshIcon />
      <div className="update-required-text">
        <p role="status" id="update-required-title" className="update-required-title">
          <FormattedMessage id="update.required.title" />
        </p>
        <p>
          <FormattedMessage id="update.required.body" />
        </p>
        <p className="update-required-line">
          <FormattedMessage id={`update.required.${line}`} />
          {/* §2/§6: main's 25 % steps while downloading (null: not known yet, or done). */}
          {line === 'downloading' && gate.downloadPercent !== null && (
            <span
              className="update-required-progress"
              role="progressbar"
              aria-label={intl.formatMessage({ id: 'update.required.downloading' })}
              aria-valuemin={0}
              aria-valuemax={100}
              aria-valuenow={gate.downloadPercent}
            >
              <span className="update-required-bar" aria-hidden="true">
                <span style={{ inlineSize: `${gate.downloadPercent}%` }} />
              </span>
              <bdi dir="ltr">{`${gate.downloadPercent}%`}</bdi>
            </span>
          )}
        </p>
        {line === 'ready' && staged?.notes && (
          // SL: the signed notes as text nodes only: no Markdown, no links, no HTML.
          <details className="update-required-details update-required-notes">
            <summary>
              <FormattedMessage id="update.whatsNew" />
            </summary>
            <p className="update-notes">
              {paragraphs(staged.notes, uiDir).map((l, i) => (
                <span key={i} className="msg-line user-text" dir={l.dir}>
                  {l.text}
                </span>
              ))}
            </p>
          </details>
        )}
        {running && gate.version && (
          <details className="update-required-details">
            <summary>
              <FormattedMessage id="update.required.details" />
            </summary>
            <bdi dir="ltr">{`${running} → ${gate.version}`}</bdi>
          </details>
        )}
        {manual && (
          <p className="update-required-manual">
            {/* The public releases page, a fixed literal (security.test: no built hrefs). On desktop a
                new window goes through main's open-in-browser prompt (setWindowOpenHandler → openExternal). */}
            <a href="https://github.com/moranmoa/MVS/releases" target="_blank" rel="noopener noreferrer">
              <FormattedMessage id="update.required.manual" />
            </a>
          </p>
        )}
        <span id={UPDATE_REASON_ID} hidden>
          {intl.formatMessage({ id: 'update.required.disabled' })}
        </span>
      </div>
      <div className="update-required-actions">
        {(line === 'downloading' || line === 'ready') && (
          <button
            type="button"
            className="primary small"
            disabled={line !== 'ready'}
            onClick={() => core.restartToUpdate().catch((e) => isCoreError(e) && store.updateRefused(e.code))}
          >
            <FormattedMessage id="update.required.update" />
          </button>
        )}
        {canRetry && (
          <button type="button" className="secondary small" disabled={checking} onClick={() => void store.checkUpdate()}>
            <FormattedMessage id="update.required.retry" />
          </button>
        )}
        <button type="button" className="secondary small" onClick={quit}>
          <FormattedMessage id="update.required.quit" />
        </button>
      </div>
    </section>
  );
}
