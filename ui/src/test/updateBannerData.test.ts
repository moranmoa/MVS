// 0.7.0, the required-update banner's data (docs/ux/specs/update-required.md
// §1, §2, §6): update.gate.downloadPercent from main, and the signed notes on
// update.ready. Both pass the sanitizer only in their exact shapes, and the
// notes are plain text.

import { describe, expect, it } from 'vitest';
import type { CoreEvents } from '../core/api';
import { MockCore } from '../core/mock';
import { guardCore } from '../core/sanitize';

function seen<E extends keyof CoreEvents>(event: E, payload: unknown): CoreEvents[E][] {
  const core = new MockCore({ demo: true, speed: 0, simulateActivity: false });
  const out: CoreEvents[E][] = [];
  guardCore(core).on(event, (p) => out.push(p));
  (core as unknown as { emit: (e: string, p: unknown) => void }).emit(event, payload);
  return out;
}

const GATE = { required: true, version: '0.7.0', active: true, phase: 'gated', endedCall: false };

describe('update.gate downloadPercent', () => {
  it('keeps the 25 % steps', () => {
    for (const p of [0, 25, 50, 75, 100]) {
      expect(seen('update.gate', { ...GATE, downloadPercent: p })[0].downloadPercent).toBe(p);
    }
  });

  it('anything else reads as not downloading (null)', () => {
    for (const p of [null, undefined, 10, -25, 125, 25.5, '50', true, {}]) {
      expect(seen('update.gate', { ...GATE, downloadPercent: p })[0].downloadPercent).toBeNull();
    }
  });
});

describe('update.ready notes', () => {
  it('passes plain text, null when missing or not a string', () => {
    expect(seen('update.ready', { version: '0.7.0', waitingForCall: false, notes: 'Fixes and a faster start' })).toEqual([
      { version: '0.7.0', waitingForCall: false, notes: 'Fixes and a faster start' },
    ]);
    for (const notes of [null, undefined, 42, { html: '<b>x</b>' }, ['a']]) {
      expect(seen('update.ready', { version: '0.7.0', waitingForCall: false, notes })[0].notes).toBeNull();
    }
  });

  it('markup stays text and long notes are clipped like update.installed', () => {
    const [ready] = seen('update.ready', { version: '0.7.0', waitingForCall: false, notes: '<img src=x onerror=alert(1)>' });
    // Text only: kept as characters, never parsed (the UI renders it as text).
    expect(typeof ready.notes).toBe('string');
    const long = seen('update.ready', { version: '0.7.0', waitingForCall: false, notes: 'x'.repeat(5000) })[0].notes ?? '';
    const installed = seen('update.installed', { version: '0.7.0', notes: 'x'.repeat(5000) })[0].notes ?? '';
    expect(long.length).toBeLessThan(5000);
    expect(long).toBe(installed);
  });
});
