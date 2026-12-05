// GAP-29 (threat-model RA-1..RA-12, core #750/#754/#756): after undoing a
// removal, the owner creates a single-use invite only that account can join
// through, copies it, and sees when it was used or lapsed. The link is a bearer
// credential (RA-11): never logged, never in a toast or an announcement.

import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { App } from '../app/App';
import type { Settings } from '../app/settings';
import { MockCore, type MockOptions } from '../core/mock';
import { guardCore } from '../core/sanitize';

const settings: Settings = { locale: 'en', theme: 'light', uiScale: 1, fontSize: 15 };

afterEach(() => {
  vi.restoreAllMocks();
});

async function setup(options: MockOptions = {}, prepare?: (core: MockCore) => void) {
  const core = new MockCore({ demo: true, speed: 0, simulateActivity: false, ...options });
  prepare?.(core);
  render(<App core={core} initialSettings={settings} />);
  await screen.findByRole('textbox', { name: /^Message / });
  const me = (await core.getIdentity())!.id;
  const server = (await core.listServers()).find((s) => s.ownerId === me)!;
  const other = (await core.listMembers(server.id)).find((m) => m.id !== me && !m.isOwner)!;
  await act(async () => {
    await core.kickMember(server.id, other.id);
  });
  const sidebar = screen.getByRole('complementary', { name: 'Channels' });
  fireEvent.click(within(sidebar).getByRole('button', { name: 'Server settings' }));
  const dialog = screen.getByRole('dialog');
  await act(async () => {
    fireEvent.click(within(dialog).getByRole('tab', { name: 'Removed accounts' }));
  });
  const panel = within(dialog).getByRole('tabpanel', { name: 'Removed accounts' });
  await act(async () => {
    fireEvent.click(await within(panel).findByRole('button', { name: /^Undo removal of / }));
  });
  await within(panel).findByText(/^Removal undone for /);
  const name = other.displayName || other.shortCode;
  /** Leave the page and open it again (the dialog stays open). */
  const revisit = async () => {
    await act(async () => {
      fireEvent.click(within(dialog).getByRole('tab', { name: 'Members' }));
    });
    await act(async () => {
      fireEvent.click(within(dialog).getByRole('tab', { name: 'Removed accounts' }));
    });
    return within(dialog).getByRole('tabpanel', { name: 'Removed accounts' });
  };
  return { core, server, other, panel, name, revisit };
}

const para = (panel: HTMLElement, text: string) =>
  waitFor(
    () => {
      const p = [...panel.querySelectorAll('p')].find((x) => x.textContent === text);
      if (!p) throw new Error(`no paragraph: ${text}`);
      return p;
    },
    { timeout: 5000 },
  );

/** A name as the catalogs isolate it (FSI … PDI). */
const iso = (name: string) => `\u2068${name}\u2069`;

const createButton = (panel: HTMLElement, name: string) => within(panel).getByRole('button', { name: `Create a single-use link for ${iso(name)}` });

