// 0.7.0 (docs/ux/specs/launch-update-check.md §1–2): main holds the app while
// the launch update check runs ('checking': a neutral bar after 2 s, the draft
// typeable, sending held) and when no check has worked for over 7 days
// ('unverified': the required banner's layout, "Can't check for updates").

import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { App } from '../app/App';
import type { Settings } from '../app/settings';
import type { CoreEvents } from '../core/api';
import { MockCore, type MockOptions } from '../core/mock';
import { cleanUpdateGate } from '../core/sanitize';
import { appReady } from './appReady';

vi.mock('../voice', () => ({
  useVoiceEngine: () => ({ ready: true, speaking: {}, peerFailed: {}, setMicMuted: () => {}, inputs: [], outputs: [], setInput: () => {}, setOutput: () => {}, inputLevel: () => 0, deafened: false, setDeafened: () => {}, volumes: {}, setVolume: () => {} }),
}));

const en: Settings = { locale: 'en', theme: 'light', uiScale: 1, fontSize: 15 };
const NOT_HELD: CoreEvents['update.gate'] = { required: false, version: null, active: false, phase: 'none', endedCall: false, downloadPercent: null };

type Emit = { emit: <E extends keyof CoreEvents>(e: E, p: CoreEvents[E]) => void };
const emit = <E extends keyof CoreEvents>(core: MockCore, e: E, p: CoreEvents[E]) => act(() => (core as unknown as Emit).emit(e, p));

async function setup(options: MockOptions = {}) {
  const core = new MockCore({ demo: true, speed: 0, simulateActivity: false, ...options });
  render(<App core={core} initialSettings={en} />);
  await appReady();
  return { core };
}

const checkingBar = () => screen.queryByRole('region', { name: 'Checking for updates…' });
const unverified = () => screen.queryByRole('region', { name: "Can't check for updates" });
const composer = () => screen.getByRole('textbox', { name: /^Message / }) as HTMLTextAreaElement;
const send = () => screen.getByRole('button', { name: 'Send' }) as HTMLButtonElement;

describe('the gate data (sanitizer)', () => {
  it('only the known reasons (none from an older main is "required"); lastVerifiedAt a finite ms or null', () => {
    expect(cleanUpdateGate({ ...NOT_HELD, active: true, reason: 'checking' }).reason).toBe('checking');
    expect(cleanUpdateGate({ ...NOT_HELD, active: true, reason: 'unverified', lastVerifiedAt: 1_700_000_000_000 })).toMatchObject({ reason: 'unverified', lastVerifiedAt: 1_700_000_000_000 });
    expect(cleanUpdateGate(NOT_HELD).reason).toBe('required');
    expect(cleanUpdateGate({ ...NOT_HELD, reason: 'later' as never }).reason).toBe('required');
    for (const bad of [-1, Number.NaN, Infinity, '1700000000000', null, undefined]) {
      expect(cleanUpdateGate({ ...NOT_HELD, reason: 'unverified', lastVerifiedAt: bad as never }).lastVerifiedAt, String(bad)).toBeNull();
    }
  });
});

describe("main's real update.gate (#727)", () => {
  // As desktop/src/required.js state(): reason null when nothing holds; required false under a hold.
  const MAIN = { required: false, version: null, active: false, phase: 'none', endedCall: false, downloadPercent: null, reason: null, lastVerifiedAt: null } as const;

  it("checking → unverified → cleared, in main's exact shapes: the bar, the banner, then the toast", async () => {
    const { core } = await setup();
    emit(core, 'update.gate', { ...MAIN, active: true, reason: 'checking' } as never);
    expect(composer().readOnly).toBe(false);
    expect(send().title).toBe('You can do this once the update check is done.');
    emit(core, 'update.gate', { ...MAIN, active: true, reason: 'unverified', lastVerifiedAt: 1_764_000_000_000 } as never);
    expect(unverified()).not.toBeNull();
    expect(composer().readOnly).toBe(true);
    emit(core, 'update.gate', MAIN as never);
    expect(unverified()).toBeNull();
    expect(composer().readOnly).toBe(false);
    expect(await screen.findByText('The update check worked. You can carry on as usual.')).toBeTruthy();
  });

  it('TL: a hold for a reason this UI does not know stays read-only, like checking (fail closed)', async () => {
    const { core } = await setup();
    emit(core, 'update.gate', { ...MAIN, active: true, reason: 'paused' } as never);
    expect(send().title).toBe('You can do this once the update check is done.');
    emit(core, 'update.gate', MAIN as never);
    expect(send().title).toBe('');
  });

  it("the mock's hold is shaped as main's (#727): active, phase 'none', required false", async () => {
    const core = new MockCore({ demo: true, speed: 0, simulateActivity: false, unverified: true });
    expect(await core.getUpdateGate()).toMatchObject({ required: false, active: true, phase: 'none', reason: 'unverified' });
  });

  it('a checking hold that ends with nothing held: no toast, everything back', async () => {
    const { core } = await setup();
    emit(core, 'update.gate', { ...MAIN, active: true, reason: 'checking' } as never);
    emit(core, 'update.gate', MAIN as never);
    expect(send().title).toBe('');
    await act(async () => {});
    expect(screen.queryByText('The update check worked. You can carry on as usual.')).toBeNull();
  });
});

