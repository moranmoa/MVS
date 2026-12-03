// #577 / #622 (docs/ux/specs/update-required.md §1–3): a required update makes
// the app read-only under a banner that can't be closed. The banner's line
// follows the update (downloading, ready, offline, check-clock, not available,
// failed); the composer keeps its draft but can't send; controls that write or
// connect stay in place with aria-disabled and the reason.

import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { App } from '../app/App';
import type { Settings } from '../app/settings';
import type { CoreEvents } from '../core/api';
import { MockCore, type MockOptions } from '../core/mock';
import { appReady } from './appReady';

vi.mock('../voice', () => ({
  useVoiceEngine: () => ({ ready: true, speaking: {}, peerFailed: {}, setMicMuted: () => {}, inputs: [], outputs: [], setInput: () => {}, setOutput: () => {}, inputLevel: () => 0, deafened: false, setDeafened: () => {}, volumes: {}, setVolume: () => {} }),
}));

const en: Settings = { locale: 'en', theme: 'light', uiScale: 1, fontSize: 15 };
const REASON = 'Update MVS to do this.';
const REQUIRED: CoreEvents['update.gate'] = { required: true, version: '0.6.0', active: true, phase: 'gated', endedCall: false, downloadPercent: null };

type Emit = { emit: <E extends keyof CoreEvents>(e: E, p: CoreEvents[E]) => void };
const emit = <E extends keyof CoreEvents>(core: MockCore, e: E, p: CoreEvents[E]) => act(() => (core as unknown as Emit).emit(e, p));

async function setup(options: MockOptions = {}) {
  const core = new MockCore({ demo: true, speed: 0, simulateActivity: false, ...options });
  const check = vi.spyOn(core, 'checkUpdate');
  const restart = vi.spyOn(core, 'restartToUpdate').mockResolvedValue();
  render(<App core={core} initialSettings={en} />);
  await appReady();
  return { core, check, restart };
}

const banner = () => screen.queryByRole('region', { name: 'An update is required' });
const composer = () => screen.getByRole('textbox', { name: /^Message / }) as HTMLTextAreaElement;

