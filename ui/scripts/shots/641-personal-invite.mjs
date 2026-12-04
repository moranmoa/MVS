import { chat, shot } from './lib.mjs';

// ---- 0.7.x (GAP-29, re-admission): 641 ----
// After an undo in Removed accounts, the owner's single-use invite for that
// account: offered, created (link + Copy + who/until), then used.

async function undoOne(lang, query = '') {
  const he = lang === 'he';
  const p = await chat(`?demo=1&still=1&lang=${lang}&theme=light&update=999999${query}`, 'x');
  await p.getByRole('button', { name: he ? 'הגדרות השרת' : 'Server settings' }).click();
  await p.getByRole('tab', { name: he ? 'חברים' : 'Members' }).click();
  const panel = p.getByRole('tabpanel');
  for (let i = 0; i < 2; i++) {
    await panel.getByRole('button', { name: he ? 'הרחקה מהשרת' : 'Remove from server' }).nth(1).click();
    await p.getByRole('alertdialog').getByRole('button', { name: he ? 'הרחקה' : 'Remove', exact: true }).click();
    await p.getByRole('alertdialog').waitFor({ state: 'detached' });
  }
  await p.getByRole('tab', { name: he ? 'חשבונות שהורחקו' : 'Removed accounts' }).click();
  await p.locator('.removed-accounts .removed-undo').first().click();
  await p.locator('.personal-invite button').waitFor();
  return p;
}

export default async function run() {
  for (const lang of ['he', 'en']) {
    const p = await undoOne(lang);
    await p.mouse.move(1, 1);
    await p.waitForTimeout(250);
    await shot(p, `641-personal-invite-offer-${lang}`);
    await p.locator('.personal-invite button').click();
    await p.locator('.personal-invite .invite-link').waitFor();
    await p.mouse.move(1, 1);
    await p.waitForTimeout(250);
    await shot(p, `641-personal-invite-created-${lang}`);
    await p.close();
  }
  {
    const p = await undoOne('he', '&personalInviteUse=300');
    await p.locator('.personal-invite button').click();
    await p.locator('.personal-invite [role="status"]').waitFor({ timeout: 5000 });
    await p.mouse.move(1, 1);
    await p.waitForTimeout(250);
    await shot(p, '641-personal-invite-used-he');
    await p.close();
  }
}
