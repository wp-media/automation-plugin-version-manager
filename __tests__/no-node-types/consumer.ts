import type { BuildOptions, WarmOptions } from '../../index.js';

// Only type-checked, never run: `index.d.ts` must compile here, where the
// global `AbortSignal` does not exist (see tsconfig.json).

/** What a caller's own signal, of any origin, offers. */
declare const signal: {
  readonly aborted: boolean;
  addEventListener(type: 'abort', listener: () => void): void;
  removeEventListener(type: 'abort', listener: () => void): void;
};

/** Each option in use. */
export const build: BuildOptions = { project: 'p', gitRef: 'r', outputDir: '/o', timeoutMs: 1, stepTimeoutMs: null, signal, license: 'reseller' };
export const warm: WarmOptions = { project: 'p', gitRef: 'r', signal: null };

// @ts-expect-error — a signal says whether it aborted.
export const wrong: WarmOptions = { project: 'p', gitRef: 'r', signal: {} };

// @ts-expect-error — a warm delivers nothing that could carry a license.
export const licensed: WarmOptions = { project: 'p', gitRef: 'r', license: 'reseller' };
