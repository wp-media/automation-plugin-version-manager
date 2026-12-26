import { getEventListeners } from 'node:events';
import { describe, expect, it } from 'vitest';
import { Apvm, type BuildOptions, type JsBuildEvent, type WarmOptions } from '../index.js';
import { CLEAN_EXIT, exitOf, HANGING_GIT, runStrictNode, stopAll } from './processes.js';

// `signal`: cancelling `build()` and `warmCache()` with an AbortSignal,
// offline. Calls on the unknown project `nope` settle at once with `Project
// not found`, which shows that their work ran; the others hang until aborted.

/** A rejection as JS sees it. */
type CodedError = Error & { code?: string };

/** The rejection of `promise` (fails the test if it resolves). */
async function rejection(promise: Promise<unknown>): Promise<CodedError> {
  try {
    await promise;
  } catch (err) {
    return err as CodedError;
  }
  throw new Error('expected the promise to reject');
}

/** How many `abort` listeners `signal` has. */
const listeners = (signal: AbortSignal): number => getEventListeners(signal, 'abort').length;

/** Never written: no call here delivers anything. */
const OUT = '/tmp/apvm-abort-unused-output';

/** What every aborted call rejects with. */
const CANCELLED = { code: 'BuildCancelled', message: 'The build was cancelled' };

/** What a call on `nope` rejects with once its work ran. */
const NOT_FOUND = { code: 'InvalidArg', message: 'Project not found: nope' };

type Extra = Partial<BuildOptions & WarmOptions>;
type OnProgress = (err: Error | null, event: JsBuildEvent) => void;

/** Both methods, on the project `nope` unless `extra` names another. */
const methods: Array<[string, (apvm: Apvm, extra: Extra, onProgress?: OnProgress) => Promise<unknown>]> = [
  ['build()', (apvm, extra, p) => apvm.build({ project: 'nope', gitRef: 'pr:1', outputDir: OUT, ...extra }, p)],
  ['warmCache()', (apvm, extra, p) => apvm.warmCache({ project: 'nope', gitRef: 'pr:1', ...extra }, p)],
];

