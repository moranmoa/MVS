import { chat, shot } from './lib.mjs';

/** Settings → Privacy, scrolled to the port-map switch. */
async function privacy(query, name, opts) {
  const p = await chat(`?demo=1&still=1&update=999999&${query}`, 'x', opts);
  await p.getByRole('button', { name: /^(הגדרות|Settings)$/ }).first().click();
  await p.getByRole('button', { name: /^(פרטיות|Privacy)$/ }).click();
  const sw = p.getByRole('switch', { name: /פתיחת פורט בנתב|Open a port on my router/ });
  await sw.waitFor();
  await p.locator('#port-map-status').scrollIntoViewIfNeeded();
  await p.mouse.move(0, 0);
  await p.waitForTimeout(200);
  await shot(p, name);
  await p.close();
}

/** Settings → Diagnostics, the "Port mapping: {state}" row. */
async function diagnostics(query, name, opts) {
  const p = await chat(`?demo=1&still=1&update=999999&${query}`, 'x', opts);
  await p.getByRole('button', { name: /^(הגדרות|Settings)$/ }).first().click();
  await p.getByRole('button', { name: /^(אבחון|Diagnostics)$/ }).click();
  await p.locator('.diag-portmap').waitFor();
  await p.mouse.move(0, 0);
  await p.waitForTimeout(200);
  await shot(p, name);
  await p.close();
}

export default async function run() {
  // ---- R1b, router port mapping (relay-in-app.md §3): 532–534, 538; diagnostics 620–621 ----
  await privacy('lang=he&theme=light&portMap=on&unreachable=1', '532-portmap-on-he');
  await privacy('lang=en&theme=dark&portMap=refused', '533-portmap-refused-en-dark', { colorScheme: 'dark' });
  // The diagnostics row (relay-in-app §3).
  await diagnostics('lang=he&theme=light&portMap=refused', '620-portmap-diagnostics-he');
  await diagnostics('lang=en&theme=dark&portMap=on', '621-portmap-diagnostics-en-dark', { colorScheme: 'dark' });
  // #657: no answering router, the listen port to forward by hand.
  await privacy('lang=he&theme=light&portMap=unavailable', '534-portmap-unavailable-port-he');
  {
    // The one-time ask (auto owner, not reachable for 5 minutes).
    const p = await chat('?demo=1&still=1&update=999999&lang=he&theme=light&portMapAsk=1', 'x');
    await p.getByRole('dialog', { name: 'לפתוח פורט בנתב?' }).waitFor();
    await p.waitForTimeout(200);
    await shot(p, '538-portmap-ask-he');
    await p.close();
  }
}
