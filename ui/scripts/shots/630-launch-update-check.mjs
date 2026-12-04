import { chat, shot } from './lib.mjs';

// ---- 0.7.0: the launch update check and "Can't check for updates" (docs/ux/specs/launch-update-check.md §5): 630–635 ----
// The mock: ?launchCheck=<ms> (sync held while the check runs), ?unverified[&unverifiedRetry=ok|hang].
// 636 (the topic dialog with no gate) comes with the gate-removal PR.

const BASE = '?demo=1&still=1&update=999999';

async function open(query, opts) {
  return chat(`${BASE}&${query}`, 'x', opts);
}

async function done(p, name) {
  await p.mouse.move(0, 0);
  await p.waitForTimeout(200);
  await shot(p, name);
  await p.close();
}

export default async function run() {
  // 630/631: the slim neutral bar after 2 s, a draft typed, send held.
  for (const [query, name, opts, label, draft] of [
    ['lang=he&theme=light', '630-launch-checking-he', undefined, 'בודקים אם יש עדכון ל-MVS…', 'רגע, אני רק מסיים לכתוב'],
    ['lang=en&theme=dark', '631-launch-checking-en-dark', { colorScheme: 'dark' }, 'Checking for updates…', 'Back in a sec'],
  ]) {
    const p = await open(`${query}&launchCheck=600000`, opts);
    await p.getByRole('region', { name: label }).waitFor();
    await p.locator('textarea').first().fill(draft);
    await done(p, name);
  }
  {
    // 632: past the grace, "Details" open with the last check date.
    const p = await open('lang=he&theme=light&unverified=1');
    const b = p.getByRole('region', { name: 'אי אפשר לבדוק עדכונים' });
    await b.waitFor();
    await b.locator('details summary').click();
    await done(p, '632-unverified-he');
  }
  {
    // 633: Try again pressed and running.
    const p = await open('lang=en&theme=dark&unverified=1&unverifiedRetry=hang', { colorScheme: 'dark' });
    const b = p.getByRole('region', { name: "Can't check for updates" });
    await b.waitFor();
    await b.getByRole('button', { name: 'Try again' }).click();
    await b.getByText('Checking…').waitFor();
    await done(p, '633-unverified-retrying-en-dark');
  }
  {
    // 634: the retry failed.
    const p = await open('lang=he&theme=light&unverified=1');
    const b = p.getByRole('region', { name: 'אי אפשר לבדוק עדכונים' });
    await b.waitFor();
    await b.getByRole('button', { name: 'לנסות שוב' }).click();
    await b.getByText('הבדיקה לא הצליחה. אפשר לנסות שוב.').waitFor();
    await done(p, '634-unverified-failed-he');
  }
  {
    // 635: a check worked: the banner gone, the toast.
    const p = await open('lang=he&theme=light&unverified=1&unverifiedRetry=ok');
    const b = p.getByRole('region', { name: 'אי אפשר לבדוק עדכונים' });
    await b.waitFor();
    await b.getByRole('button', { name: 'לנסות שוב' }).click();
    await p.getByText('הבדיקה לעדכונים הצליחה. אפשר להמשיך כרגיל.').waitFor();
    await done(p, '635-unverified-cleared-he');
  }
}