describe.each(methods)('signal of %s', (_name, call) => {
  it('already aborted: rejects without starting, and leaves no listener', async () => {
    const apvm = await Apvm.create({ cacheEnabled: false });
    const signal = AbortSignal.abort(new Error('the reason'));
    const events: JsBuildEvent[] = [];
    const err = await rejection(call(apvm, { signal }, (_err, event) => events.push(event)));
    expect(err).toBeInstanceOf(Error);
    expect(err).toMatchObject(CANCELLED);
    expect(listeners(signal)).toBe(0);
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(events).toStrictEqual([]);
  });

  it('one signal shared by many calls: one listener each, none left', async () => {
    const apvm = await Apvm.create({ cacheEnabled: false });
    const { signal } = new AbortController();
    const calls = Array.from({ length: 20 }, () => rejection(call(apvm, { signal })));
    expect(listeners(signal)).toBe(20);
    for (const err of await Promise.all(calls)) expect(err).toMatchObject(NOT_FOUND);
    expect(listeners(signal)).toBe(0);
  });

  it('an abort after the promise settled changes nothing', async () => {
    const apvm = await Apvm.create({ cacheEnabled: false });
    const controller = new AbortController();
    const promise = call(apvm, { signal: controller.signal });
    const err = await rejection(promise);
    controller.abort();
    expect(await rejection(promise)).toBe(err);
    expect(err).toMatchObject(NOT_FOUND);
    // Another call on the same instance is not affected either.
    expect(await rejection(call(apvm, {}))).toMatchObject(NOT_FOUND);
  });

  it('an abort after the work ended, but before the promise settled, still cancels', async () => {
    const apvm = await Apvm.create({ cacheEnabled: false });
    const controller = new AbortController();
    const promise = call(apvm, { signal: controller.signal });
    // Its work ends in well under a millisecond on another thread; its
    // outcome waits for this thread, which is kept busy meanwhile.
    const end = performance.now() + 300;
    while (performance.now() < end);
    controller.abort();
    expect(await rejection(promise)).toMatchObject(CANCELLED);
    expect(listeners(controller.signal)).toBe(0);
  });

  it("keeps the caller's own handlers", async () => {
    const apvm = await Apvm.create({ cacheEnabled: false });
    const controller = new AbortController();
    const { signal } = controller;
    const ran: string[] = [];
    signal.onabort = () => ran.push('onabort');
    signal.addEventListener('abort', () => ran.push('listener'));
    await rejection(call(apvm, { signal }));
    expect(listeners(signal)).toBe(2);
    const promise = rejection(call(apvm, { signal }));
    controller.abort();
    expect(await promise).toMatchObject(CANCELLED);
    expect(ran).toStrictEqual(['onabort', 'listener']);
  });

  it('null and undefined are absent', async () => {
    const apvm = await Apvm.create({ cacheEnabled: false });
    for (const signal of [null, undefined]) {
      expect(await rejection(call(apvm, { signal }))).toMatchObject(NOT_FOUND);
    }
  });

  it('is read last: a refused option adds no listener and reads nothing', async () => {
    const apvm = await Apvm.create({ cacheEnabled: false });
    const { signal } = new AbortController();
    const both = { approvedForkCommit: 'c', trustFork: true };
    const err = await rejection(call(apvm, { signal, ...both }));
    expect(err.message).toContain('cannot be combined');
    expect(listeners(signal)).toBe(0);
    const untouched = new Proxy(signal, {
      get: () => {
        throw new Error('was read');
      },
    });
    const refused = await rejection(call(apvm, { signal: untouched, timeoutMs: 0 }));
    expect(refused.message).toContain('`timeoutMs` must be');
  });

  it.each([
    ['an empty object', {}],
    ['an array', []],
    ['its controller', new AbortController()],
    ['an event target', new EventTarget()],
    ['`aborted` that is not a boolean', { aborted: 0, addEventListener() {}, removeEventListener() {} }],
    ['no removeEventListener', { aborted: false, addEventListener() {} }],
    ['no addEventListener', { aborted: false, removeEventListener() {} }],
  ])('rejects %s with InvalidArg', async (_label, signal) => {
    const apvm = await Apvm.create({ cacheEnabled: false });
    const err = await rejection(call(apvm, { signal: signal as never }));
    expect(err).toMatchObject({ code: 'InvalidArg', message: '`signal` must be an AbortSignal' });
  });

  it.each([5, 'abort', true, 1n, () => {}])('throws synchronously on %s, naming the option', async (signal) => {
    const apvm = await Apvm.create({ cacheEnabled: false });
    expect(() => call(apvm, { signal: signal as never })).toThrow(/signal/);
  });

  it.each(['aborted', 'addEventListener', 'removeEventListener'])(
    'rejects with InvalidArg when reading `%s` throws',
    async (name) => {
      const apvm = await Apvm.create({ cacheEnabled: false });
      const { signal } = new AbortController();
      Object.defineProperty(signal, name, {
        get: () => {
          throw new Error('boom');
        },
      });
      const err = await rejection(call(apvm, { signal }));
      expect(err).toMatchObject({
        code: 'InvalidArg',
        message: 'an argument threw while it was read: boom',
      });
      expect(listeners(signal)).toBe(0);
    },
  );

  it.each(['aborted', 'addEventListener', 'removeEventListener'])(
    'cancels when the signal aborts while `%s` is read',
    async (name) => {
      const apvm = await Apvm.create({ cacheEnabled: false });
      const controller = new AbortController();
      const { signal } = controller;
      const value = Reflect.get(signal, name) as unknown;
      let reads = 0;
      // Read as before the abort: the event is over before a listener is added.
      Object.defineProperty(signal, name, {
        configurable: true,
        get: () => {
          reads += 1;
          delete (signal as unknown as Record<string, unknown>)[name];
          controller.abort();
          return value;
        },
      });
      expect(await rejection(call(apvm, { signal }))).toMatchObject(CANCELLED);
      expect(reads).toBe(1);
      expect(listeners(signal)).toBe(0);
    },
  );

  it('leaves no listener when `aborted` throws once the listener is there', async () => {
    const apvm = await Apvm.create({ cacheEnabled: false });
    const { signal } = new AbortController();
    let reads = 0;
    Object.defineProperty(signal, 'aborted', {
      get: () => {
        reads += 1;
        if (reads > 1) throw new Error('boom');
        return false;
      },
    });
    const err = await rejection(call(apvm, { signal }));
    expect(err).toMatchObject({ code: 'InvalidArg', message: 'an argument threw while it was read: boom' });
    expect(reads).toBe(2);
    expect(listeners(signal)).toBe(0);
  });

  it('rejects with InvalidArg when addEventListener throws', async () => {
    const apvm = await Apvm.create({ cacheEnabled: false });
    const { signal } = new AbortController();
    signal.addEventListener = () => {
      throw new Error('boom');
    };
    const err = await rejection(call(apvm, { signal }));
    expect(err).toMatchObject({ code: 'InvalidArg', message: 'an argument threw while it was read: boom' });
  });

  it('takes any object that works as a signal', async () => {
    const apvm = await Apvm.create({ cacheEnabled: false });
    let abort: (() => void) | undefined;
    const signal = {
      aborted: false,
      addEventListener: (_type: string, listener: () => void) => {
        abort = listener;
      },
      removeEventListener: () => {
        // Too late to replace the outcome, too early to escape.
        throw new Error('boom');
      },
    };
    expect(await rejection(call(apvm, { signal: signal as never }))).toMatchObject(NOT_FOUND);
    const promise = rejection(call(apvm, { signal: signal as never }));
    abort?.();
    expect(await promise).toMatchObject(CANCELLED);
  });
});

