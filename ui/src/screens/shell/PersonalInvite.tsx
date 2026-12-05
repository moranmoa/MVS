// GAP-29 (docs/security/threat-model.md RA-1..RA-12, core #750/#754/#756):
// after the owner undoes a removal, a single-use invite only that account can
// join through. The owner creates it here, copies it and sends it; the line then
// says when it has been used or has lapsed. The link is a bearer credential
// (RA-11): it is shown and copied, never logged, put in a toast or announced.

import { useEffect, useRef, useState } from 'react';
import { FormattedMessage, useIntl } from 'react-intl';
import { useCore, useCoreEvent, type CreatedInvite, type Id } from '../../core';
import { InviteBox } from '../../components/common';

type State =
  | { kind: 'idle' }
  | { kind: 'busy' }
  | { kind: 'failed' }
  | { kind: 'open'; invite: CreatedInvite }
  | { kind: 'done'; reason: 'usedUp' | 'expired' | 'revoked' };

/** setTimeout's ceiling: a later expiry is checked again after this long. */
const MAX_TIMER = 2 ** 31 - 1;
/** A new invite not listed yet: look again this often, at most this many times. */
const RECHECK_MS = 2000;
const MAX_RECHECKS = 30;

export function PersonalInvite({ serverId, userId, name }: { serverId: Id; userId: Id; name: string }) {
  const core = useCore();
  const intl = useIntl();
  const [state, setState] = useState<State>({ kind: 'idle' });
  const [tick, setTick] = useState(0);
  // Invite ids this component has seen in listInvites, and the look-agains
  // while a new one isn't listed yet.
  const seen = useRef(new Set<Id>());
  const rechecks = useRef(0);
  const recheck = useRef<ReturnType<typeof setTimeout>>(undefined);
  const invite = state.kind === 'open' ? state.invite : null;

  const create = async () => {
    if (state.kind === 'busy') return;
    setState({ kind: 'busy' });
    try {
      // The core's default expiry (24 h); the contract caps it at 72 h.
      const created = await core.createPersonalInvite(serverId, userId);
      rechecks.current = 0;
      setState({ kind: 'open', invite: created });
    } catch {
      setState({ kind: 'failed' });
    }
  };

  // Used, revoked (from the Invite page) or lapsed: from the core's invite list,
  // checked when the server changes and when the expiry comes.
  useEffect(() => {
    if (!invite) return;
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
          if (expiresAt !== undefined && expiresAt <= Date.now()) setState({ kind: 'done', reason: 'expired' });
          else if (rechecks.current++ < MAX_RECHECKS) recheck.current = setTimeout(() => setTick((n) => n + 1), RECHECK_MS);
          return;
        }
        const reason = !i
          ? 'revoked'
          : i.revoked
            ? 'revoked'
            : i.maxUses > 0 && i.uses >= i.maxUses
              ? 'usedUp'
              : expiresAt !== undefined && expiresAt <= Date.now()
                ? 'expired'
                : null;
        if (reason) setState({ kind: 'done', reason });
      },
      () => {},
    );
    return () => {
      live = false;
      clearTimeout(recheck.current);
    };
  }, [core, serverId, invite, tick]);
  useEffect(() => {
    if (invite?.expiresAt === undefined) return;
    const t = setTimeout(() => setTick((n) => n + 1), Math.min(Math.max(0, invite.expiresAt - Date.now()) + 50, MAX_TIMER));
    return () => clearTimeout(t);
  }, [invite]);
  useCoreEvent(
    'server.updated',
    (s) => {
      if (s.id === serverId) setTick((n) => n + 1);
    },
    [serverId],
  );

  const createButton = (id: 'readmit.create' | 'readmit.createAgain') => (
    <button type="button" className="secondary small" disabled={state.kind === 'busy'} onClick={() => void create()}>
      {state.kind === 'busy' && <span className="spinner" aria-hidden="true" />}
      <FormattedMessage id={id} values={{ name }} />
    </button>
  );

  return (
    <div className="personal-invite stack-tight">
      {(state.kind === 'idle' || state.kind === 'busy') && createButton('readmit.create')}
      {state.kind === 'failed' && (
        <>
          {createButton('readmit.create')}
          <p className="error small" role="alert">
            <FormattedMessage id="invite.failed" />
          </p>
        </>
      )}
      {invite && (
        <>
          <InviteBox link={invite.link} />
          <p className="muted small">
            <FormattedMessage
              id="readmit.hint"
              values={{ name, date: invite.expiresAt !== undefined ? intl.formatDate(invite.expiresAt, { dateStyle: 'medium', timeStyle: 'short' }) : '' }}
            />
          </p>
        </>
      )}
      {state.kind === 'done' && (
        <>
          <p className="muted small" role="status">
            <FormattedMessage id={`readmit.${state.reason}`} values={{ name }} />
          </p>
          {state.reason !== 'usedUp' && createButton('readmit.createAgain')}
        </>
      )}
    </div>
  );
}
