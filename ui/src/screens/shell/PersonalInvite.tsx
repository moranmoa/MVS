// GAP-29 (docs/security/threat-model.md RA-1..RA-12, core #750/#754/#756):
// after the owner undoes a removal, a single-use invite only that account can
// join through. The owner creates it here, copies it and sends it; the line then
// says when it has been used or has lapsed. The link is a bearer credential
// (RA-11): it is shown and copied, never logged, put in a toast or announced.
// PO (#758 follow-up): the offer lives in the app store for this run
// (ReadmitEntry), so it is still there when the owner comes back to the page.

import { useEffect, useRef, useState } from 'react';
import { FormattedMessage, useIntl } from 'react-intl';
import { useAppStore } from '../../app/App';
import type { ReadmitEntry } from '../../app/store';
import { useCore, useCoreEvent, type Id } from '../../core';
import { InviteBox } from '../../components/common';

type Done = 'usedUp' | 'expired' | 'revoked';

/** setTimeout's ceiling: a later expiry is checked again after this long. */
const MAX_TIMER = 2 ** 31 - 1;
/** A new invite not listed yet: look again this often, at most this many times. */
const RECHECK_MS = 2000;
const MAX_RECHECKS = 30;

export function PersonalInvite({ serverId, entry }: { serverId: Id; entry: ReadmitEntry }) {
  const core = useCore();
  const intl = useIntl();
  const store = useAppStore();
  const { userId, name, invite } = entry;
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  const [done, setDone] = useState<Done | null>(entry.usedShown ? 'usedUp' : null);
  const [tick, setTick] = useState(0);
  // Invite ids this component has seen in listInvites, and the look-agains
  // while a new one isn't listed yet.
  const seen = useRef(new Set<Id>());
  const rechecks = useRef(0);
  const recheck = useRef<ReturnType<typeof setTimeout>>(undefined);

  const create = async () => {
    if (busy) return;
    setBusy(true);
    setFailed(false);
    try {
      // The core's default expiry (24 h); the contract caps it at 72 h.
      const created = await core.createPersonalInvite(serverId, userId);
      rechecks.current = 0;
      setDone(null);
      store.readmitUpdate(serverId, userId, { invite: { id: created.id, link: created.link, expiresAt: created.expiresAt }, usedShown: undefined });
    } catch {
      setFailed(true);
    } finally {
      setBusy(false);
    }
  };

  // Used, revoked (from the Invite page) or lapsed: from the core's invite list,
  // checked on open, when the server changes and when the expiry comes.
  useEffect(() => {
    if (!invite || done) return;
    let live = true;
    void core.listInvites(serverId).then(
      (l) => {
        if (!live) return;
        const i = l.find((x) => x.id === invite.id);
        const expiresAt = i?.expiresAt ?? invite.expiresAt;
        if (i) seen.current.add(invite.id);
        // TL (#758): missing from the list counts as revoked only once it was
        // seen there; before that the list may simply lag, so stay open and look again.
        if (!i && !seen.current.has(invite.id)) {
          if (expiresAt !== undefined && expiresAt <= Date.now()) setDone('expired');
          else if (rechecks.current++ < MAX_RECHECKS) recheck.current = setTimeout(() => setTick((n) => n + 1), RECHECK_MS);
          return;
        }
        const reason: Done | null = !i
          ? 'revoked'
          : i.revoked
            ? 'revoked'
            : i.maxUses > 0 && i.uses >= i.maxUses
              ? 'usedUp'
              : expiresAt !== undefined && expiresAt <= Date.now()
                ? 'expired'
                : null;
        if (!reason) return;
        setDone(reason);
        // PO: "used" shows once; the next visit drops the entry.
        if (reason === 'usedUp') store.readmitUpdate(serverId, userId, { usedShown: true });
      },
      () => {},
    );
    return () => {
      live = false;
      clearTimeout(recheck.current);
    };
  }, [core, store, serverId, userId, invite, done, tick]);
  useEffect(() => {
    if (invite?.expiresAt === undefined || done) return;
    const t = setTimeout(() => setTick((n) => n + 1), Math.min(Math.max(0, invite.expiresAt - Date.now()) + 50, MAX_TIMER));
    return () => clearTimeout(t);
  }, [invite, done]);
  useCoreEvent(
    'server.updated',
    (s) => {
      if (s.id === serverId) setTick((n) => n + 1);
    },
    [serverId],
  );

  const createButton = (id: 'readmit.create' | 'readmit.createAgain') => (
    <button type="button" className="secondary small" disabled={busy} onClick={() => void create()}>
      {busy && <span className="spinner" aria-hidden="true" />}
      <FormattedMessage id={id} values={{ name }} />
    </button>
  );

  return (
    <div className="personal-invite stack-tight">
      {!invite && !done && createButton('readmit.create')}
      {invite && !done && (
        <>
          <InviteBox link={invite.link} />
          <p className="muted small">
            <FormattedMessage
              id="readmit.hint"
              values={{ name, date: invite.expiresAt !== undefined ? intl.formatDate(invite.expiresAt, { dateStyle: 'medium', timeStyle: 'short' }) : '' }}
            />
          </p>
          {/* UX (#740): an instruction of its own, not announced (RA-11, like the link). */}
          <p className="muted small">
            <FormattedMessage id="readmit.sendPrivately" values={{ name }} />
          </p>
        </>
      )}
      {done && (
        <>
          <p className="muted small" role="status">
            <FormattedMessage id={`readmit.${done}`} values={{ name }} />
          </p>
          {done !== 'usedUp' && createButton('readmit.createAgain')}
        </>
      )}
      {failed && (
        <p className="error small" role="alert">
          <FormattedMessage id="invite.failed" />
        </p>
      )}
    </div>
  );
}