// `no-node-types/` checks the types without `@types/node`.
it('types signal as any AbortSignal or null', async () => {
  const apvm = await Apvm.create({ cacheEnabled: false });
  const build = { project: 'nope', gitRef: 'pr:1', outputDir: OUT };
  const warm = { project: 'nope', gitRef: 'pr:1' };
  // Checked by `npm run typecheck`; at runtime the wrong ones reject, as above.
  const signals: Array<BuildOptions['signal'] & WarmOptions['signal']> = [new AbortController().signal, null, undefined];
  for (const signal of signals) {
    await rejection(apvm.build({ ...build, signal }));
    await rejection(apvm.warmCache({ ...warm, signal }));
  }
  // @ts-expect-error — a controller is not its signal.
  await rejection(apvm.build({ ...build, signal: new AbortController() }));
  // @ts-expect-error — nor for a warm.
  await rejection(apvm.warmCache({ ...warm, signal: new AbortController() }));
  // @ts-expect-error — an event target cannot say whether it aborted.
  await rejection(apvm.build({ ...build, signal: new EventTarget() }));
  // @ts-expect-error — a number is no signal.
  expect(() => apvm.warmCache({ ...warm, signal: 5 })).toThrow();
});

describe('signal and the process', () => {
  /** What `code` prints as JSON, run in a strict Node process that must end cleanly. */
  function printed(code: string): unknown {
    const child = runStrictNode(code);
    expect(exitOf(child)).toStrictEqual(CLEAN_EXIT);
    return JSON.parse(String(child.stdout));
  }

  it('leaves an unhandled rejection to the caller', () => {
    // Handlers of ours on the returned promise would hide it.
    const seen = printed(`
      const { Apvm } = require(ADDON);
      process.on('unhandledRejection', (err) => console.log(JSON.stringify(err.code)));
      Apvm.create({ cacheEnabled: false }).then((apvm) => {
        apvm.build({ project: 'nope', gitRef: 'pr:1', outputDir: '/x', signal: AbortSignal.abort() });
      });
    `);
    expect(seen).toBe('BuildCancelled');
  });

  it('leaves no exception pending when a listener cannot be removed', () => {
    const seen = printed(`
      const { Apvm } = require(ADDON);
      const signal = {
        aborted: false,
        addEventListener() {},
        removeEventListener() { throw new Error('boom'); },
      };
      Apvm.create({ cacheEnabled: false })
        .then((apvm) => apvm.build({ project: 'nope', gitRef: 'pr:1', outputDir: '/x', signal }))
        .catch((err) => setTimeout(() => console.log(JSON.stringify(err.message)), 50));
    `);
    expect(seen).toBe('Project not found: nope');
  });

  it('warns about no listener leak, and frees every signal it was given', () => {
    const seen = printed(`
      const { Apvm } = require(ADDON);
      const { setTimeout: sleep } = require('node:timers/promises');
      require('node:v8').setFlagsFromString('--expose-gc');
      const gc = require('node:vm').runInNewContext('gc');
      const warnings = [];
      process.on('warning', (warning) => warnings.push(warning.name));
      (async () => {
        const apvm = await Apvm.create({ cacheEnabled: false });
        const options = { project: 'nope', gitRef: 'pr:1', outputDir: '/x' };
        const shared = new AbortController();
        await Promise.allSettled(Array.from({ length: 50 }, () => apvm.build({ ...options, signal: shared.signal })));
        // Each its own signal, a third of them aborted.
        const refs = await (async () => {
          const controllers = Array.from({ length: 30 }, () => new AbortController());
          const calls = controllers.map(({ signal }) => apvm.build({ ...options, signal }));
          controllers.forEach((controller, index) => { if (index % 3 === 0) controller.abort(); });
          await Promise.allSettled(calls);
          return controllers.map(({ signal }) => new WeakRef(signal));
        })();
        let held = refs.length;
        for (let i = 0; i < 100 && held > 0; i += 1) {
          await sleep(20);
          gc();
          held = refs.filter((ref) => ref.deref()).length;
        }
        console.log(JSON.stringify({ held, warnings }));
      })();
    `);
    expect(seen).toStrictEqual({ held: 0, warnings: [] });
  });

  it('a signal that never aborts does not keep the process alive', () => {
    const seen = printed(`
      const { Apvm } = require(ADDON);
      globalThis.controller = new AbortController();
      Apvm.create({ cacheEnabled: false })
        .then((apvm) => apvm.warmCache({ project: 'nope', gitRef: 'pr:1', signal: controller.signal }))
        .catch((err) => console.log(JSON.stringify(err.message)));
    `);
    expect(seen).toBe('Project not found: nope');
  });
});

