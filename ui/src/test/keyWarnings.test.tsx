// React "unique key" warnings from ICU rich-text tags (<ltr>, <kbd>): react-intl returns the
// parts as an array, so each tag element needs its own key. This file is on its own because
// React prints each key warning once per module: an earlier test in a shared file would hide it.

import { act, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi, type MockInstance } from 'vitest';
import { App } from '../app/App';
import type { Settings } from '../app/settings';
import { MockCore, type MockOptions } from '../core/mock';

vi.mock('../voice', () => ({
  useVoiceEngine: () => ({ ready: true, speaking: {}, peerFailed: {}, setMicMuted: () => {}, inputs: [], outputs: [], setInput: () => {}, setOutput: () => {}, inputLevel: () => 0, deafened: false, setDeafened: () => {}, volumes: {}, setVolume: () => {} }),
}));

const en: Settings = { locale: 'en', theme: 'light', uiScale: 1, fontSize: 15 };

let error: MockInstance;
beforeEach(() => {
  error = vi.spyOn(console, 'error').mockImplementation(() => {});
});
afterEach(() => error.mockRestore());
const keyWarnings = () => error.mock.calls.filter((args) => args.some((a) => typeof a === 'string' && a.includes('unique "key"')));

async function setup(options: MockOptions = {}) {
  render(<App core={new MockCore({ demo: true, speed: 0, simulateActivity: false, ...options })} initialSettings={en} />);
  await screen.findByRole('textbox', { name: /^Message / });
}

describe('no React key warnings from rich-text tags', () => {
  it('Settings → Appearance (the zoom hint, three <kbd>) and Privacy (the cap range, two <ltr>; the port line)', async () => {
    await setup({ portMapState: 'refused', portMapOn: true });
    fireEvent.click(screen.getAllByRole('button', { name: 'Settings' })[0]);
    expect(screen.getByText('Ctrl+0')).toBeTruthy();
    await act(async () => {
      fireEvent.click(screen.getByRole('button', { name: 'Privacy' }));
    });
    await screen.findByRole('switch', { name: 'Relay for your members' });
    expect(document.getElementById('port-map-status')?.textContent).toContain('open port 4100');
    expect(keyWarnings()).toEqual([]);
  });
});

describe('no React key warnings while editing (the edit hint, two <kbd>)', () => {
  it('↑ in an empty composer opens my last message with "Enter to save · Esc to cancel"', async () => {
    await setup();
    const box = screen.getByRole('textbox', { name: /^Message / }) as HTMLTextAreaElement;
    fireEvent.change(box, { target: { value: 'hello from me' } });
    await act(async () => {
      fireEvent.keyDown(box, { key: 'Enter' });
    });
    await act(async () => {
      fireEvent.keyDown(box, { key: 'ArrowUp' });
    });
    expect(screen.getByText('Editing message')).toBeTruthy();
    expect(document.querySelectorAll('kbd').length).toBeGreaterThanOrEqual(2);
    expect(keyWarnings()).toEqual([]);
  });
});
