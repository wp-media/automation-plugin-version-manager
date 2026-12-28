import { existsSync, mkdtempSync, realpathSync } from 'node:fs';
import { once } from 'node:events';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { Apvm, ApvmCache, JsReleaseSelector } from '../index.js';
import type { ApvmConfig, BuildFromOptions, BuildOptions, JsBuildEvent, JsContainerError, JsContainerOrigin } from '../index.js';
import { removeBestEffort } from './cleanup.js';
import { hasStage, staged, started, TEST_TIMEOUT_MS } from './container-lab.js';
import { stopAll } from './processes.js';
import { FAKES, Lab, missingTool } from './sites-lab.js';

// `container`: builds in a container from Node.js, never with a real engine
// (setup.ts, barriers.test.ts). What is refused before anything is fetched is
// tested on every system. The rest runs on the stage of container-lab.ts. The
// rule for apvm in a container itself, and every error's reason: Rust tests
// (crates/napi/src/{container,error}.rs).
//
// No instance outside the stage may find a token, not even a fake one: without,
// a `backwpup` call ends at its private repository, before any network use.

/** A rejection as JS sees it. */
type Refusal = Error & Partial<Pick<JsContainerError, 'code' | 'reason' | 'engine'>>;

/** What `call` rejects with. */
async function refusal(call: Promise<unknown>): Promise<Refusal> {
  try {
    await call;
  } catch (err) {
    return err as Refusal;
  }
  throw new Error('expected the promise to reject');
}

/** Never written: no call that names it delivers anything. */
const OUT = join(tmpdir(), 'apvm-container-unused-output');

/** What a call that builds says of `containerEngine`. */
const ENGINE_OF_INSTANCE = '`containerEngine` is an option of the instance, not of one build';

