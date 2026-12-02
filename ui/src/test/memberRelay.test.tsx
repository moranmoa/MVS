// Member relays, slice 1 (#368): the Settings → Privacy toggle, the reason
// line, "Back to default", the one-time disclosure, and the sanitizer.

import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { App } from '../app/App';
import type { Settings } from '../app/settings';
import { MockCore, type MockOptions } from '../core/mock';
import { cleanMemberRelay, cleanPortMap } from '../core/sanitize';

vi.mock('../voice', () => ({
  useVoiceEngine: () => ({ ready: true, speaking: {}, peerFailed: {}, setMicMuted: () => {}, inputs: [], outputs: [], setInput: () => {}, setOutput: () => {}, inputLevel: () => 0, deafened: false, setDeafened: () => {}, volumes: {}, setVolume: () => {} }),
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
    expect(cleanMemberRelay(r)).toEqual({ setting: 'auto', effective: true, role: true, disclosureSeen: true, dailyCapMb: 2048, reachable: false });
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
    expect(cleanMemberRelay(ok)).toEqual({ ...ok, reachable: false });
    expect(cleanMemberRelay({ ...ok, effective: false, reason: 'minor' })).toEqual({ ...ok, effective: false, reason: 'minor', reachable: false });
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

describe('R1b: open a port on my router (relay-in-app §3)', () => {
  const portSwitch = () => screen.getByRole('switch', { name: 'Open a port on my router' }) as HTMLInputElement;
  const HINT = 'MVS will ask your router to open one port so other members can reach you. Your home IP is then visible to the members you relay for.';

  it('off by default, the consent hint always shows; turning it on asks the core and shows the port, never an address', async () => {
    const { core } = await setup();
    await openPrivacy();
    const sw = portSwitch();
    expect(sw.checked).toBe(false);
    expect(sw.disabled).toBe(false);
    expect(document.getElementById('port-map-hint')?.textContent).toBe(HINT);
    expect(document.getElementById('port-map-status')).toBeNull();
    const set = vi.spyOn(core, 'setPortMap');
    await click(sw);
    expect(set).toHaveBeenCalledWith(true);
    await waitFor(() => expect(portSwitch().checked).toBe(true));
    const status = document.getElementById('port-map-status')!;
    expect(status.getAttribute('role')).toBe('status');
    expect(status.textContent).toBe('Port open (4100).');
    expect(status.textContent).not.toMatch(/\d+\.\d+\.\d+\.\d+/);
    await click(portSwitch());
    expect(set).toHaveBeenLastCalledWith(false);
    await waitFor(() => expect(document.getElementById('port-map-status')).toBeNull());
  });

  it('a failed switch says the router setting did not change (its own string, not the invite one)', async () => {
    const { core } = await setup();
    await openPrivacy();
    vi.spyOn(core, 'setPortMap').mockRejectedValueOnce(new Error('boom'));
    await click(portSwitch());
    const alert = await screen.findByRole('alert');
    expect(alert.textContent).toBe("Couldn't change the router setting. Try again.");
    expect(portSwitch().checked).toBe(false);
  });

  it.each([
    ['refused', "Your router didn't allow it. You can open port 4100 in your router's settings."],
    ['unavailable', "Your router doesn't answer port requests. You can open port 4100 in your router's settings."],
    ['not-possible', "Not possible on this connection: your internet provider doesn't allow incoming connections."],
    ['asking', 'Asking your router…'],
  ] as const)('the router said %s: the status line says so', async (state, text) => {
    await setup({ portMapState: state, portMapOn: true });
    await openPrivacy();
    expect(document.getElementById('port-map-status')?.textContent).toBe(text);
  });

  it.each([
    ['refused', "Your router didn't allow it. You can open a port in your router's settings."],
    ['unavailable', "Your router doesn't answer port requests. You can open a port in your router's settings."],
  ] as const)('%s without a listen port (#657, not listening): the line without the port', async (state, text) => {
    await setup({ portMapState: state, portMapOn: true, noListenPort: true });
    await openPrivacy();
    expect(document.getElementById('port-map-status')?.textContent).toBe(text);
  });

  it('the sanitizer reads the listen port on refused/unavailable only when it is 1–65535 (#657)', () => {
    const pm = (state: unknown) => cleanPortMap({ on: true, state, ask: false })?.state;
    expect(pm({ kind: 'refused', port: 4100 })).toEqual({ kind: 'refused', port: 4100 });
    expect(pm({ kind: 'unavailable', port: 65535 })).toEqual({ kind: 'unavailable', port: 65535 });
    expect(pm({ kind: 'refused' })).toEqual({ kind: 'refused' });
    for (const port of [0, 65536, 41.5, -1, '4100', null]) expect(pm({ kind: 'unavailable', port })).toEqual({ kind: 'unavailable' });
    // Unknown fields are ignored, never copied (so never an address); no port on the other kinds.
    expect(pm({ kind: 'refused', port: 4001, extra: 1 })).toEqual({ kind: 'refused', port: 4001 });
    expect(pm({ kind: 'unavailable', addr: '1.2.3.4' })).toEqual({ kind: 'unavailable' });
    expect(pm({ kind: 'not-possible', port: 4100 })).toEqual({ kind: 'not-possible' });
    // Unknown values of known fields still drop it.
    expect(pm({ kind: 'on', port: 0 })).toBeUndefined();
    expect(pm({ kind: 'on-fire' })).toBeUndefined();
  });

  it('a newer core: unknown portMap fields are ignored, the switch stays (as #650 at the top level)', () => {
    const pm = cleanPortMap({ on: true, state: { kind: 'refused', port: 4001, extra: 1 }, ask: false, somethingNew: { x: 1 } });
    expect(pm).toEqual({ on: true, state: { kind: 'refused', port: 4001 }, ask: false });
    const r = { setting: 'auto', effective: true, role: true, disclosureSeen: true, dailyCapMb: 2048, portMap: { on: true, state: { kind: 'unavailable', extra: 1 }, ask: false, next: 2 } };
    expect(cleanMemberRelay(r)?.portMap).toEqual({ on: true, state: { kind: 'unavailable' }, ask: false });
    expect(cleanPortMap({ on: 'yes', state: { kind: 'off' }, ask: false })).toBeNull();
  });

  it('minor: shown, off and disabled; paused (battery): the choice stays, no status (nothing mapped)', async () => {
    await setup({ memberRelayReason: 'minor' });
    await openPrivacy();
    expect(portSwitch().checked).toBe(false);
    expect(portSwitch().disabled).toBe(true);
    document.body.innerHTML = '';
    await setup({ memberRelayReason: 'on-battery', portMapOn: true });
    await openPrivacy();
    expect(portSwitch().checked).toBe(true);
    expect(portSwitch().disabled).toBe(false);
    expect(document.getElementById('port-map-status')).toBeNull();
  });

  it('relaying off by choice: no port-map row', async () => {
    const { core } = await setup();
    await act(async () => {
      await core.setMemberRelay('off');
    });
    await openPrivacy();
    expect(screen.queryByRole('switch', { name: 'Open a port on my router' })).toBeNull();
  });

  it('the one-time ask (auto, unreachable): "Open a port" answers it with on; it does not come back', async () => {
    const { core } = await setup({ portMapAsk: true });
    const ask = await screen.findByRole('dialog', { name: 'Open a port on your router?' });
    expect(within(ask).getByText(HINT)).toBeTruthy();
    const set = vi.spyOn(core, 'setPortMap');
    await click(within(ask).getByRole('button', { name: 'Open a port' }));
    expect(set).toHaveBeenCalledWith(true);
    expect((await core.getMemberRelay()).portMap).toMatchObject({ on: true, ask: false });
    expect(screen.queryByRole('dialog', { name: 'Open a port on your router?' })).toBeNull();
  });

  it('R1: open but not yet proven reachable says "checking…"; reachable drops it (PM5)', async () => {
    await setup({ portMapOn: true, unreachable: true });
    await openPrivacy();
    expect(document.getElementById('port-map-status')?.textContent).toBe('Port open (4100). Checking that this computer can be reached…');
  });

  it('the sanitizer: reachable only for an exact true while relaying', () => {
    const base = { setting: 'auto', effective: true, role: true, disclosureSeen: true, dailyCapMb: 2048 };
    expect(cleanMemberRelay({ ...base, reachable: true })?.reachable).toBe(true);
    expect(cleanMemberRelay({ ...base, reachable: 'yes' })?.reachable).toBe(false);
    expect(cleanMemberRelay(base)?.reachable).toBe(false);
    expect(cleanMemberRelay({ ...base, effective: false, reachable: true })?.reachable).toBe(false);
  });

  it('the ask opens with focus on "Not now" (PO: a yes shows the home IP)', async () => {
    await setup({ portMapAsk: true });
    const ask = await screen.findByRole('dialog', { name: 'Open a port on your router?' });
    await waitFor(() => expect(document.activeElement).toBe(within(ask).getByRole('button', { name: 'Not now' })));
  });

  it('SL PM1: only the control beside the consent line sends on:true; "Not now" sends false, closing sends nothing', async () => {
    const { core } = await setup({ portMapAsk: true });
    const set = vi.spyOn(core, 'setPortMap');
    let ask = await screen.findByRole('dialog', { name: 'Open a port on your router?' });
    // The consent line is in the dialog with the yes button.
    expect(within(ask).getByText(HINT)).toBeTruthy();
    await act(async () => {
      fireEvent(ask, new Event('cancel'));
      (ask as HTMLDialogElement).close?.();
      fireEvent(ask, new Event('close'));
    });
    expect(set).not.toHaveBeenCalled();
    document.body.innerHTML = '';
    const second = await setup({ portMapAsk: true });
    const set2 = vi.spyOn(second.core, 'setPortMap');
    ask = await screen.findByRole('dialog', { name: 'Open a port on your router?' });
    await click(within(ask).getByRole('button', { name: 'Not now' }));
    expect(set2).toHaveBeenCalledTimes(1);
    expect(set2).toHaveBeenCalledWith(false);
  });

  it('no ask while paused (battery)', async () => {
    await setup({ portMapAsk: true, memberRelayReason: 'on-battery' });
    await act(async () => {});
    expect(screen.queryByRole('dialog', { name: 'Open a port on your router?' })).toBeNull();
  });

  it('the sanitizer: a mistyped port map is dropped on its own; an address-like field is ignored, never copied (PM11)', () => {
    const base = { setting: 'auto', effective: true, role: true, disclosureSeen: true, dailyCapMb: 2048 };
    expect(cleanMemberRelay({ ...base, portMap: { on: true, state: { kind: 'on', port: 4100 }, ask: false } })?.portMap?.state).toEqual({ kind: 'on', port: 4100 });
    const odd = cleanMemberRelay({ ...base, portMap: { on: true, state: { kind: 'on', port: 4100, ip: '1.2.3.4' }, ask: false } });
    expect(odd?.portMap).toEqual({ on: true, state: { kind: 'on', port: 4100 }, ask: false });
    expect(JSON.stringify(odd)).not.toContain('1.2.3.4');
    expect(cleanMemberRelay({ ...base, portMap: { on: true, state: { kind: 'on', port: 70000 }, ask: false } })?.portMap).toBeUndefined();
    expect(cleanMemberRelay({ ...base, portMap: { on: 'yes', state: { kind: 'off' }, ask: false } })?.portMap).toBeUndefined();
  });
});
