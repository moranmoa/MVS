// Shared by the suites that render the whole app and then emit core events (TL on #614).

import { act, screen } from '@testing-library/react';

/**
 * The app is up and Shell's effects have run. The composer can be in the DOM
 * before them, and Shell subscribes to core events (report.received,
 * notify.click, update.gate, …) in effects: an event a test emitted in that gap
 * had no listener and was dropped (the CI flake under load in #596 and #614).
 */
export async function appReady(): Promise<void> {
  await screen.findByRole('textbox', { name: /^Message / });
  await act(async () => {});
}