describe('where a build runs', () => {
  it('takes the positional methods without their last argument, or with null, as before', async () => {
    const apvm = await Apvm.create({});
    const calls = [
      apvm.buildFromPr('backwpup', 1, OUT),
      apvm.buildFromBranch('backwpup', 'develop', OUT, undefined, undefined, undefined, null),
      apvm.buildFromTag('backwpup', 'v1.0', OUT, undefined, undefined, undefined, {}),
      apvm.buildFromCommit('backwpup', 'abc1234', OUT, undefined, undefined, () => {}),
    ];
    for (const { code, message } of await Promise.all(calls.map(refusal))) {
      expect(code).toBe('InvalidArg');
      expect(message).toMatch(/private/i);
    }
  });

  it('downloads a release as ever, whatever is the default', async () => {
    const apvm = await Apvm.create({ container: true });
    const calls = [
      apvm.downloadRelease('backwpup', '5.6.8', OUT),
      apvm.downloadReleaseBySelector('backwpup', JsReleaseSelector.LatestStable, OUT),
      apvm.build({ project: 'backwpup', gitRef: 'release:5.6.8', outputDir: OUT, container: true }),
    ];
    for (const { code, message } of await Promise.all(calls.map(refusal))) {
      // As far as it gets without a token, and farther than any container.
      expect(code).toBe('InvalidArg');
      expect(message).toMatch(/private/i);
    }
  });

  it('rejects an engine it does not know with InvalidArg, without repeating it', async () => {
    for (const create of [Apvm.create, Apvm.createWithTokenResolution]) {
      for (const containerEngine of ['nerdctl', 'Docker', '']) {
        const { code, message } = await refusal(create({ containerEngine } as never));
        expect([code, message]).toStrictEqual(['InvalidArg', "`containerEngine` must be 'docker' or 'podman'"]);
      }
    }
  });

  it('is in a config that opens the cache too, and means nothing there', () => {
    const config: ApvmConfig = { cacheDir: OUT, container: true, containerEngine: 'docker' };
    // APVM_CACHE_DIR of setup.ts wins over `cacheDir`.
    expect(ApvmCache.open(config).dir()).toBe(process.env.APVM_CACHE_DIR);
  });

  it('refuses anything but `container` as the last argument of a positional method', async () => {
    const apvm = await Apvm.create({});
    const calls = {
      buildFromPr: (options: never) => apvm.buildFromPr('backwpup', 1, OUT, undefined, undefined, undefined, options),
      buildFromBranch: (options: never) => apvm.buildFromBranch('backwpup', 'develop', OUT, undefined, undefined, undefined, options),
      buildFromTag: (options: never) => apvm.buildFromTag('backwpup', 'v1.0', OUT, undefined, undefined, undefined, options),
      buildFromCommit: (options: never) => apvm.buildFromCommit('backwpup', 'abc1234', OUT, undefined, undefined, undefined, options),
    };
    const { signal } = new AbortController();
    const more = '(expected container); only `build()` takes more, such as `signal` and `timeoutMs`';
    const wrongs: [unknown, string][] = [
      [true, 'options must be an object, got a boolean'],
      ['container', 'options must be an object, got a string'],
      [[], 'options must be an object, got an array'],
      [new Map([['container', true]]), 'options must be a plain object'],
      [Object.create({ container: true }), 'options must be a plain object'],
      [{ contaner: true }, `options: unknown option \`contaner\` ${more}`],
      [{ container: true, signal }, `options: unknown option \`signal\` ${more}`],
      [{ container: 'true' }, 'options: `container` must be a boolean, got a string'],
      [{ container: true, containerEngine: 'podman' }, ENGINE_OF_INSTANCE],
    ];
    for (const [method, call] of Object.entries(calls)) {
      for (const [wrong, message] of wrongs) {
        // Thrown before anything is asked, as `build()` throws for a wrong type.
        const code = 'InvalidArg';
        expect(() => call(wrong as never), `${method} ${message}`).toThrow(
          expect.objectContaining({ code, message: expect.stringContaining(message) }),
        );
      }
    }
    const thrown = new Error('mine');
    const throws = { get container() { throw thrown; } };
    expect(() => calls.buildFromPr(throws as never)).toThrow(thrown);
  });

  it('refuses an engine for one build, which is a choice of the instance', async () => {
    const containerEngine = 'podman' as never;
    const apvm = await Apvm.create({ container: true, containerEngine: 'docker' });
    const build = { project: 'backwpup', gitRef: 'pr:1', container: true };
    const calls = [
      apvm.build({ ...build, outputDir: OUT, containerEngine }),
      apvm.warmCache({ ...build, containerEngine }),
    ];
    for (const { code, message } of await Promise.all(calls.map(refusal))) {
      expect([code, message]).toStrictEqual(['InvalidArg', expect.stringContaining(ENGINE_OF_INSTANCE)]);
    }
    const install = { project: 'backwpup', gitRef: 'pr:1', variants: ['free'], containerEngine };
    const refused = await refusal(apvm.installBuild(apvm.sites(), { sites: ['nowhere'] }, install as never));
    expect([refused.code, refused.message]).toStrictEqual(['InvalidArg', expect.stringContaining('containerEngine')]);
    // Absent, as every option: refused later, for want of a token.
    const nothing = await refusal(apvm.build({ ...build, outputDir: OUT, containerEngine: null as never }));
    expect([nothing.code, nothing.message]).toStrictEqual(['InvalidArg', expect.stringMatching(/private/i)]);
  });

  it('throws for another type, as other options do', async () => {
    const apvm = await Apvm.create({});
    for (const wrong of ['true', 1, {}]) {
      const container = wrong as never;
      expect(() => apvm.build({ project: 'backwpup', gitRef: 'pr:1', outputDir: OUT, container })).toThrow();
      expect(() => apvm.warmCache({ project: 'backwpup', gitRef: 'pr:1', container })).toThrow();
      expect(() => apvm.buildFromPr('backwpup', 1, OUT, undefined, undefined, undefined, { container })).toThrow();
      const install = { project: 'backwpup', gitRef: 'pr:1', variants: ['free'], container };
      expect((await refusal(apvm.installBuild(apvm.sites(), { sites: ['nowhere'] }, install))).code).toBe('InvalidArg');
      expect(() => Apvm.create({ container })).toThrow();
    }
  });
});

