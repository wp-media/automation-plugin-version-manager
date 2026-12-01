import { spawnSync } from 'node:child_process';
import { createRequire } from 'node:module';

// Helpers for suites that run the addon in a child Node process and check
// which processes it leaves behind. The `ps` checks are Unix only.

/**
 * Run `script` (CommonJS) in a fresh Node process under the strict Node-API
 * exception policy, so an exception the addon leaves pending in a callback
 * crashes the child instead of only printing a DEP0168 warning.
 *
 * spawnSync, not execFileSync: a crash then fails the assertion with the
 * child's exit status and stderr instead of a dump of the script. The
 * default 20 s cap stays under the 30 s test timeout, which cannot fire
 * while this blocks: a longer `timeoutMs` needs a longer test timeout.
 *
 * @param script - Script body; `ADDON` holds the path of the addon's `index.js`.
 * @param env - The child's environment (default: this process's).
 * @param timeoutMs - When the child is killed (SIGTERM).
 * @returns The finished child process.
 */
export function runStrictNode(
  script: string,
  env?: NodeJS.ProcessEnv,
  timeoutMs = 20_000,
): ReturnType<typeof spawnSync> {
  const addon = createRequire(import.meta.url).resolve('../index.js');
  return spawnSync(
    process.execPath,
    ['--force-node-api-uncaught-exceptions-policy=true', '-e', `const ADDON = ${JSON.stringify(addon)};\n${script}`],
    { encoding: 'utf8', timeout: timeoutMs, ...(env ? { env } : {}) },
  );
}

/** The parts of a finished child that say whether it ran cleanly. */
export function exitOf(child: ReturnType<typeof spawnSync>): {
  status: number | null;
  signal: string | null;
  stderr: unknown;
} {
  return { status: child.status, signal: child.signal, stderr: child.stderr };
}

/** What `exitOf` reports for a child that exited normally and printed no errors. */
export const CLEAN_EXIT = { status: 0, signal: null, stderr: '' };

/**
 * Child-script prelude: defines `fs`, `sleep`, `running` (listed by `ps`
 * and not a zombie), `stopsSoon` (stops within 5 s), `readPid` (the PID on
 * line `index` of a file, once written in full) and `killSurvivors`
 * (SIGKILL each process never seen stopping).
 */
export const PROCESS_PRELUDE = `
  const fs = require('node:fs');
  const { execFileSync } = require('node:child_process');
  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  // Running = listed by ps and not a zombie (a killed child of this process
  // stays a zombie until it is reaped).
  const running = (pid) => {
    try {
      const state = execFileSync('ps', ['-o', 'stat=', '-p', String(pid)], { encoding: 'utf8' }).trim();
      return state !== '' && !state.startsWith('Z');
    } catch {
      return false;
    }
  };
  const stopsSoon = async (pid) => {
    for (let i = 0; i < 250; i += 1) {
      if (!running(pid)) return true;
      await sleep(20);
    }
    return false;
  };
  const readPid = async (file, index = 0) => {
    for (let i = 0; i < 500; i += 1) {
      const text = fs.existsSync(file) ? fs.readFileSync(file, 'utf8') : '';
      const lines = text.split('\\n').slice(0, -1);
      if (lines.length > index) return Number(lines[index].trim());
      await sleep(20);
    }
    throw new Error('process #' + index + ' never started: ' + file);
  };
  // Leave nothing behind when a check failed: SIGKILL each process that was
  // never seen stopping (so is still ours). One that stopped is never
  // signalled — its PID may already belong to another process.
  const killSurvivors = (pids, stopped) => {
    for (const name of Object.keys(pids)) {
      if (!stopped[name]) {
        try { process.kill(pids[name], 'SIGKILL'); } catch {}
      }
    }
  };
`;

/**
 * Whether `pid` is still running, as `ps` sees it from this process.
 *
 * @param pid - The process.
 * @returns `true` when listed and not a zombie.
 */
export function running(pid: number): boolean {
  const ps = spawnSync('ps', ['-o', 'stat=', '-p', String(pid)], { encoding: 'utf8' });
  const state = String(ps.stdout).trim();
  return state !== '' && !state.startsWith('Z');
}

/**
 * Whether `pid` stops running within 5 s.
 *
 * @param pid - The process.
 * @returns `true` once it is gone.
 */
export async function stopsSoon(pid: number): Promise<boolean> {
  for (let i = 0; i < 250; i += 1) {
    if (!running(pid)) return true;
    await new Promise((resolve) => setTimeout(resolve, 20));
  }
  return false;
}

/**
 * Whether each of `pids` stops soon, SIGKILLing the ones that do not (so
 * a failed check leaves nothing behind). One that stopped is never
 * signalled: its PID may already belong to another process.
 *
 * @param pids - The processes, by name.
 * @returns Whether each stopped, by name.
 */
export async function stopAll<K extends string>(pids: Record<K, number>): Promise<Record<K, boolean>> {
  const stopped = {} as Record<K, boolean>;
  for (const name of Object.keys(pids) as K[]) {
    stopped[name] = await stopsSoon(pids[name]);
    if (!stopped[name]) {
      try {
        process.kill(pids[name], 'SIGKILL');
      } catch {
        // Gone meanwhile.
      }
    }
  }
  return stopped;
}
