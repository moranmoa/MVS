// The desktop shell's own dialogs (the link prompt) follow the app's language:
// the renderer reports it through the bridge's setUiLanguage (desktop/src/externalLink.js).

import { render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { App } from '../app/App';
import type { Settings } from '../app/settings';
import { MockCore } from '../core/mock';
import { setUiLanguage } from '../core/ipc';

vi.mock('../voice', () => ({
  useVoiceEngine: () => ({ ready: true, speaking: {}, peerFailed: {}, setMicMuted: () => {}, inputs: [], outputs: [], setInput: () => {}, setOutput: () => {}, inputLevel: () => 0, deafened: false, setDeafened: () => {}, volumes: {}, setVolume: () => {} }),
}));

afterEach(() => Reflect.deleteProperty(window, 'mvs'));

describe("the app's language reaches the desktop shell", () => {
  it.each(['he', 'en'] as const)('%s: reported on start', async (locale) => {
    const report = vi.fn(async (_lang: string) => true);
    (window as { mvs?: unknown }).mvs = { setUiLanguage: report };
    const settings: Settings = { locale, theme: 'light', uiScale: 1, fontSize: 15 };
    render(<App core={new MockCore({ demo: true, speed: 0, simulateActivity: false })} initialSettings={settings} />);
    await screen.findByRole('textbox');
    await waitFor(() => expect(report).toHaveBeenLastCalledWith(locale));
  });

  it('outside the desktop app, or when the shell refuses or throws, nothing breaks', async () => {
    expect(await setUiLanguage('he', undefined)).toBe(false);
    expect(await setUiLanguage('he', { onEvent: () => () => {} } as never)).toBe(false);
    expect(await setUiLanguage('he', { setUiLanguage: async () => false } as never)).toBe(false);
    expect(await setUiLanguage('he', { setUiLanguage: async () => Promise.reject(new Error('x')) } as never)).toBe(false);
    expect(await setUiLanguage('he', { setUiLanguage: async () => true } as never)).toBe(true);
  });
});
