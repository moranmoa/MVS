import { chat, page, shot } from './lib.mjs';

// ---- 0.7.0 (G-53r): 637 ----
// The re-worded join.invalid (not valid or no longer works; nothing about why),
// then the owner's local toast after undoing a removal: send a current invite link.

export default async function run() {
  for (const lang of ['he', 'en']) {
    const p = await page(`?demo=1&still=1&lang=${lang}&theme=light&update=999999`);
    await p.getByRole('button', { name: lang === 'he' ? 'בית' : 'Home' }).click();
    await p.getByRole('button', { name: lang === 'he' ? /הצטרפות בלינק/ : /Join with a link/ }).click();
    await p.getByRole('dialog').getByLabel(lang === 'he' ? 'לינק הזמנה' : 'Invite link', { exact: true }).fill('mvs://jion/typo');
    await p.getByRole('dialog').getByRole('button', { name: lang === 'he' ? 'הצטרפות' : 'Join', exact: true }).click();
    await p.getByRole('dialog').locator('.error').waitFor({ timeout: 5000 });
    await p.waitForTimeout(250);
    await shot(p, `637-join-invalid-${lang}`);
    await p.close();
  }
  {
    const p = await chat('?demo=1&still=1&lang=he&theme=light&update=999999', 'x');
    await p.getByRole('button', { name: 'הגדרות השרת' }).click();
    await p.getByRole('tab', { name: 'חברים' }).click();
    const panel = p.getByRole('tabpanel');
    await panel.getByRole('button', { name: 'הרחקה מהשרת' }).nth(1).click();
    await p.getByRole('alertdialog').getByRole('button', { name: 'הרחקה', exact: true }).click();
    await p.getByRole('alertdialog').waitFor({ state: 'detached' });
    await p.getByRole('tab', { name: 'חשבונות שהורחקו' }).click();
    await p.locator('.removed-accounts .removed-undo').first().click();
    await p.locator('.toast', { hasText: 'לינק הזמנה עדכני' }).waitFor();
    // The toasts sit under the settings dialog; close it to show them.
    await p.keyboard.press('Escape');
    await p.getByRole('dialog').waitFor({ state: 'detached' });
    await p.waitForTimeout(250);
    await shot(p, '637-undo-kick-reinvite-he');
    await p.close();
  }
}