describe('GAP-29: a personal invite after an undo', () => {
  it("creates one for that account (the core's default expiry), shows it with Copy and who can use it; the server's link stays", async () => {
    let spy!: { mock: { results: { value: Promise<{ link: string }> }[] } } & ((...a: unknown[]) => unknown);
    const { core, server, panel, name } = await setup({}, (c) => {
      spy = vi.spyOn(c, 'createPersonalInvite') as never;
    });
    const before = (await core.listServers()).find((s) => s.id === server.id)!.inviteLink;
    await act(async () => {
      fireEvent.click(createButton(panel, name));
    });
    // The removed account's key as the core listed it (64 hex; the demo pads its short ids).
    expect(spy).toHaveBeenCalledWith(server.id, expect.stringMatching(/^[0-9a-f]{64}$/));
    const { link } = await spy.mock.results[0]!.value;
    expect(await within(panel).findByText(link)).toBeTruthy();
    expect(within(panel).getByRole('button', { name: 'Copy' })).toBeTruthy();
    const hint = [...panel.querySelectorAll('p')].find((p) => p.textContent?.startsWith(`Only ${iso(name)} can join with this link, and only once. It works until \u2068`));
    expect(hint).toBeTruthy();
    // Never the server's own link (CONFORMANCE: createPersonalInvite).
    expect((await core.listServers()).find((s) => s.id === server.id)!.inviteLink).toBe(before);
    expect((await core.listInvites(server.id)).at(-1)).toMatchObject({ maxUses: 1, uses: 0, revoked: false });
  });

  it('once used: says so, the link goes, and nothing offers another', async () => {
    const { panel, name } = await setup({ personalInviteUseMs: 20 });
    await act(async () => {
      fireEvent.click(createButton(panel, name));
    });
    const status = await para(panel, `${iso(name)} used the link.`);
    expect(status.closest('[role="status"]')).toBeTruthy();
    expect(within(panel).queryByRole('button', { name: 'Copy' })).toBeNull();
    expect(within(panel).queryByRole('button', { name: /^Create a/ })).toBeNull();
  });

  it('lapsed: "expired", the link goes, and a new one can be made', async () => {
    const { panel, name } = await setup({}, (c) => {
      const real = c.createPersonalInvite.bind(c);
      // Lapses 1.5 s after it is made: long enough to see the link first on a busy runner.
      vi.spyOn(c, 'createPersonalInvite').mockImplementation((sv, u) => real(sv, u, { expiresMs: Date.now() + 1500 }));
    });
    await act(async () => {
      fireEvent.click(createButton(panel, name));
    });
    await within(panel).findByRole('button', { name: 'Copy' });
    await para(panel, 'The link expired before it was used.');
    expect(within(panel).queryByRole('button', { name: 'Copy' })).toBeNull();
    expect(within(panel).getByRole('button', { name: `Create a new link for ${iso(name)}` })).toBeTruthy();
  }, 20_000);

  it('revoked on the Invite page: says so', async () => {
    const { core, server, panel, name } = await setup();
    await act(async () => {
      fireEvent.click(createButton(panel, name));
    });
    await within(panel).findByRole('button', { name: 'Copy' });
    const id = (await core.listInvites(server.id)).at(-1)!.id;
    await act(async () => {
      await core.revokeInvite(server.id, id);
    });
    await para(panel, 'The link was revoked.');
  });

  it('TL: a new link the list does not show yet stays open (no false "revoked"); once seen, gone means revoked', async () => {
    let lag = true;
    let drop = false;
    const { core, server, panel, name } = await setup({}, (c) => {
      const real = c.listInvites.bind(c);
      vi.spyOn(c, 'listInvites').mockImplementation(async (s) => {
        const l = await real(s);
        // First the list lags behind the create, then it lists it, then it's gone.
        return lag || drop ? l.filter((i) => i.maxUses !== 1) : l;
      });
    });
    await act(async () => {
      fireEvent.click(createButton(panel, name));
    });
    await within(panel).findByRole('button', { name: 'Copy' });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 50));
    });
    expect([...panel.querySelectorAll('p')].some((p) => p.textContent === 'The link was revoked.')).toBe(false);
    expect(within(panel).getByRole('button', { name: 'Copy' })).toBeTruthy();
    // Now listed (seen), then missing: revoked.
    lag = false;
    const touch = async () => {
      const s = (await core.listServers()).find((x) => x.id === server.id)!;
      (core as unknown as { emit: (e: string, p: unknown) => void }).emit('server.updated', s);
    };
    await act(touch);
    await act(async () => {
      await new Promise((r) => setTimeout(r, 20));
    });
    expect(within(panel).getByRole('button', { name: 'Copy' })).toBeTruthy();
    drop = true;
    await act(touch);
    await para(panel, 'The link was revoked.');
  });

  it('a failure says so and the button stays', async () => {
    const { panel, name } = await setup({}, (c) => {
      vi.spyOn(c, 'createPersonalInvite').mockRejectedValueOnce({ code: 'internal' });
    });
    await act(async () => {
      fireEvent.click(createButton(panel, name));
    });
    expect((await within(panel).findByRole('alert')).textContent).toBe("That didn't work. Try again.");
    expect(createButton(panel, name)).toBeTruthy();
  });

  it('RA-11: the link never reaches the console, a toast or a live region', async () => {
    const logs = (['log', 'info', 'warn', 'error', 'debug'] as const).map((k) => vi.spyOn(console, k));
    let spy!: { mock: { results: { value: Promise<{ link: string }> }[] } } & ((...a: unknown[]) => unknown);
    // Used 1.5 s after it is made: long enough to see the link first on a slow CI runner (30 ms raced on #758).
    const { panel, name } = await setup({ personalInviteUseMs: 1500 }, (c) => {
      spy = vi.spyOn(c, 'createPersonalInvite') as never;
    });
    await act(async () => {
      fireEvent.click(createButton(panel, name));
    });
    const { link } = await spy.mock.results[0]!.value;
    await within(panel).findByText(link);
    for (const r of screen.queryAllByRole('status').concat(screen.queryAllByRole('alert'))) expect(r.textContent).not.toContain(link);
    for (const t of document.querySelectorAll('.toast')) expect(t.textContent).not.toContain(link);
    await para(panel, `${iso(name)} used the link.`);
    for (const l of logs) for (const call of l.mock.calls) expect(JSON.stringify(call)).not.toContain(link);
  }, 20_000);
});

