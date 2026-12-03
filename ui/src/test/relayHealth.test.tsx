// Relay health, the staff chip (docs/ux/specs/relay-health.md §1, §2), on core.relayHealth (#667).

import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { App } from '../app/App';
import type { Settings } from '../app/settings';
import { MockCore } from '../core/mock';
import { guardCore } from '../core/sanitize';

vi.mock('../voice', () => ({
  useVoiceEngine: () => ({ ready: true, speaking: {}, peerFailed: {}, setMicMuted: () => {}, inputs: [], outputs: [], setInput: () => {}, setOutput: () => {}, inputLevel: () => 0, deafened: false, setDeafened: () => {}, volumes: {}, setVolume: () => {} }),
}));

const en: Settings = { locale: 'en', theme: 'light', uiScale: 1, fontSize: 15 };
const he: Settings = { ...en, locale: 'he' };
const HINT = 'How many members can relay connections right now. The more there are, the better the server works without the MVS relay.';

afterEach(() => {
  vi.restoreAllMocks();
});

/** The open server's answer is `health` (any value: it goes through the sanitizer). */
async function setup(health: unknown, settings = en) {
  const core = new MockCore({ demo: true, speed: 0, simulateActivity: false });
  const asked: string[] = [];
  vi.spyOn(core, 'relayHealth').mockImplementation(async (id) => {
    asked.push(id);
    return (core as unknown as { relayHealthBy: Map<string, unknown> }).relayHealthBy.has(id)
      ? ((core as unknown as { relayHealthBy: Map<string, unknown> }).relayHealthBy.get(id) as never)
      : (health as never);
  });
  render(<App core={core} initialSettings={settings} />);
  await screen.findByRole('textbox');
  await act(async () => {});
  return {
    core,
    asked,
    chip: () => document.querySelector<HTMLElement>('.relay-health'),
    tip: () => document.querySelector<HTMLElement>('.relay-health-tip'),
  };
}
const again = () => {
  document.body.innerHTML = '';
  vi.restoreAllMocks();
};

describe('the sanitizer', () => {
  it('known values only; good while measuring, a bad bucket or a bad colour is no chip; unknown fields ignored', async () => {
    const core = new MockCore({ demo: true, speed: 0, simulateActivity: false });
    const guarded = guardCore(core);
    const [server] = await core.listServers();
    const cleanRelayHealth = async (h: unknown) => {
      core.simulateRelayHealth(server.id, h, false);
      return guarded.relayHealth(server.id);
    };
    const events: unknown[] = [];
    guarded.on('relayHealth.changed', (e) => events.push(e.health));
    core.simulateRelayHealth(server.id, { countBucket: 4, colour: 'fair', measuring: false, relays: ['alice'] });
    core.simulateRelayHealth(server.id, { countBucket: 3, colour: 'good', measuring: true });
    expect(events).toEqual([{ countBucket: 4, colour: 'fair', measuring: false }, null]);
    expect(await cleanRelayHealth({ countBucket: '6+', colour: 'good', measuring: false })).toEqual({ countBucket: '6+', colour: 'good', measuring: false });
    expect(await cleanRelayHealth({ countBucket: 0, colour: 'low', measuring: true })).toEqual({ countBucket: 0, colour: 'low', measuring: true });
    expect((await cleanRelayHealth({ countBucket: null, colour: 'fair', measuring: false }))?.countBucket).toBeNull();
    // Unknown fields are ignored and never copied (no per-relay data can reach the UI).
    expect(await cleanRelayHealth({ countBucket: 4, colour: 'fair', measuring: false, relays: ['alice'], next: 1 })).toEqual({ countBucket: 4, colour: 'fair', measuring: false });
    for (const bad of [
      { countBucket: 3, colour: 'good', measuring: true },
      { countBucket: 6, colour: 'fair', measuring: false },
      { countBucket: '4', colour: 'fair', measuring: false },
      { countBucket: 2, colour: 'red', measuring: false },
      { countBucket: 2, colour: 'low', measuring: 'no' },
      { colour: 'low', measuring: false },
      null,
      'good',
    ]) expect(await cleanRelayHealth(bad), JSON.stringify(bad)).toBeNull();
  });
});

