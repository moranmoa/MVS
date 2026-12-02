// Member relays, slice 1 (#368): the Settings → Privacy toggle, the reason
// line, "Back to default", the one-time disclosure, and the sanitizer.

import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { App } from '../app/App';
import type { Settings } from '../app/settings';
import { MockCore, type MockOptions } from '../core/mock';
import { cleanMemberRelay } from '../core/sanitize';

vi.mock('../voice', () => ({
  useVoiceEngine: () => ({ ready: true, speaking: {}, peerFailed: {}, setMicMuted: () => {}, inputs: [], outputs: [], setInput: () => {}, setOutput: () => {} }),
}));

const en: Settings = { locale: 'en', theme: 'light', uiScale: 1, fontSize: 15 };

async function setup(options: MockOptions = {}) {
  const core = new MockCore({ demo: true, speed: 0, simulateActivity: false, ...options });
  render(<App core={core} initialSettings={en} />);
  await screen.findByRole('textbox', { name: /^Message / });
  return { core };
}
async function openPrivacy() {
  fireEvent.click(screen.getAllByRole('button', { name: 'Settings' })[0]);
  fireEvent.click(screen.getByRole('button', { name: 'Privacy' }));
  return (await screen.findByRole('switch', { name: 'Relay for your members' })) as HTMLInputElement;
}
const click = async (el: Element) =>
  act(async () => {
    fireEvent.click(el);
  });