describe('the launch check (§1)', () => {
  it('nothing for 2 s, then the neutral bar; the draft is typeable, sending waits with the reason; the end clears it', async () => {
    const { core } = await setup({ launchCheckMs: 600_000 });
    expect(checkingBar()).toBeNull();
    // Typeable at once (not read-only), but not sendable.
    expect(composer().readOnly).toBe(false);
    fireEvent.change(composer(), { target: { value: 'a draft' } });
    expect(send().disabled).toBe(true);
    expect(send().title).toBe('You can do this once the update check is done.');
    expect(document.getElementById(send().getAttribute('aria-describedby')!)?.textContent).toBe('You can do this once the update check is done.');
    // Enter doesn't send either.
    fireEvent.keyDown(composer(), { key: 'Enter' });
    expect(composer().value).toBe('a draft');
    // After 2 s: the slim neutral bar, a status, no buttons.
    const bar = await screen.findByRole('region', { name: 'Checking for updates…' }, { timeout: 3000 });
    expect(within(bar).getByRole('status').textContent).toBe('Checking for updates…');
    expect(within(bar).queryByRole('button')).toBeNull();
    expect(bar.classList.contains('update-required')).toBe(false);
    // Up to date: the bar goes, the draft is still there and can be sent.
    emit(core, 'update.gate', NOT_HELD);
    expect(checkingBar()).toBeNull();
    expect(composer().value).toBe('a draft');
    expect(send().disabled).toBe(false);
  });

  it('a check under 2 s shows nothing at all', async () => {
    await setup({ launchCheckMs: 50 });
    await act(() => new Promise((r) => setTimeout(r, 2300)));
    expect(checkingBar()).toBeNull();
    expect(unverified()).toBeNull();
    expect(send().title).toBe('');
  });

  it('ending past the grace: the bar becomes "Can\'t check for updates"', async () => {
    await setup({ launchCheckMs: 50, launchOutcome: 'unverified' });
    await waitFor(() => expect(unverified()).not.toBeNull());
    expect(checkingBar()).toBeNull();
  });
});

describe('"Can\'t check for updates" (§2)', () => {
  it('read-only with its own reason; Try again, Quit, Details with the last check date, Download manually; never an update', async () => {
    await setup({ unverified: true });
    const b = unverified()!;
    expect(b.textContent).toContain("MVS hasn't been able to check for a new version for over a week.");
    expect(within(b).getByText('Check your internet connection, or try another network.')).toBeTruthy();
    expect(b.textContent).not.toMatch(/update is required|→/i);
    expect(composer().readOnly).toBe(true);
    expect(composer().placeholder).toBe('MVS needs to check for updates before you can do this.');
    expect(within(b).getByRole('button', { name: 'Try again' }).className).toContain('primary');
    expect(within(b).getByRole('button', { name: 'Quit' })).toBeTruthy();
    expect(within(b).getByRole('link', { name: 'Download manually' }).getAttribute('href')).toBe('https://github.com/moranmoa/MVS/releases');
    // UX: the ⚠ triangle, not the update icon (this state never says an update exists).
    expect(b.querySelector(':scope > svg path')?.getAttribute('d')).toBe('M12 3.5 21.5 20h-19z');
    const details = b.querySelector('details')!;
    expect(details.textContent).toMatch(/^Details\s*Last successful check: ⁨November 24, 2026⁩$/);
  });

  it('Try again: "Checking…" with the button off while it runs; a failure says so and enables it again', async () => {
    await setup({ unverified: true });
    const b = unverified()!;
    const retry = within(b).getByRole('button', { name: 'Try again' }) as HTMLButtonElement;
    fireEvent.click(retry);
    expect(retry.disabled).toBe(true);
    expect(within(b).getByText('Checking…')).toBeTruthy();
    await within(b).findByText("The check didn't work. Try again.");
    expect(retry.disabled).toBe(false);
    expect(unverified()).not.toBeNull();
  });

  it('a check that works: the banner goes, controls come back, and a toast says so', async () => {
    await setup({ unverified: true, unverifiedRetry: 'ok' });
    fireEvent.click(within(unverified()!).getByRole('button', { name: 'Try again' }));
    await waitFor(() => expect(unverified()).toBeNull());
    expect(await screen.findByText('The update check worked. You can carry on as usual.')).toBeTruthy();
    expect(composer().readOnly).toBe(false);
  });

  it('a check that finds a required update: switches to the required banner in place, no toast', async () => {
    const { core } = await setup({ unverified: true });
    emit(core, 'update.gate', { required: true, version: '0.7.0', active: true, phase: 'gated', endedCall: false, downloadPercent: null });
    expect(unverified()).toBeNull();
    expect(screen.getByRole('region', { name: 'An update is required' })).toBeTruthy();
    await act(async () => {});
    expect(screen.queryByText('The update check worked. You can carry on as usual.')).toBeNull();
  });
});