describe('the staff chip', () => {
  it.each([
    [{ countBucket: '6+', colour: 'good', measuring: false }, 'good', '6+ relays · Steady', 'Relays in this server: 6+ relays, Steady'],
    [{ countBucket: 4, colour: 'fair', measuring: false }, 'fair', '4 relays · Partial', 'Relays in this server: 4 relays, Partial'],
    [{ countBucket: 1, colour: 'low', measuring: false }, 'low', '1 relay · Weak', 'Relays in this server: 1 relay, Weak'],
    // Low isn't held back by measuring.
    [{ countBucket: 0, colour: 'low', measuring: true }, 'low', 'No relays · Weak', 'Relays in this server: No relays, Weak'],
    [{ countBucket: 5, colour: 'fair', measuring: true }, 'measuring', '5 relays · Checking…', 'Relays in this server: 5 relays, Checking…'],
  ] as const)('%o → %s', async (health, state, text, label) => {
    const { chip } = await setup(health);
    const c = chip()!;
    expect(c.className).toContain(`rh-${state}`);
    expect(c.querySelector('.rh-wide')?.textContent).toBe(text);
    expect(c.querySelector('.rh-narrow bdi')?.getAttribute('dir')).toBe('ltr');
    expect(screen.getByRole('img', { name: label })).toBe(c);
    expect(c.querySelector('svg')?.getAttribute('aria-hidden')).toBe('true');
    // Opens nothing: not a button, not a live region; reachable by keyboard for the hint.
    expect(c.getAttribute('tabindex')).toBe('0');
    expect(c.closest('button')).toBeNull();
    expect(c.getAttribute('aria-live')).toBeNull();
    // Right before the members button.
    expect(c.parentElement?.nextElementSibling?.classList.contains('members-button')).toBe(true);
  });

  it('the bare number is capped at 6+', async () => {
    const { chip } = await setup({ countBucket: '6+', colour: 'good', measuring: false });
    expect(chip()!.querySelector('.rh-narrow')?.textContent).toBe('6+');
  });

  it('no chip: null (below admin, an older core, no R1), a value without a count (members see nothing, owner Q2), or a bad value', async () => {
    for (const h of [null, { countBucket: null, colour: 'fair', measuring: false }, { countBucket: 3, colour: 'good', measuring: true }]) {
      const { chip } = await setup(h);
      expect(chip(), JSON.stringify(h)).toBeNull();
      expect(document.querySelector('.relay-health-wrap')).toBeNull();
      again();
    }
  });

  it('the tooltip: on focus and hover, Escape dismisses it, the measuring line', async () => {
    const { chip, tip } = await setup({ countBucket: 5, colour: 'fair', measuring: true });
    const c = chip()!;
    expect(tip()!.hidden).toBe(true);
    expect(c.getAttribute('aria-describedby')).toBe(tip()!.id);
    fireEvent.focus(c);
    expect(tip()!.hidden).toBe(false);
    expect(tip()!.getAttribute('role')).toBe('tooltip');
    expect(tip()!.textContent).toBe(HINT + 'This computer is still collecting data. This takes about 6\u00a0hours with MVS running.');
    fireEvent.keyDown(c, { key: 'Escape' });
    expect(tip()!.hidden).toBe(true);
    fireEvent.blur(c);
    // Hover is on the wrapper, which holds the tooltip too, so it stays while hovered.
    fireEvent.mouseEnter(c.parentElement!);
    expect(tip()!.hidden).toBe(false);
    expect(c.parentElement!.contains(tip())).toBe(true);
    // Escape while only hovered (no focus): dismissed too (WCAG 1.4.13), and back on the next hover.
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(tip()!.hidden).toBe(true);
    fireEvent.mouseLeave(c.parentElement!);
    fireEvent.mouseEnter(c.parentElement!);
    expect(tip()!.hidden).toBe(false);
    fireEvent.mouseLeave(c.parentElement!);
    expect(tip()!.hidden).toBe(true);
  });

  it("UX: low's icon is an octagon, never a circle (not colour alone)", async () => {
    const { chip } = await setup({ countBucket: 1, colour: 'low', measuring: false });
    const svg = chip()!.querySelector('svg')!;
    expect(svg.querySelector('circle')).toBeNull();
    const outline = svg.querySelector('path')!.getAttribute('d')!;
    // Eight corners: M, then seven more points before z.
    expect(outline.match(/[MLHVhvl]/g)!.length).toBe(8);
  });

  it('low adds the staff hint; good has the hint only', async () => {
    const low = await setup({ countBucket: 2, colour: 'low', measuring: false });
    fireEvent.focus(low.chip()!);
    expect(low.tip()!.textContent).toBe(HINT + 'You can ask members to turn on relaying in Settings.');
    again();
    const good = await setup({ countBucket: '6+', colour: 'good', measuring: false });
    fireEvent.focus(good.chip()!);
    expect(good.tip()!.textContent).toBe(HINT);
  });

  it("relayHealth.changed for this server updates it and null removes it; another server's event doesn't touch it", async () => {
    const { chip, asked, core } = await setup({ countBucket: 4, colour: 'fair', measuring: false });
    const serverId = asked.at(-1)!;
    expect(serverId).toBeTruthy();
    await act(async () => {
      core.simulateRelayHealth(`${serverId}-other`, { countBucket: 0, colour: 'low', measuring: false });
    });
    expect(chip()!.className).toContain('rh-fair');
    await act(async () => {
      core.simulateRelayHealth(serverId, { countBucket: 0, colour: 'low', measuring: false });
    });
    expect(chip()!.className).toContain('rh-low');
    await act(async () => {
      core.simulateRelayHealth(serverId, null);
    });
    expect(chip()).toBeNull();
  });

  it('Hebrew: the count and the word; the number LTR', async () => {
    const { chip } = await setup({ countBucket: 1, colour: 'low', measuring: false }, he);
    expect(chip()!.querySelector('.rh-wide')?.textContent).toBe('ממסר אחד · חלש');
    expect(chip()!.getAttribute('aria-label')).toBe('ממסרים בשרת: ⁨ממסר אחד⁩, ⁨חלש⁩');
  });
});