it('is typed', () => {
  // Checked by `npm run typecheck`. Every reason, and no other: a new one is
  // added here, in container.rs and in the README.
  const reasons: Record<JsContainerError['reason'], JsContainerError['code']> = {
    insideContainer: 'ContainerUnavailable',
    noEngine: 'ContainerUnavailable',
    notRunning: 'ContainerUnavailable',
    noPermission: 'ContainerUnavailable',
    notDocker: 'ContainerUnavailable',
    tooOld: 'ContainerUnavailable',
    image: 'ContainerFailed',
    start: 'ContainerFailed',
    hostMounts: 'ContainerFailed',
    diskFull: 'ContainerFailed',
    died: 'ContainerFailed',
    phpUnknown: 'ContainerFailed',
    badResult: 'ContainerFailed',
    notSupported: 'ContainerFailed',
  };
  const configs: ApvmConfig[] = [{ container: true, containerEngine: 'podman' }, {}];
  // @ts-expect-error — no such engine.
  configs.push({ containerEngine: 'nerdctl' });
  const options: BuildFromOptions[] = [{}, { container: null }, { container: false }];
  // @ts-expect-error — not a boolean.
  options.push({ container: 'yes' });
  // @ts-expect-error — an option of the instance.
  const build: BuildOptions = { project: '', gitRef: '', outputDir: '', containerEngine: 'podman' };
  expect(build).toHaveProperty('containerEngine');
  const origins: JsContainerOrigin[] = [
    { php: null, engine: null },
    { php: '7.4', engine: 'docker' },
  ];
  const cost = (event: JsBuildEvent): number | undefined => event.image?.download;
  expect(cost({ type: 'container_image', image: { engine: 'docker', download: 1, peak: 2, kept: 1 } })).toBe(1);
  expect([Object.keys(reasons).length, configs.length, options.length, origins.length]).toStrictEqual([14, 3, 4, 2]);
});

