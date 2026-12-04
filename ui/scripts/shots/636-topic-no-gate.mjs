import { chat, shot } from './lib.mjs';

// ---- 0.7.0 (#706, docs/ux/specs/launch-update-check.md §3): 636 ----
// Two members still run an older MVS (?outdated), and the topic saves anyway:
// no "members need to update" text. Rename / close / the age limit still gate.

export default async function run() {
  const p = await chat('?demo=1&still=1&lang=he&theme=light&update=999999&outdated=1', 'x');
  await p.locator('.chat-topic').click();
  const dialog = p.getByRole('dialog', { name: 'נושא הערוץ' });
  await dialog.getByRole('button', { name: 'עריכת הנושא' }).click();
  const topic = 'ערב משחקים ביום חמישי ב-21:00. מי שמגיע מוקדם פותח את הלובי.';
  await dialog.getByRole('textbox').fill(topic);
  await dialog.getByRole('button', { name: 'שמירה' }).click();
  await p.locator('.chat-topic', { hasText: 'מי שמגיע מוקדם' }).waitFor();
  await p.mouse.move(1, 1);
  await p.waitForTimeout(300);
  await shot(p, '636-topic-no-gate-he');
  await p.close();
}