describe('member relays, slice 1', () => {
  it('an owner: on by default; switching sets on/off, and "Back to default" sets auto', async () => {
    const { core } = await setup();
    const toggle = await openPrivacy();
    expect(toggle.checked).toBe(true);
    expect(toggle.disabled).toBe(false);
    expect(screen.queryByRole('button', { name: 'Back to default' })).toBeNull();
    expect(document.getElementById('member-relay-hint')?.textContent).toContain('because this account runs a server');
    await click(toggle);
    expect(toggle.checked).toBe(false);
    expect((await core.getMemberRelay()).setting).toBe('off');
    await click(screen.getByRole('button', { name: 'Back to default' }));
    expect((await core.getMemberRelay()).setting).toBe('auto');
    expect(toggle.checked).toBe(true);
    expect(screen.queryByRole('button', { name: 'Back to default' })).toBeNull();
  });

  it.each([
    ['minor', 'Off: available from age 18.'],
    ['global-off', 'Turned off for everyone for now.'],
  ] as const)('forced off (%s): the toggle is off and disabled, with the reason', async (reason, text) => {
    await setup({ memberRelayReason: reason });
    const toggle = await openPrivacy();
    expect(toggle.checked).toBe(false);
    expect(toggle.disabled).toBe(true);
    expect(toggle.getAttribute('aria-describedby')).toContain('member-relay-reason');
    expect(document.getElementById('member-relay-reason')?.textContent).toBe(text);
  });

  it.each(['metered', 'on-battery'] as const)('paused (%s, UX #574): the switch keeps the choice and stays on, with the paused line', async (reason) => {
    const { core } = await setup({ memberRelayReason: reason });
    const toggle = await openPrivacy();
    expect(toggle.checked).toBe(true);
    expect(toggle.disabled).toBe(false);
    const line = document.getElementById('member-relay-reason')!;
    expect(line.getAttribute('role')).toBe('status');
    expect(line.textContent).toBe('Paused: this computer is on battery or a metered connection. Relaying resumes when that changes.');
    expect(toggle.getAttribute('aria-describedby')).toContain('member-relay-reason');
    // Still a real choice: turning it off sets off, and the paused line goes.
    await click(toggle);
    expect((await core.getMemberRelay()).setting).toBe('off');
    expect(toggle.checked).toBe(false);
    expect(document.getElementById('member-relay-reason')).toBeNull();
  });

  it('the sanitizer ignores an unknown field (a newer core) and keeps only the known ones', () => {
    const r = { setting: 'auto', effective: true, role: true, disclosureSeen: true, dailyCapMb: 2048, somethingNew: { x: 1 } };
    expect(cleanMemberRelay(r)).toEqual({ setting: 'auto', effective: true, role: true, disclosureSeen: true, dailyCapMb: 2048 });
    // An unknown value of a known field still drops it.
    expect(cleanMemberRelay({ ...r, setting: 'sometimes' })).toBeNull();
  });

  it('the sanitizer keeps on-battery (core #640) instead of dropping the whole state', () => {
    const r = { setting: 'on', effective: false, reason: 'on-battery', role: true, disclosureSeen: true, dailyCapMb: 2048 };
    expect(cleanMemberRelay(r)?.reason).toBe('on-battery');
    expect(cleanMemberRelay({ ...r, reason: 'on-fire' })).toBeNull();
  });

  it('relay-only forces it off with its reason; turning relay-only off brings it back', async () => {
    await setup();
    const toggle = await openPrivacy();
    await click(screen.getByRole('switch', { name: 'Relay only' }));
    await waitFor(() => expect(toggle.disabled).toBe(true));
    expect(toggle.checked).toBe(false);
    expect(document.getElementById('member-relay-reason')?.textContent).toContain('Off while "Relay only" is on.');
    await click(screen.getByRole('switch', { name: 'Relay only' }));
    await waitFor(() => expect(toggle.disabled).toBe(false));
    expect(toggle.checked).toBe(true);
  });

  it('PO gate: a default-on owner sees the disclosure at start, and OK sends the acknowledgement to the core', async () => {
    const core = new MockCore({ demo: true, speed: 0, simulateActivity: false, memberRelayUnseen: true });
    // Default-on for an owner: the setting is auto, the role turns it on, not seen yet.
    // Not relaying until the acknowledgement (the core gates effective on it).
    expect(await core.getMemberRelay()).toMatchObject({ setting: 'auto', role: true, disclosureSeen: false, effective: false });
    const ack = vi.spyOn(core, 'markMemberRelayDisclosureSeen');
    render(<App core={core} initialSettings={en} />);
    await screen.findByRole('textbox', { name: /^Message / });
    const dialog = await screen.findByRole('dialog', { name: 'Relay for your members is on' });
    expect(document.getElementById(dialog.getAttribute('aria-describedby')!)?.textContent).toContain('This uses up to');
    expect(document.activeElement?.textContent).toBe('OK');
    await click(within(dialog).getByRole('button', { name: 'OK' }));
    expect(screen.queryByRole('dialog', { name: 'Relay for your members is on' })).toBeNull();
    const relay = await core.getMemberRelay();
    expect(relay).toMatchObject({ disclosureSeen: true, setting: 'auto', effective: true });
    expect(ack).toHaveBeenCalledTimes(1);
  });

  it('"Turn off" in the disclosure sets off; it is also reachable from Settings', async () => {
    const { core } = await setup({ memberRelayUnseen: true });
    const dialog = await screen.findByRole('dialog', { name: 'Relay for your members is on' });
    await click(within(dialog).getByRole('button', { name: 'Turn off' }));
    expect(await core.getMemberRelay()).toMatchObject({ setting: 'off', effective: false, disclosureSeen: true });
    await openPrivacy();
    await click(screen.getByRole('button', { name: 'What this means' }));
    expect(screen.getAllByRole('dialog', { name: 'Relay for your members is on' })).toHaveLength(1);
  });

  it('the disclosure also shows when the core holds effective off until it is acknowledged', async () => {
    const core = new MockCore({ demo: true, speed: 0, simulateActivity: false, memberRelayUnseen: true });
    const real = core.getMemberRelay.bind(core);
    // As a gating core may report it: would be on, but not relaying yet.
    vi.spyOn(core, 'getMemberRelay').mockImplementation(async () => ({ ...(await real()), effective: false }));
    render(<App core={core} initialSettings={en} />);
    expect(await screen.findByRole('dialog', { name: 'Relay for your members is on' })).toBeTruthy();
  });

  it('no disclosure when it was seen, or when relaying is off', async () => {
    await setup({ memberRelayUnseen: true, memberRelayReason: 'minor' });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 20));
    });
    expect(screen.queryByRole('dialog', { name: 'Relay for your members is on' })).toBeNull();
  });

  it('the daily limit: presets, a custom value in range, only while on; the disclosure shows it', async () => {
    const { core } = await setup();
    const toggle = await openPrivacy();
    const select = screen.getByRole('combobox', { name: 'Daily limit' }) as HTMLSelectElement;
    expect(select.value).toBe('2048');
    expect(select.selectedOptions[0].textContent?.replace(/[⁨⁩]/g, '')).toBe('2 GB (default)');
    await act(async () => {
      fireEvent.change(select, { target: { value: '5120' } });
    });
    expect((await core.getMemberRelay()).dailyCapMb).toBe(5120);
    await act(async () => {
      fireEvent.change(select, { target: { value: 'custom' } });
    });
    const gb = screen.getByRole('spinbutton', { name: 'Daily limit in GB' });
    fireEvent.change(gb, { target: { value: '100' } });
    await act(async () => {
      fireEvent.blur(gb);
    });
    expect(screen.getByRole('alert').textContent).toBe('From 0.25 to 50 GB.');
    expect((await core.getMemberRelay()).dailyCapMb).toBe(5120);
    fireEvent.change(gb, { target: { value: '0.5' } });
    await act(async () => {
      fireEvent.blur(gb);
    });
    expect((await core.getMemberRelay()).dailyCapMb).toBe(512);
    await click(screen.getByRole('button', { name: 'What this means' }));
    const dialog = screen.getByRole('dialog', { name: 'Relay for your members is on' });
    expect(document.getElementById(dialog.getAttribute('aria-describedby')!)?.textContent?.replace(/[⁨⁩]/g, '')).toContain('up to 512 MB a day');
    fireEvent.keyDown(dialog, { key: 'Escape' });
    // Off: no limit to set.
    await click(toggle);
    expect(screen.queryByRole('combobox', { name: 'Daily limit' })).toBeNull();
  });

  it('cleanMemberRelay keeps a good value and drops anything else', () => {
    const ok = { setting: 'auto', effective: true, role: true, disclosureSeen: false, dailyCapMb: 2048 };
    expect(cleanMemberRelay(ok)).toEqual(ok);
    expect(cleanMemberRelay({ ...ok, effective: false, reason: 'minor' })).toEqual({ ...ok, effective: false, reason: 'minor' });
    for (const bad of [
      null,
      'on',
      { ...ok, setting: 'always' },
      { ...ok, effective: 'yes' },
      { ...ok, role: 1 },
      { ...ok, disclosureSeen: undefined },
      { ...ok, reason: 'because' },
      { ...ok, reason: 'minor' }, // a reason while on
      { ...ok, dailyCapMb: 255 },
      { ...ok, dailyCapMb: 51201 },
      { ...ok, dailyCapMb: 1024.5 },
      { ...ok, dailyCapMb: undefined },
    ]) {
      expect(cleanMemberRelay(bad)).toBeNull();
    }
  });
});