describe.skipIf(!hasStage)('a build in a container (fake engine)', () => {
  let dir = '';

  beforeEach(() => {
    dir = realpathSync(mkdtempSync(join(tmpdir(), 'apvm-container-')));
  });

  afterEach(() => removeBestEffort(dir, 'container.test'));

  // Docker does not run: so a call that wants a container rejects, and one that
  // does not builds. Not here: `installBuild` (below, in the lab), and
  // `buildFromPr`, whose PR only GitHub knows. It fails the lints if it drops its
  // options (an unused argument), and refuses wrong ones as the others (above).
  it.each([
    ['build', `apvm.build({ ...rocket, container })`],
    ['warmCache', `apvm.warmCache({ project: 'wp-rocket', gitRef: 'branch:develop', container })`],
    ['buildFromBranch', `apvm.buildFromBranch('wp-rocket', 'develop', outputDir, '1.0', undefined, undefined, { container })`],
    ['buildFromTag', `apvm.buildFromTag('wp-rocket', 'v1.0', outputDir, '1.0', undefined, undefined, { container })`],
    ['buildFromCommit', `apvm.buildFromCommit('wp-rocket', commit, outputDir, '1.0', undefined, undefined, { container })`],
  ])('%s: its option decides, else the instance', (_method, call) => {
    const { printed } = staged(
      dir,
      `
      engine('docker').answer('ps', 'echo "Cannot connect to the Docker daemon" >&2; exit 1');
      git('tag', 'v1.0');
      const commit = String(git('rev-parse', 'HEAD')).trim();
      const call = (apvm, container) => ${call};
      const seen = [];
      for (const apvm of [await Apvm.create({}), await Apvm.create({ container: true })]) {
        for (const asked of [true, false, null, undefined]) {
          const ended = await caught(call(apvm, asked));
          seen.push(ended.reason ?? ended.message ?? ended);
        }
      }
      console.log(JSON.stringify({ seen, steps: steps() }));
    `,
    );
    const [no, yes] = ['resolved', 'notRunning'];
    // Once: the others come from the cache.
    expect(printed).toStrictEqual({ seen: [yes, no, no, no, yes, no, yes, yes], steps: ['system'] });
  }, TEST_TIMEOUT_MS);

  it('is a default of createWithTokenResolution() too, with a message for a caller of Node.js', () => {
    const { printed } = staged(
      dir,
      `
      engine('docker').answer('ps', 'echo "Cannot connect to the Docker daemon" >&2; exit 1');
      // A fake token: without one it would look for the machine's own.
      const apvm = await Apvm.createWithTokenResolution({ container: true, githubToken: 'not-a-token' });
      const { reason, message } = await caught(apvm.build(rocket));
      console.log(JSON.stringify({ reason, option: /--[a-z]/.test(message), steps: steps() }));
    `,
    );
    expect(printed).toStrictEqual({ reason: 'notRunning', option: false, steps: [] });
  }, TEST_TIMEOUT_MS);

  it('tells the image, is cached apart from the system, and leaves no container', () => {
    const { printed } = staged(
      dir,
      `
      const docker = engine('docker');
      const podman = engine('podman');
      const events = [];
      const build = async (apvm, options) => {
        const { container, fromCache, result } = await apvm.build({ ...rocket, ...options }, (err, event) => events.push(event));
        return [container, fromCache, result.version, fs.existsSync(at('out', 'wp-rocket-1.0.zip'))];
      };
      const apvm = await Apvm.create({});
      const first = await build(apvm, { container: true });
      const told = events.splice(0).filter(({ type, phase, step }) =>
        type === 'container_image' || type === 'warning' || step?.label === 'Making the container image' || phase === 'PrepareContainer');
      const idle = await gone(docker);

      // From the cache: no engine is asked, not even a broken one.
      const asked = docker.calls().length;
      fs.writeFileSync(path.join(docker.state, 'forbidden'), '');
      const cached = [
        await build(apvm, { container: true }),
        await build(await Apvm.create({ container: true }), {}),
      ];
      const branch = await apvm.buildFromBranch('wp-rocket', 'develop', outputDir, '1.0', undefined, undefined, { container: true });
      cached.push([branch.container, branch.fromCache]);
      const warm = await apvm.warmCache({ project: 'wp-rocket', gitRef: 'branch:develop', container: true });
      cached.push([warm.container, warm.fromCache]);
      const system = [await build(apvm, {}), await build(apvm, {}), await build(await Apvm.create({ container: true }), { container: false })];
      const askedAgain = docker.calls().length - asked;
      fs.rmSync(path.join(docker.state, 'forbidden'));

      events.length = 0;
      const again = await build(apvm, { container: true, noCache: true });
      const images = events.filter(({ type }) => type === 'container_image').length;
      const untouched = podman.calls().length;
      const chosen = await build(await Apvm.create({ containerEngine: 'podman' }), { container: true, noCache: true });
      console.log(JSON.stringify({
        first, told, idle, cached, system, askedAgain, again, images, untouched, chosen,
        steps: steps(), left: fs.readdirSync(at('tmp')), advice: JSON.stringify(events).includes('--container'),
      }));
    `,
    );
    const { told, ...rest } = printed;
    const built = { php: '7.4', engine: 'docker' };
    const unknown = { php: null, engine: null };
    expect(rest).toStrictEqual({
      first: [built, false, '1.0', true],
      idle: true,
      cached: [[unknown, true, '1.0', true], [unknown, true, '1.0', true], [unknown, true], [unknown, true]],
      system: [[null, false, '1.0', true], [null, true, '1.0', true], [null, true, '1.0', true]],
      askedAgain: 0,
      again: [built, false, '1.0', true],
      images: 0,
      untouched: 0,
      chosen: [{ php: '7.4', engine: 'podman' }, false, '1.0', true],
      steps: ['container', 'system', 'container', 'container'],
      left: [],
      advice: false,
    });
    const step = { label: 'Making the container image', command: 'docker, PHP 7.4' };
    expect(told).toStrictEqual([
      { type: 'phase_started', phase: 'PrepareContainer', message: 'Preparing the container (docker, PHP 7.4)' },
      { type: 'container_image', image: { engine: 'docker', download: 90e6, peak: 363e6, kept: 205e6 } },
      { type: 'step_started', step },
      { type: 'step_completed', step },
      { type: 'phase_completed', phase: 'PrepareContainer' },
    ]);
  }, TEST_TIMEOUT_MS);

  it('rejects with what is wrong with the engine, and never builds on the system instead', () => {
    const { printed } = staged(
      dir,
      `
      const docker = engine('docker');
      const podman = engine('podman');
      const cases = {
        notRunning: ['docker', 'ps', 'echo "Cannot connect to the Docker daemon" >&2; exit 1'],
        noPermission: ['docker', 'ps', 'echo "permission denied while trying to connect to the docker API at unix:///var/run/docker.sock" >&2; exit 1'],
        notDocker: ['docker', 'version', 'echo "apvm-server Podman Engine;Conmon;"'],
        tooOld: ['podman', '--version', 'echo "podman version 3.4.4"'],
        image: ['docker', 'pull', 'echo "toomanyrequests: You have reached your pull rate limit" >&2; exit 1'],
        start: ['docker', 'run', 'case "$*" in *keeper*) echo "no such runtime" >&2; exit 1 ;; *) hold up ;; esac'],
      };
      const seen = {};
      for (const [name, [containerEngine, call, script]] of Object.entries(cases)) {
        const fake = containerEngine === 'docker' ? docker : podman;
        const usual = path.join(fake.state, 'answers', call);
        const before = fs.existsSync(usual) ? fs.readFileSync(usual) : null;
        fake.answer(call, script);
        const apvm = await Apvm.create({ container: true, containerEngine });
        const { code, reason, engine } = await caught(apvm.build(rocket));
        seen[name] = [code, reason, engine];
        if (before) fs.writeFileSync(usual, before); else fs.rmSync(usual);
      }
      console.log(JSON.stringify({ seen, steps: steps(), delivered: fs.existsSync(outputDir), left: fs.readdirSync(at('tmp')) }));
    `,
    );
    expect(printed).toStrictEqual({
      seen: {
        notRunning: ['ContainerUnavailable', 'notRunning', 'docker'],
        noPermission: ['ContainerUnavailable', 'noPermission', 'docker'],
        notDocker: ['ContainerUnavailable', 'notDocker', 'docker'],
        tooOld: ['ContainerUnavailable', 'tooOld', 'podman'],
        image: ['ContainerFailed', 'image', 'docker'],
        start: ['ContainerFailed', 'start', 'docker'],
      },
      steps: [],
      delivered: false,
      left: [],
    });
  }, TEST_TIMEOUT_MS);

  it('refuses code of others as a build on the system does, and builds it once approved', () => {
    const { printed } = staged(
      dir,
      `
      const docker = engine('docker');
      const podman = engine('podman');
      const apvm = await Apvm.create({ container: true });
      const local = { ...rocket, repoPath: at('repo') };
      const refused = await apvm.build(local).catch(({ code, reason, commit, message }) => ({ code, reason, commit, message }));
      const asked = docker.calls().length;
      const { container } = await apvm.build({ ...local, approvedForkCommit: refused.commit });

      // An approval does not let it in beside something of this machine.
      fs.appendFileSync(path.join(podman.state, 'mounts'), '900 800 0:50 / /home/qa/secrets rw - ext4 /dev/sda1 rw\\n');
      const other = await Apvm.create({ container: true, containerEngine: 'podman' });
      const beside = await caught(other.build({ ...local, trustFork: true }));
      console.log(JSON.stringify({ refused, asked, container, beside, steps: steps(), gone: await gone(podman) }));
    `,
    );
    const { refused, beside, ...rest } = printed as { refused: Refusal; beside: Refusal };
    expect(refused).toMatchObject({ code: 'LocalRepoNotTrusted', reason: 'noOrigin' });
    expect(refused.message).toContain('in a container, where they cannot read your files, keys or token but reach the internet');
    expect(refused.message).toContain('retry `build()` with `approvedForkCommit`');
    expect(beside).toMatchObject({ code: 'ContainerFailed', reason: 'hostMounts', engine: 'podman' });
    expect(rest).toStrictEqual({ asked: 0, container: { php: '7.4', engine: 'docker' }, steps: ['container'], gone: true });
  }, TEST_TIMEOUT_MS);

  it('ends the container at an abort, at a time limit, and with a failed step', () => {
    const { printed } = staged(
      dir,
      `
      const docker = engine('docker');
      const apvm = await Apvm.create({ container: true, cacheEnabled: false });
      stall();
      const controller = new AbortController();
      const promise = caught(apvm.build({ ...rocket, signal: controller.signal }));
      await stalled();
      const [container] = docker.containers();
      const ran = running(container);
      controller.abort();
      const aborted = await promise;
      const afterAbort = await gone(docker);

      const limited = await caught(apvm.build({ ...rocket, stepTimeoutMs: 4000 }));
      const afterLimit = await gone(docker);
      fs.rmSync(at('stall'));

      tool('composer', 'echo "no such package" >&2; exit 2');
      const failed = await caught(apvm.build(rocket));
      console.log(JSON.stringify({
        ran, aborted: aborted.code, afterAbort, limited: limited.code, afterLimit,
        failed: [failed.code, failed.message.includes('no such package')], afterFailure: await gone(docker),
        containers: docker.containers().length, left: fs.readdirSync(at('tmp')), delivered: fs.existsSync(outputDir),
      }));
    `,
    );
    expect(printed).toStrictEqual({
      ran: true,
      aborted: 'BuildCancelled',
      afterAbort: true,
      limited: 'BuildTimedOut',
      afterLimit: true,
      failed: ['GenericFailure', true],
      afterFailure: true,
      containers: 3,
      left: [],
      delivered: false,
    });
  }, TEST_TIMEOUT_MS);

  it('goes on without its instance, and still ends the container', () => {
    const { printed } = staged(
      dir,
      `
      const docker = engine('docker');
      require('node:v8').setFlagsFromString('--expose-gc');
      const gc = require('node:vm').runInNewContext('gc');
      stall();
      let instance;
      const promise = await (async () => {
        const apvm = await Apvm.create({ container: true, cacheEnabled: false });
        instance = new WeakRef(apvm);
        return [apvm.build(rocket)];
      })();
      await stalled();
      for (let i = 0; i < 100 && instance.deref(); i += 1) { await sleep(20); gc(); }
      const collected = instance.deref() === undefined;
      fs.rmSync(at('stall'));
      const { container } = await promise[0];
      console.log(JSON.stringify({ collected, container, gone: await gone(docker), letGo: docker.letGo() }));
    `,
    );
    expect(printed).toStrictEqual({ collected: true, container: { php: '7.4', engine: 'docker' }, gone: true, letGo: true });
  }, TEST_TIMEOUT_MS);

  /** The longest that the end of a process may take on a busy machine. */
  const PROMPT_MS = 5000;

  it('process.exit() while a step runs is prompt, and leaves no container and no step', async () => {
    const { printed, lingeredMs } = staged(
      dir,
      `
      const docker = engine('docker');
      stall();
      const apvm = await Apvm.create({ container: true });
      apvm.build(rocket).catch(() => {});
      const step = await stalled();
      fs.writeSync(1, JSON.stringify({ container: docker.containers()[0], step }));
      ending();
      process.exit(0);
    `,
    );
    expect(lingeredMs).toBeLessThan(PROMPT_MS);
    expect(await stopAll(printed as Record<string, number>)).toStrictEqual({ container: true, step: true });
  }, TEST_TIMEOUT_MS);

  // An engine that needs long to start a container: its program is not killed,
  // which could leave the container behind, and nobody waits for it either.
  it.each([
    ['process.exit()', 'ending(); process.exit(0);'],
    ['an abort, then the end of the script', 'controller.abort(); await promise;'],
  ])('a container that is starting is given up by %s: the process ends promptly, the container by itself', async (_by, end) => {
    const { printed, lingeredMs } = staged(
      dir,
      `
      const docker = engine('docker');
      fs.writeFileSync(path.join(docker.state, 'starts'), '10');
      const apvm = await Apvm.create({ container: true });
      const controller = new AbortController();
      const promise = apvm.build({ ...rocket, signal: controller.signal }).catch(() => {});
      await until(() => docker.builds()[0]?.pid > 0);
      const { pid: container, folder } = docker.builds()[0];
      fs.writeSync(1, JSON.stringify({ container, folder }));
      ${end}
    `,
    );
    expect(lingeredMs).toBeLessThan(PROMPT_MS);
    const { container, folder } = printed as { container: number; folder: string };
    // Not killed: it starts, sees the end of its stdin, and is gone.
    await expect.poll(() => existsSync(join(folder, 'ended')), { timeout: 30_000 }).toBe(true);
    expect(await stopAll({ container })).toStrictEqual({ container: true });
  }, TEST_TIMEOUT_MS);

  it.each(['SIGINT', 'SIGTERM', 'SIGKILL'] as const)('a process ended by %s leaves no container', async (signal) => {
    const child = started(
      dir,
      `
      const docker = engine('docker');
      stall();
      const apvm = await Apvm.create({ container: true });
      apvm.build(rocket).catch(() => {});
      await stalled();
      fs.writeSync(1, JSON.stringify({ container: docker.containers()[0] }));
    `,
    );
    const [printed] = (await once(child.stdout!, 'data')) as [Buffer];
    const exited = once(child, 'exit');
    child.kill(signal);
    expect(await exited).toStrictEqual([null, signal]);
    const stopped = await stopAll(JSON.parse(String(printed)) as Record<string, number>);
    // The fake's step is a process of this machine, which no engine ends.
    await removeBestEffort(join(dir, 'stall'), 'container.test');
    expect(stopped).toStrictEqual({ container: true });
  }, TEST_TIMEOUT_MS);

  it('a worker that ends takes its container along, and no other', () => {
    const { printed } = staged(
      dir,
      `
      const docker = engine('docker');
      const { Worker } = require('node:worker_threads');
      stall();
      const apvm = await Apvm.create({ container: true, cacheEnabled: false });
      const mine = apvm.build(rocket);
      await stalled();
      const worker = new Worker(\`
        const { workerData } = require('node:worker_threads');
        const { Apvm } = require(workerData.addon);
        Apvm.create({ container: true, cacheEnabled: false }).then((apvm) => apvm.build(workerData.options)).catch(() => {});
      \`, { eval: true, workerData: { addon: ADDON, options: { ...rocket, outputDir: at('worker') } } });
      await until(() => steps().length === 2);
      const [first, second] = docker.containers();
      const before = [running(first), running(second)];
      await worker.terminate();
      const after = [await stopsSoon(second), running(first)];
      fs.rmSync(at('stall'));
      const { container } = await mine;
      console.log(JSON.stringify({ before, after, container }));
    `,
    );
    expect(printed).toStrictEqual({ before: [true, true], after: [true, true], container: { php: '7.4', engine: 'docker' } });
  }, TEST_TIMEOUT_MS);

  describe.skipIf(missingTool !== undefined)('installBuild (lab)', () => {
    let lab: Lab;

    beforeEach(async () => {
      lab = await Lab.create('apvm-napi-container-');
    });

    afterEach(() => removeBestEffort(lab.base, 'container.test lab'));

    it('installs a package built in a container; without an engine no site changes', async () => {
      await lab.lifecycleSite('shop', '');
      const inventory = await lab.inventory([lab.site('shop', 'shop')], 'inventory.json', undefined, [], []);
      const where = { inventory, controlDir: lab.path('mux') };
      const { printed } = staged(
        dir,
        `
        const { inventory, controlDir } = ${JSON.stringify(where)};
        const docker = engine('docker');
        const apvm = await Apvm.create({ container: true });
        const manager = apvm.sites({ inventory, controlDir, logDir: at('logs') });
        const options = { project: 'wp-rocket', gitRef: 'branch:develop', version: '1.0' };
        const install = (more) => apvm.installBuild(manager, { sites: ['shop'] }, { ...options, ...more });
        const plan = await install({ dryRun: true });
        // How the run log's line about the build ends
        const logged = ({ log }) => fs.readFileSync(log, 'utf8').split('\\n')
          .find((line) => line.includes(' build: ')).endsWith(' no-cache no container yes');
        const asked = docker.calls().length;
        docker.answer('ps', 'echo "Cannot connect" >&2; exit 1');
        const refused = await install({}).catch(({ code, reason, engine, log }) =>
          ({ code, reason, engine, log: fs.readFileSync(log, 'utf8').includes('failed: container_unavailable: docker is installed but does not answer') }));
        // Asked of an instance whose default is the system.
        const asking = await Apvm.create({});
        const byOption = await caught(asking.installBuild(manager, { sites: ['shop'] }, { ...options, container: true }));
        docker.answer('ps', ':');
        const { report, build } = await install({});
        const again = await install({ container: false, ifInstalled: 'replace' });
        console.log(JSON.stringify({
          plan: plan.dryRun, asked, refused, byOption: byOption.reason, ok: report.ok, container: build.container,
          logged: [plan, report, again.report].map(logged),
          again: [again.report.ok, again.build.container], gone: await gone(docker), steps: steps(),
        }));
      `,
      );
      expect(printed).toStrictEqual({
        plan: true,
        asked: 0,
        refused: { code: 'ContainerUnavailable', reason: 'notRunning', engine: 'docker', log: true },
        byOption: 'notRunning',
        ok: true,
        container: { php: '7.4', engine: 'docker' },
        logged: [true, true, false],
        again: [true, null],
        gone: true,
        steps: ['container', 'system'],
      });
    }, TEST_TIMEOUT_MS);
  });
});