describe.skipIf(process.platform === 'win32')('aborting a build that runs', () => {
  /**
   * Child-script prelude: `HANGING_GIT`'s, an instance factory, `caught` (the
   * code, message, limit and step a promise rejects with), `count` (a
   * signal's listeners) and `left` (what is in the child's own temp dir).
   */
  const PRELUDE = `
    ${HANGING_GIT}
    const { getEventListeners } = require('node:events');
    const { Apvm } = require(ADDON);
    const temp = path.join(dir, 'tmp');
    fs.mkdirSync(temp);
    process.env.TMPDIR = temp;
    const { outputDir, ...warmOptions } = buildOptions;
    const create = () => Apvm.create({ cacheDir: path.join(dir, 'cache') });
    const caught = (promise) => promise.then(
      () => 'resolved',
      ({ code, message, timeoutMs, step }) => ({ code, message, timeoutMs, step }),
    );
    const count = (signal) => getEventListeners(signal, 'abort').length;
    const left = () => fs.readdirSync(temp);
    // Whether every process of \`trees\` stops soon; none survives the check.
    const allStop = async (trees) => {
      const pids = Object.assign({}, ...trees.map((tree, i) => ({ ['git' + i]: tree.git, ['helper' + i]: tree.helper })));
      const stopped = {};
      for (const name of Object.keys(pids)) stopped[name] = await stopsSoon(pids[name]);
      killSurvivors(pids, stopped);
      return Object.values(stopped).every(Boolean);
    };
  `;

  /** What the async `body` returns, run after `PRELUDE` in a strict child. */
  function result(body: string): unknown {
    const child = runStrictNode(`
      ${PRELUDE}
      (async () => {
        ${body}
      })().then((value) => { removeDir(); console.log(JSON.stringify(value)); }).catch(fail);
    `);
    expect(exitOf(child)).toStrictEqual(CLEAN_EXIT);
    return JSON.parse(String(child.stdout));
  }

  it('stops every call that shares the signal, and no other', () => {
    const seen = result(`
      const apvm = await create();
      const controller = new AbortController();
      const { signal } = controller;
      const calls = [];
      const trees = [];
      const start = async (promise) => {
        calls.push(caught(promise));
        trees.push(await readPids(trees.length));
      };
      await start(apvm.build({ ...buildOptions, signal }));
      await start(apvm.build({ ...buildOptions, signal }));
      await start(apvm.warmCache({ ...warmOptions, signal }));
      const listening = count(signal);
      const other = new AbortController();
      const bystander = caught(apvm.build({ ...buildOptions, signal: other.signal }));
      const bystanderTree = await readPids(3);
      const before = trees.every((tree) => running(tree.git) && running(tree.helper));
      controller.abort();
      const errors = await Promise.all(calls);
      const stopped = await allStop(trees);
      const otherRuns = running(bystanderTree.git) && running(bystanderTree.helper);
      other.abort();
      const last = await bystander;
      return {
        listening, before, errors, stopped, otherRuns, last,
        lastStopped: await allStop([bystanderTree]),
        listeners: [count(signal), count(other.signal)],
        left: left(),
        delivered: fs.existsSync(outputDir),
      };
    `);
    expect(seen).toStrictEqual({
      listening: 3,
      before: true,
      errors: [CANCELLED, CANCELLED, CANCELLED],
      stopped: true,
      otherRuns: true,
      last: CANCELLED,
      lastStopped: true,
      listeners: [0, 0],
      left: [],
      delivered: false,
    });
  });

  it('starts no process when already aborted', () => {
    const seen = result(`
      const apvm = await create();
      const errors = [
        await caught(apvm.build({ ...buildOptions, signal: AbortSignal.abort() })),
        await caught(apvm.warmCache({ ...warmOptions, signal: AbortSignal.abort() })),
      ];
      await sleep(300);
      return { errors, started: fs.existsSync(gitPidFile), left: left() };
    `);
    expect(seen).toStrictEqual({ errors: [CANCELLED, CANCELLED], started: false, left: [] });
  });

  it('tells an abort from a time limit, both ways', () => {
    const seen = result(`
      const apvm = await create();
      const controller = new AbortController();
      const timer = AbortSignal.timeout(500);
      const aborted = await caught(apvm.build({ ...buildOptions, signal: timer, timeoutMs: 15000 }));
      const limited = await caught(apvm.build({ ...buildOptions, signal: controller.signal, timeoutMs: 500 }));
      const listeners = [count(timer), count(controller.signal)];
      controller.abort();
      return { aborted, limited: { code: limited.code, timeoutMs: limited.timeoutMs }, listeners, left: left() };
    `);
    expect(seen).toStrictEqual({
      aborted: CANCELLED,
      limited: { code: 'BuildTimedOut', timeoutMs: 500 },
      listeners: [0, 0],
      left: [],
    });
  });

  it.each(['process.exit(0);', 'controller.abort(); process.exit(0);'])(
    'the process can exit while a signal is referenced: %s',
    async (ending) => {
      const child = runStrictNode(`
        ${PRELUDE}
        (async () => {
          const apvm = await create();
          const controller = globalThis.controller = new AbortController();
          apvm.build({ ...buildOptions, signal: controller.signal }).catch(() => {});
          const pids = await readPids();
          removeDir();
          // Synchronous: process.exit() can drop buffered console output.
          fs.writeSync(1, JSON.stringify(pids));
          ${ending}
        })().catch(fail);
      `);
      expect(exitOf(child)).toStrictEqual(CLEAN_EXIT);
      const pids = JSON.parse(String(child.stdout)) as { git: number; helper: number };
      expect(await stopAll(pids)).toStrictEqual({ git: true, helper: true });
    },
  );

  it.each(['await worker.terminate();', "worker.postMessage('end');"])(
    'a worker can end while its signal is referenced: %s',
    (ending) => {
      const seen = result(`
        const { Worker } = require('node:worker_threads');
        const rounds = [];
        for (let round = 0; round < 3; round += 1) {
          const worker = new Worker(\`
            const { parentPort, workerData } = require('node:worker_threads');
            const { Apvm } = require(workerData.addon);
            const controller = globalThis.controller = new AbortController();
            Apvm.create({ cacheEnabled: false }).then((apvm) => {
              apvm.build({ ...workerData.options, signal: controller.signal }).catch(() => {});
            });
            parentPort.once('message', () => process.exit(0));
          \`, { eval: true, workerData });
          const exited = new Promise((resolve) => worker.once('exit', resolve));
          const tree = await readPids(round);
          ${ending}
          await exited;
          rounds.push(await allStop([tree]));
        }
        // The main thread's instance goes on working.
        const apvm = await create();
        const last = await caught(apvm.build({ ...buildOptions, project: 'nope', signal: new AbortController().signal }));
        return { rounds, last: last.message };
      `);
      expect(seen).toStrictEqual({ rounds: [true, true, true], last: 'Project not found: nope' });
    },
  );

  describe('with real steps', () => {
    /**
     * Child-script prelude: a local Imagify repository whose build script,
     * instead of packaging, follows the file `mode`: `hang` records its PID in
     * `step.pid` and sleeps; anything else writes the zip. The tools the
     * project asks for are stubs.
     */
    const LOCAL_BUILD = `
      const bin = path.join(dir, 'bin');
      const repo = path.join(dir, 'imagify');
      const stepPid = path.join(dir, 'step.pid');
      const mode = path.join(dir, 'mode');
      const zip = path.join(outputDir, 'imagify-1.2.3.zip');
      fs.mkdirSync(bin);
      for (const tool of ['composer', 'npm', 'curl', 'rsync', 'zip']) {
        fs.writeFileSync(path.join(bin, tool), '#!/bin/sh\\necho 1.0.0\\n', { mode: 0o755 });
      }
      process.env.PATH = bin + path.delimiter + process.env.PATH;
      fs.mkdirSync(path.join(repo, 'bin'), { recursive: true });
      fs.writeFileSync(path.join(repo, 'imagify.php'), '<?php\\n/*\\n * Plugin Name: Imagify\\n * Version: 1.2.3\\n */\\n');
      fs.writeFileSync(path.join(repo, 'bin/build-zip.sh'), [
        'if [ "$(cat "' + mode + '")" = hang ]; then echo $$ >> "' + stepPid + '"; exec sleep 30; fi',
        'mkdir -p generatedpackages && echo zip > "generatedpackages/$1"',
      ].join('\\n') + '\\n');
      const git = (...args) => execFileSync('git', ['-C', repo, '-c', 'user.name=apvm', '-c', 'user.email=apvm@example.invalid',
        '-c', 'commit.gpgsign=false', '-c', 'core.hooksPath=', ...args]);
      git('init', '--quiet');
      git('add', '.');
      git('commit', '--quiet', '-m', 'init');
      const local = { project: 'imagify', gitRef: 'HEAD', outputDir, repoPath: repo, trustFork: true };
      const apvm = await create();
    `;

    it('an abort in a build step leaves nothing, and a retry builds', () => {
      const seen = result(`
        ${LOCAL_BUILD}
        fs.writeFileSync(mode, 'hang');
        const controller = new AbortController();
        const promise = caught(apvm.build({ ...local, signal: controller.signal }));
        const pid = await readPid(stepPid);
        controller.abort();
        const error = await promise;
        const leftovers = { temp: left(), zip: fs.existsSync(zip) };
        const stopped = { step: await stopsSoon(pid) };
        killSurvivors({ step: pid }, stopped);
        fs.writeFileSync(mode, 'build');
        const retry = new AbortController();
        const output = await apvm.build({ ...local, signal: retry.signal });
        return {
          error, leftovers, stopped,
          built: output.result.artifacts.map(({ path }) => path === zip && fs.existsSync(path)),
          listeners: [count(controller.signal), count(retry.signal)],
          temp: left(),
        };
      `);
      expect(seen).toStrictEqual({
        error: CANCELLED,
        leftovers: { temp: [], zip: false },
        stopped: { step: true },
        built: [true],
        listeners: [0, 0],
        temp: [],
      });
    });

    it('an abort after the delivery, but before the promise settled, still cancels', () => {
      const seen = result(`
        ${LOCAL_BUILD}
        fs.writeFileSync(mode, 'build');
        const controller = new AbortController();
        const promise = caught(apvm.build({ ...local, signal: controller.signal }));
        // Keep this thread busy, so the outcome cannot be handed over: until
        // the zip is there, then until the work must have ended.
        const pause = new Int32Array(new SharedArrayBuffer(4));
        for (let i = 0; i < 1000 && !fs.existsSync(zip); i += 1) Atomics.wait(pause, 0, 0, 10);
        const delivered = fs.existsSync(zip);
        Atomics.wait(pause, 0, 0, 1000);
        controller.abort();
        return { delivered, error: await promise, listeners: count(controller.signal), temp: left() };
      `);
      expect(seen).toStrictEqual({ delivered: true, error: CANCELLED, listeners: 0, temp: [] });
    });
  });
});
