// Relay health, the staff chip in the chat header (docs/ux/specs/relay-health.md §2).
// It shows what the core sends and opens nothing: no list, name or time anywhere.
// Staff only (owner, Q2): members see nothing, ever. The core returns null below
// admin; a value without a count renders nothing too.

import { useEffect, useId, useState, type KeyboardEvent } from 'react';
import { useIntl } from 'react-intl';
import type { Id } from '../../core/types';
import { cleanRelayHealth, relayHealthSource, type RelayHealth } from '../../core/relayHealth';

type HealthState = 'good' | 'fair' | 'low' | 'measuring';

/** §1: low isn't held back by measuring; measuring blocks only good (the core never sends both). */
export function healthState(h: RelayHealth): HealthState {
  if (h.colour === 'low') return 'low';
  return h.measuring ? 'measuring' : h.colour;
}

/** The core's value for this server, kept current by 'relayHealth.changed'; null is no chip. */
export function useRelayHealth(serverId: Id): RelayHealth | null {
  const [health, setHealth] = useState<RelayHealth | null>(null);
  useEffect(() => {
    const source = relayHealthSource();
    let live = true;
    setHealth(null);
    source.get(serverId).then(
      (v) => live && setHealth(cleanRelayHealth(v)),
      () => {},
    );
    const off = source.on((e) => {
      if (live && e.serverId === serverId) setHealth(cleanRelayHealth(e.health));
    });
    return () => {
      live = false;
      off();
    };
  }, [serverId]);
  return health;
}

/** Each state has its own shape, so it's never colour alone (WCAG 1.4.1). */
function HealthIcon({ state }: { state: HealthState }) {
  const common = { width: 16, height: 16, viewBox: '0 0 16 16', 'aria-hidden': true, focusable: false } as const;
  switch (state) {
    case 'good':
      return (
        <svg {...common} className="rh-icon">
          <circle cx="8" cy="8" r="7" fill="currentColor" />
          <path d="M4.6 8.2 7 10.5l4.4-4.6" fill="none" stroke="var(--bg-main)" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" />
        </svg>
      );
    case 'fair':
      return (
        <svg {...common} className="rh-icon">
          <path d="M8 1.5 15 14H1z" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinejoin="round" />
          <path d="M8 6v3.6" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" />
          <circle cx="8" cy="11.8" r="0.9" fill="currentColor" />
        </svg>
      );
    case 'low':
      return (
        <svg {...common} className="rh-icon">
          <path d="M5.2 1h5.6L15 5.2v5.6L10.8 15H5.2L1 10.8V5.2z" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinejoin="round" />
          <path d="m5.6 5.6 4.8 4.8m0-4.8-4.8 4.8" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" />
        </svg>
      );
    case 'measuring':
      return (
        <svg {...common} className="rh-icon">
          <circle cx="8" cy="8" r="6.2" fill="none" stroke="currentColor" strokeWidth="1.6" strokeDasharray="2.6 2.2" />
        </svg>
      );
  }
}

export function RelayHealthChip({ serverId }: { serverId: Id }) {
  const health = useRelayHealth(serverId);
  if (!health || health.countBucket === null) return null;
  return <StaffChip health={health as RelayHealth & { countBucket: NonNullable<RelayHealth['countBucket']> }} />;
}

function StaffChip({ health }: { health: RelayHealth & { countBucket: NonNullable<RelayHealth['countBucket']> } }) {
  const intl = useIntl();
  const tipId = useId();
  const [hover, setHover] = useState(false);
  const [focus, setFocus] = useState(false);
  const [dismissed, setDismissed] = useState(false);
  const state = healthState(health);
  const bucket = health.countBucket;
  const count = bucket === '6+' ? intl.formatMessage({ id: 'relayHealth.countMax' }) : intl.formatMessage({ id: 'relayHealth.count' }, { count: bucket });
  const word = intl.formatMessage({ id: `relayHealth.${state}` });
  const second = state === 'measuring' ? 'relayHealth.measuringHint' : state === 'low' ? 'relayHealth.lowHint' : null;
  const open = (hover || focus) && !dismissed;
  const onKeyDown = (e: KeyboardEvent) => {
    if (e.key === 'Escape' && open) {
      e.stopPropagation();
      setDismissed(true);
    }
  };
  return (
    // The tooltip stays while hovered (WCAG 1.4.13): it's inside the hover area.
    <span
      className="relay-health-wrap"
      onMouseEnter={() => {
        setHover(true);
        setDismissed(false);
      }}
      onMouseLeave={() => setHover(false)}
    >
      <span
        className={`relay-health rh-${state}`}
        role="img"
        tabIndex={0}
        aria-label={intl.formatMessage({ id: 'relayHealth.label' }, { count, state: word })}
        aria-describedby={tipId}
        onFocus={() => {
          setFocus(true);
          setDismissed(false);
        }}
        onBlur={() => setFocus(false)}
        onKeyDown={onKeyDown}
      >
        <HealthIcon state={state} />
        <span className="rh-wide">
          {count} · {word}
        </span>
        <span className="rh-narrow">
          <bdi dir="ltr">{String(bucket)}</bdi>
        </span>
      </span>
      <span role="tooltip" id={tipId} className="relay-health-tip" hidden={!open}>
        {intl.formatMessage({ id: 'relayHealth.hint' })}
        {second && (
          <>
            <br />
            {intl.formatMessage({ id: second })}
          </>
        )}
      </span>
    </span>
  );
}
