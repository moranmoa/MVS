// relay-in-app §3: the "Port mapping: {state}" row in Settings → Diagnostics.

import { act, fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { App } from '../app/App';
import type { Settings } from '../app/settings';
import { MockCore, type MockOptions } from '../core/mock';

vi.mock('../voice', () => ({
  useVoiceEngine: () => ({ ready: true, speaking: {}, peerFailed: {}, setMicMuted: () => {}, inputs: [], outputs: [], setInput: () => {}, setOutput: () => {}, inputLevel: () => 0, deafened: false, setDeafened: () => {}, volumes: {}, setVolume: () => {} }),
}));

const en: Settings = { locale: 'en', theme: 'light', uiScale: 1, fontSize: 15 };
const he: Settings = { ...en, locale: 'he' };

async function diagnostics(options: MockOptions = {}, settings = en, before?: (core: MockCore) => void) {
  const core = new MockCore({ demo: true, speed: 0, simulateActivity: false, ...options });
  before?.(core);
  render(<App core={core} initialSettings={settings} />);
  await screen.findByRole('textbox');
  const isHe = settings.locale === 'he';
  fireEvent.click(screen.getAllByRole('button', { name: isHe ? 'הגדרות' : 'Settings' })[0]);
  await act(async () => {
    fireEvent.click(screen.getByRole('button', { name: isHe ? 'אבחון' : 'Diagnostics' }));
  });
  return { core, row: () => document.querySelector('.diag-portmap') };
}

describe('Diagnostics: the port-mapping row', () => {
  it.each([
    [{}, 'Port mapping: off'],
    [{ portMapOn: true, portMapState: 'on' }, 'Port mapping: on'],
    [{ portMapOn: true, portMapState: 'on', unreachable: true }, 'Port mapping: on'],
    [{ portMapOn: true, portMapState: 'refused' }, 'Port mapping: failed (router refused)'],
    [{ portMapOn: true, portMapState: 'not-possible' }, 'Port mapping: not possible'],
    [{ portMapOn: true, portMapState: 'asking' }, 'Port mapping: asking the router…'],
    [{ portMapOn: true, portMapState: 'unavailable' }, "Port mapping: failed (router didn't answer)"],
    // Paused (on battery): nothing is mapped, so off.
    [{ portMapOn: true, portMapState: 'on', memberRelayReason: 'on-battery' }, 'Port mapping: off'],
  ] as const)('%o → %s; no address and no port', async (options, text) => {
    const { row } = await diagnostics(options);
    expect(row()?.textContent).toBe(text);
    expect(row()?.textContent).not.toMatch(/\d/);
  });

  it('Hebrew: the state is isolated in a <bdi>', async () => {
    const { row } = await diagnostics({ portMapOn: true, portMapState: 'refused' }, he);
    expect(row()?.textContent).toBe('מיפוי פורט: נכשל (הנתב סירב)');
    expect(row()?.querySelector('bdi')?.textContent).toBe('נכשל (הנתב סירב)');
  });

  it('follows memberRelay.changed: turning the port map on updates the row', async () => {
    const { core, row } = await diagnostics({ portMapState: 'refused' });
    expect(row()?.textContent).toBe('Port mapping: off');
    await act(async () => {
      await core.setPortMap(true);
    });
    expect(row()?.textContent).toBe('Port mapping: failed (router refused)');
  });

  it('no row when the core has no port map (an older core, or not desktop)', async () => {
    const { row } = await diagnostics({}, en, (core) => {
      const get = core.getMemberRelay.bind(core);
      vi.spyOn(core, 'getMemberRelay').mockImplementation(async () => {
        const { portMap: _, ...rest } = await get();
        return rest;
      });
    });
    expect(screen.getByRole('button', { name: 'Export diagnostics' })).toBeTruthy();
    expect(row()).toBeNull();
  });
});
