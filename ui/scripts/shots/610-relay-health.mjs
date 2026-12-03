import { chat, page, shot, PHONE } from './lib.mjs';

// ---- Relay health, the staff chip in the chat header (docs/ux/specs/relay-health.md §6): 610–614 ----
// The mock core's snapshot for servers I own: ?relayHealth=good|fair|low&relays=0..6&measuring=1 (6 is "6+").
// Members see nothing (owner, Q2), so there's no 615. The frames:
//   610-relay-health-good-he, 611-relay-health-fair-en-dark, 612-relay-health-low-he,
//   613-relay-health-measuring-he (tooltip open),
//   614-relay-health-narrow-he (600px: icon + number), 614-relay-health-narrow-phone-he (phone: icon only).

const BASE = '?demo=1&still=1&update=999999';

async function header(query, name, opts, hoverChip = false) {
  const p = await chat(`${BASE}&${query}`, 'x', opts);
  const chip = p.locator('.relay-health');
  await chip.waitFor();
  if (hoverChip) {
    await chip.hover();
    await p.locator('.relay-health-tip:not([hidden])').waitFor();
  } else {
    await p.mouse.move(0, 0);
  }
  await p.waitForTimeout(200);
  await shot(p, name);
  await p.close();
}

export default async function run() {
  await header('lang=he&theme=light&relayHealth=good&relays=6', '610-relay-health-good-he');
  await header('lang=en&theme=dark&relayHealth=fair&relays=4', '611-relay-health-fair-en-dark', { colorScheme: 'dark' });
  // Low at once, even while measuring.
  await header('lang=he&theme=light&relayHealth=low&relays=1&measuring=1', '612-relay-health-low-he');
  await header('lang=he&theme=light&relayHealth=fair&relays=5&measuring=1', '613-relay-health-measuring-he', undefined, true);
  // Under 40rem: the icon and the number; under 30rem (phone): the icon only.
  // Narrow widths open on the channel list: tap into the channel first.
  for (const [name, opts] of [
    ['614-relay-health-narrow-he', { width: 600, height: 700 }],
    ['614-relay-health-narrow-phone-he', PHONE],
  ]) {
    const p = await page(`${BASE}&lang=he&theme=light&relayHealth=fair&relays=4`, opts);
    await p.getByRole('button', { name: /^כללי/ }).click();
    await p.getByRole('article').first().waitFor();
    await p.locator('.relay-health').waitFor();
    await p.mouse.move(1, 1);
    await p.waitForTimeout(600);
    await shot(p, name);
    await p.close();
  }
}