describe('the update-required banner (#577)', () => {
  it('a required start: the banner, downloading, Update off; no close and no "later"', async () => {
    const { check } = await setup({ updateRequired: 'downloading' });
    const b = banner()!;
    expect(b).toBeTruthy();
    expect(within(b).getByRole('status').textContent).toBe('An update is required');
    expect(within(b).getByText("Until you update, you can read what's on this computer, but not send or connect.")).toBeTruthy();
    expect(within(b).getByText('Downloading the update…')).toBeTruthy();
    expect((within(b).getByRole('button', { name: 'Update' }) as HTMLButtonElement).disabled).toBe(true);
    expect(within(b).getByRole('button', { name: 'Quit' })).toBeTruthy();
    expect(within(b).queryByRole('button', { name: /close|later/i })).toBeNull();
    // It checks once at start (main throttles), while nothing is staged.
    expect(check).toHaveBeenCalledTimes(1);
  });

  it('ready: Update restarts into the new version', async () => {
    const { restart } = await setup({ updateRequired: 'ready' });
    const b = banner()!;
    await within(b).findByText('The update is ready.');
    const update = within(b).getByRole('button', { name: 'Update' }) as HTMLButtonElement;
    expect(update.disabled).toBe(false);
    await act(async () => {
      fireEvent.click(update);
    });
    expect(restart).toHaveBeenCalled();
  });

  it('offline, check-clock and failed each show their line and Try again; not available shows Quit only', async () => {
    for (const [state, text] of [
      ['offline', "Can't reach updates right now. Check your internet connection."],
      ['check-clock', "Your computer's clock is off, so the update can't be verified. Fix the time and try again."],
      ['failed', "The update didn't work. Try again, or download it manually."],
    ] as const) {
      const { check } = await setup({ updateRequired: state });
      const b = banner()!;
      await within(b).findByText(text);
      expect(within(b).queryByRole('button', { name: 'Update' })).toBeNull();
      await act(async () => {
        fireEvent.click(within(b).getByRole('button', { name: 'Try again' }));
      });
      expect(check).toHaveBeenCalledTimes(2);
      document.body.innerHTML = '';
    }
    await setup({ updateRequired: 'not-available' });
    const b = banner()!;
    await within(b).findByText("There's no new version for this computer yet. We keep checking every 15 minutes.");
    expect(within(b).getAllByRole('button').map((x) => x.textContent)).toEqual(['Quit']);
  });

  it('"Download manually" (the releases page, a new window, so desktop main asks first): offline, not available and failed only', async () => {
    for (const [state, shown] of [
      ['offline', true],
      ['not-available', true],
      ['failed', true],
      ['check-clock', false],
      ['downloading', false],
      ['ready', false],
    ] as const) {
      await setup({ updateRequired: state });
      const link = within(banner()!).queryByRole('link', { name: 'Download manually' }) as HTMLAnchorElement | null;
      expect(!!link, state).toBe(shown);
      if (link) {
        expect(link.href).toBe('https://github.com/moranmoa/MVS/releases');
        expect(link.target).toBe('_blank');
        expect(link.rel).toBe('noopener noreferrer');
        // A link, not a button: it signs nothing and isn't read-only-gated.
        expect(link.getAttribute('aria-disabled')).toBeNull();
      }
      document.body.innerHTML = '';
    }
  });

  it('the composer keeps its draft, read-only and selectable, and nothing sends', async () => {
    const { core } = await setup();
    const send = vi.spyOn(core, 'sendMessage');
    fireEvent.change(composer(), { target: { value: 'half a thought' } });
    emit(core, 'update.gate', REQUIRED);
    const box = composer();
    expect(box.value).toBe('half a thought');
    expect(box.readOnly).toBe(true);
    expect(box.placeholder).toBe(REASON);
    expect(box.getAttribute('aria-describedby')).toContain('update-required-reason');
    expect(document.getElementById('update-required-reason')?.textContent).toBe(REASON);
    fireEvent.keyDown(box, { key: 'Enter' });
    expect((screen.getByRole('button', { name: 'Send' }) as HTMLButtonElement).disabled).toBe(true);
    await act(async () => {});
    expect(send).not.toHaveBeenCalled();
  });

  it('writing controls stay in place with the reason, and a click does nothing', async () => {
    await setup({ updateRequired: 'downloading' });
    // Calls: the room entry says why.
    const join = screen.getByRole('button', { name: /^New room|^Join chat/ });
    expect(join.getAttribute('aria-disabled')).toBe('true');
    expect(screen.getAllByText(REASON).length).toBeGreaterThan(0);
    // A new channel: in place, off.
    const create = screen.getByRole('button', { name: 'Create channel' });
    expect(create.getAttribute('aria-disabled')).toBe('true');
    expect(create.getAttribute('title')).toBe(REASON);
    fireEvent.click(create);
    expect(screen.queryByRole('dialog')).toBeNull();
    // On a message: adding a reaction is off, and no picker opens.
    const react = screen.getAllByRole('button', { name: 'Add reaction' })[0];
    expect(react.getAttribute('aria-disabled')).toBe('true');
    expect(react.getAttribute('aria-describedby')).toBe('update-required-reason');
    fireEvent.click(react);
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('a later "not required" never clears it; the recovery reminder waits', async () => {
    const { core } = await setup({ demoUnchecked: true });
    expect(screen.queryByText(/recovery words/i)).toBeTruthy();
    emit(core, 'update.gate', REQUIRED);
    await waitFor(() => expect(banner()).toBeTruthy());
    expect(screen.queryByText(/recovery words/i)).toBeNull();
    emit(core, 'update.gate', { ...REQUIRED, required: false, active: false, phase: 'none' });
    expect(banner()).toBeTruthy();
  });
});

describe("the banner's download progress and \"What's new\" (0.7.0, #680's data)", () => {
  const bar = () => banner()!.querySelector<HTMLElement>('[role="progressbar"]');

  it('downloading with a step: a progressbar with the value and "50%" (LTR); none before main knows', async () => {
    await setup({ updateRequired: 'downloading', requiredPercent: 50 });
    const p = bar()!;
    expect(p.getAttribute('aria-valuenow')).toBe('50');
    expect(p.getAttribute('aria-valuemin')).toBe('0');
    expect(p.getAttribute('aria-valuemax')).toBe('100');
    expect(p.getAttribute('aria-label')).toBe('Downloading the update…');
    expect(p.querySelector('bdi')?.getAttribute('dir')).toBe('ltr');
    expect(p.textContent).toBe('50%');
    document.body.innerHTML = '';
    await setup({ updateRequired: 'downloading' });
    expect(bar()).toBeNull();
  });

  it('follows update.gate: 75, then null (failed) hides it; never outside downloading', async () => {
    const { core } = await setup({ updateRequired: 'downloading', requiredPercent: 25 });
    emit(core, 'update.gate', { ...REQUIRED, downloadPercent: 75 });
    expect(bar()!.getAttribute('aria-valuenow')).toBe('75');
    emit(core, 'update.gate', { ...REQUIRED, downloadPercent: null });
    expect(bar()).toBeNull();
    document.body.innerHTML = '';
    await setup({ updateRequired: 'offline' });
    expect(bar()).toBeNull();
  });

  it(`ready with notes: "What's new" holds them, one line each; none without notes`, async () => {
    await setup({ updateRequired: 'ready', requiredNotes: true });
    const b = banner()!;
    await within(b).findByText('The update is ready.');
    const notes = b.querySelector('.update-required-notes')!;
    expect(within(notes as HTMLElement).getByText('What’s new').tagName).toBe('SUMMARY');
    expect([...notes.querySelectorAll('.msg-line')].map((l) => l.textContent)).toEqual([
      'Calls work across networks now.',
      'קישורי הזמנה עובדים גם בלי ממסר.',
      'Fixes for the update banner.',
    ]);
    document.body.innerHTML = '';
    await setup({ updateRequired: 'ready' });
    await within(banner()!).findByText('The update is ready.');
    expect(banner()!.querySelector('.update-required-notes')).toBeNull();
  });

  it('SL: HTML, Markdown and URLs in the notes stay literal text (no elements, no links)', async () => {
    const { core } = await setup({ updateRequired: 'ready' });
    const evil = '<b>bold</b> <img src=x onerror="alert(1)"> **strong** [click](https://evil.example) https://evil.example/x';
    emit(core, 'update.ready', { version: '0.6.0', waitingForCall: false, notes: evil });
    const notes = banner()!.querySelector('.update-required-notes')!;
    expect(notes.querySelector('.msg-line')!.textContent).toBe(evil);
    expect(notes.querySelectorAll('b, img, strong, a, script').length).toBe(0);
    expect(notes.innerHTML).not.toContain('<img');
    expect(notes.innerHTML).toContain('&lt;img');
  });
});