// TL: relayHealth.changed isn't replayed, so the chip asks the core itself on
// mount and again after an unlock. Path A reloads the page (a fresh mount);
// path B (locked during a call) unmounts the content and mounts it again.
describe('the chip asks on mount and after an unlock', () => {
  type Listener = (event: string, payload: unknown) => void;
  function lockBridge() {
    const listeners = new Set<Listener>();
    let state: Record<string, unknown> = { enabled: true, locked: false, pending: false, path: null };
    const b = {
      onEvent: (cb: Listener) => {
        listeners.add(cb);
        return () => listeners.delete(cb);
      },
      lock: { state: vi.fn(async () => state), unlock: vi.fn(async () => 'ok'), now: vi.fn(async () => true) },
      emit(next: Record<string, unknown>) {
        state = next;
        act(() => listeners.forEach((cb) => cb('lock.state', next)));
      },
    };
    (window as unknown as { mvs: unknown }).mvs = b;
    return b;
  }
  afterEach(() => Reflect.deleteProperty(window, 'mvs'));

  it("TL: a tick's event that lands before the mount's answer wins; the late answer is dropped", async () => {
    const core = new MockCore({ demo: true, speed: 0, simulateActivity: false });
    let answer: (v: unknown) => void = () => {};
    vi.spyOn(core, 'relayHealth').mockImplementation(() => new Promise((res) => (answer = res as never)));
    render(<App core={core} initialSettings={en} />);
    await screen.findByRole('textbox');
    await act(async () => {});
    const [server] = await core.listServers();
    await act(async () => core.simulateRelayHealth(server.id, { countBucket: 1, colour: 'low', measuring: false }));
    await waitFor(() => expect(document.querySelector('.relay-health')?.className).toContain('rh-low'));
    await act(async () => answer({ countBucket: 4, colour: 'fair', measuring: false }));
    expect(document.querySelector('.relay-health')!.className).toContain('rh-low');
  });

  it('on mount: one ask for the open server, and the chip shows its answer without any event', async () => {
    const { asked, chip } = await setup({ countBucket: 3, colour: 'fair', measuring: false });
    expect(asked.length).toBeGreaterThanOrEqual(1);
    expect(new Set(asked).size).toBe(1);
    expect(chip()!.className).toContain('rh-fair');
  });

  it('after a path B unlock: asked again, and the answer given while locked (no event) shows', async () => {
    const b = lockBridge();
    const { asked, chip, core } = await setup({ countBucket: 3, colour: 'fair', measuring: false });
    const serverId = asked.at(-1)!;
    const before = asked.length;
    b.emit({ enabled: true, locked: true, pending: false, path: 'B', inCall: true });
    await screen.findByRole('dialog', { name: 'MVS is locked' });
    expect(chip()).toBeNull();
    // A tick while locked: the value changes, and no event reaches the page.
    core.simulateRelayHealth(serverId, { countBucket: 1, colour: 'low', measuring: false }, false);
    b.emit({ enabled: true, locked: false, pending: false, path: null });
    await screen.findByRole('textbox', { name: /^Message / });
    await act(async () => {});
    expect(asked.length).toBeGreaterThan(before);
    expect(asked.at(-1)).toBe(serverId);
    await waitFor(() => expect(chip()?.className).toContain('rh-low'));
  });
});
