// Relay health (docs/ux/specs/relay-health.md §1, §5): how many of this server's
// members can relay right now, as the core sends it. The UI never computes the
// state or the thresholds; it maps { countBucket, colour, measuring } to a chip.
//
// STUB: the CoreApi contract (relayHealth(serverId) + 'relayHealth.changed')
// comes from dev-identity. Until it lands, this module holds the types, the
// sanitizer and a local source (URL params in the demo, set() in tests). When
// the API lands, relayHealthSource() reads the core instead; the chip is unchanged.

import type { Id } from './types';

export type RelayCountBucket = 0 | 1 | 2 | 3 | 4 | 5 | '6+';
export type RelayHealthColour = 'good' | 'fair' | 'low';

export interface RelayHealth {
  /** Never null for staff; members get no value at all (owner, Q2). A null count renders nothing. */
  countBucket: RelayCountBucket | null;
  colour: RelayHealthColour;
  /** This computer's data covers under 24 h; never sent with 'good'. */
  measuring: boolean;
}

export interface RelayHealthChanged {
  serverId: Id;
  health: RelayHealth | null;
}

const BUCKETS: readonly RelayCountBucket[] = [0, 1, 2, 3, 4, 5, '6+'];
const COLOURS: readonly RelayHealthColour[] = ['good', 'fair', 'low'];

/**
 * The known fields only, each from its fixed set; anything else (a mistyped
 * value, or 'good' while measuring) is null, so no chip. Unknown fields are
 * ignored, never copied (as #650/#659), so a newer core can't hide the chip.
 */
export function cleanRelayHealth(h: unknown): RelayHealth | null {
  if (!h || typeof h !== 'object') return null;
  const { countBucket, colour, measuring } = h as Record<string, unknown>;
  const bucket = countBucket === null ? null : BUCKETS.find((b) => b === countBucket);
  const c = COLOURS.find((x) => x === colour);
  if (bucket === undefined || !c || typeof measuring !== 'boolean') return null;
  if (c === 'good' && measuring) return null;
  return { countBucket: bucket, colour: c, measuring };
}

export interface RelayHealthSource {
  get(serverId: Id): Promise<unknown>;
  on(handler: (e: { serverId: Id; health: unknown }) => void): () => void;
}

/**
 * The local stub. With no URL param it answers null (no chip), so nothing shows
 * in a real build. Demo: ?relayHealth=good|fair|low&relays=0..5|6+&measuring=1
 * (one value for every server).
 */
class StubSource implements RelayHealthSource {
  private values = new Map<Id | '*', unknown>();
  private handlers = new Set<(e: { serverId: Id; health: unknown }) => void>();

  private fromUrl(): unknown {
    if (typeof location === 'undefined') return null;
    const p = new URLSearchParams(location.search);
    const colour = p.get('relayHealth');
    if (!colour) return null;
    // "6+" arrives as "6 " when the + isn't encoded.
    const relays = Number.parseInt(p.get('relays') ?? '6', 10);
    return { countBucket: relays >= 6 ? '6+' : relays, colour, measuring: p.has('measuring') };
  }

  async get(serverId: Id): Promise<unknown> {
    if (this.values.has(serverId)) return this.values.get(serverId);
    if (this.values.has('*')) return this.values.get('*');
    return this.fromUrl();
  }

  on(handler: (e: { serverId: Id; health: unknown }) => void): () => void {
    this.handlers.add(handler);
    return () => this.handlers.delete(handler);
  }

  /** Tests: the value for one server ('*' for all) and its 'relayHealth.changed'. */
  set(serverId: Id | '*', health: unknown, emit = true): void {
    this.values.set(serverId, health);
    if (emit && serverId !== '*') for (const h of this.handlers) h({ serverId, health });
  }

  reset(): void {
    this.values.clear();
    this.handlers.clear();
  }
}

export const relayHealthStub = new StubSource();

export function relayHealthSource(): RelayHealthSource {
  return relayHealthStub;
}