describe('GAP-29: the offer stays for this run (PO, #758 follow-up)', () => {
  it('a revisit shows the same link with Copy and the send-privately line; Dismiss drops it', async () => {
    let spy!: { mock: { results: { value: Promise<{ link: string }> }[] } } & ((...a: unknown[]) => unknown);
    const { panel, name, revisit } = await setup({}, (c) => {
      spy = vi.spyOn(c, 'createPersonalInvite') as never;
    });
    await act(async () => {
      fireEvent.click(createButton(panel, name));
    });
    const { link } = await spy.mock.results[0]!.value;
    await within(panel).findByText(link);
    const again = await revisit();
    expect(await within(again).findByText(link)).toBeTruthy();
    expect(within(again).getByRole('button', { name: 'Copy' })).toBeTruthy();
    await para(again, `Send the link only to ${iso(name)}, in a private message, not in a group.`);
    expect(spy).toHaveBeenCalledTimes(1);
    await act(async () => {
      fireEvent.click(within(again).getByRole('button', { name: `Dismiss the note about ${iso(name)}` }));
    });
    expect(within(again).queryByText(link)).toBeNull();
    expect(within(again).queryByText(/^Removal undone for /)).toBeNull();
  });

  it('"used" shows once; the next visit drops the entry', async () => {
    const { panel, name, revisit } = await setup({ personalInviteUseMs: 20 });
    await act(async () => {
      fireEvent.click(createButton(panel, name));
    });
    await para(panel, `${iso(name)} used the link.`);
    const again = await revisit();
    expect(within(again).queryByText(/^Removal undone for /)).toBeNull();
    expect([...again.querySelectorAll('p')].some((p) => p.textContent?.includes('used the link'))).toBe(false);
  });

  it('removed again: the entry and its link go', async () => {
    let spy!: { mock: { results: { value: Promise<{ link: string }> }[] } } & ((...a: unknown[]) => unknown);
    // An undone account isn't a member, so the mock can't kick it again: its list says so instead.
    let again = false;
    let removed: unknown[] = [];
    const { core, server, panel, name } = await setup({}, (c) => {
      spy = vi.spyOn(c, 'createPersonalInvite') as never;
      const real = c.listRemovedMembers.bind(c);
      vi.spyOn(c, 'listRemovedMembers').mockImplementation(async (sv) => {
        const l = await real(sv);
        if (l.length) removed = l;
        return (again ? removed : l) as never;
      });
    });
    await act(async () => {
      fireEvent.click(createButton(panel, name));
    });
    const { link } = await spy.mock.results[0]!.value;
    await within(panel).findByText(link);
    again = true;
    await act(async () => {
      (core as unknown as { emit: (e: string, p: unknown) => void }).emit('members.changed', { serverId: server.id, members: await core.listMembers(server.id) });
    });
    await waitFor(() => expect(within(panel).queryByText(link)).toBeNull());
    expect(within(panel).queryByText(/^Removal undone for /)).toBeNull();
  });
});

describe('GAP-29: the contract (mock and sanitizer)', () => {
  it('the mock checks as the core: 24 h by default, 72 h at most, a 64-hex key; never relinks the server', async () => {
    const core = new MockCore({ demo: true, speed: 0, simulateActivity: false });
    const me = (await core.getIdentity())!.id;
    const server = (await core.listServers()).find((s) => s.ownerId === me)!;
    const key = 'b'.repeat(64);
    const now = Date.now();
    const inv = await core.createPersonalInvite(server.id, key);
    expect(inv.maxUses).toBe(1);
    expect(inv.expiresAt! - now).toBeGreaterThanOrEqual(24 * 3600_000 - 1000);
    expect(inv.expiresAt! - now).toBeLessThanOrEqual(24 * 3600_000 + 1000);
    await expect(core.createPersonalInvite(server.id, key, { expiresMs: now + 73 * 3600_000 })).rejects.toMatchObject({ code: 'bad-request' });
    await expect(core.createPersonalInvite(server.id, key, { expiresMs: now - 1 })).rejects.toMatchObject({ code: 'bad-request' });
    await expect(core.createPersonalInvite(server.id, 'Not a key!')).rejects.toMatchObject({ code: 'bad-request' });
    expect((await core.listServers()).find((s) => s.id === server.id)!.inviteLink).not.toBe(inv.link);
    expect(Object.keys((await core.listInvites(server.id)).at(-1)!)).not.toContain('forKey');
  });

  it('the sanitizer keeps it single-use and cleans the link', async () => {
    const core = new MockCore({ demo: true, speed: 0, simulateActivity: false });
    vi.spyOn(core, 'createPersonalInvite').mockResolvedValue({ id: 'c'.repeat(64), link: 'mvs://join/abc‮', expiresAt: -5, maxUses: 9 } as never);
    const r = await guardCore(core).createPersonalInvite('s', 'b'.repeat(64));
    expect(r.maxUses).toBe(1);
    expect(r.expiresAt).toBeUndefined();
    expect(r.link).not.toContain('‮');
  });
});

describe('GAP-29: offered with the undo line only', () => {
  it('no personal-invite button before an undo', async () => {
    const core = new MockCore({ demo: true, speed: 0, simulateActivity: false });
    render(<App core={core} initialSettings={settings} />);
    await screen.findByRole('textbox', { name: /^Message / });
    const sidebar = screen.getByRole('complementary', { name: 'Channels' });
    fireEvent.click(within(sidebar).getByRole('button', { name: 'Server settings' }));
    const dialog = screen.getByRole('dialog');
    await act(async () => {
      fireEvent.click(within(dialog).getByRole('tab', { name: 'Removed accounts' }));
    });
    await waitFor(() => expect(within(dialog).getByRole('tabpanel', { name: 'Removed accounts' })).toBeTruthy());
    expect(within(dialog).queryByRole('button', { name: /^Create a single-use link/ })).toBeNull();
  });
});
