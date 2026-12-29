import { existsSync, mkdtempSync, realpathSync } from 'node:fs';
import { once } from 'node:events';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { Apvm, ApvmCache, JsReleaseSelector } from '../index.js';
import type {
  ApvmConfig,
  BuildFromOptions,
  BuildOptions,
  CleanContainersOptions,
  JsBuildEvent,
  JsContainerCleanReport,
  JsContainerError,
  JsContainerImage,
  JsContainerKept,
  JsContainerOrigin,
  JsContainerProblem,
  JsContainerStatus,
} from '../index.js';
import { removeBestEffort } from './cleanup.js';
import { hasStage, staged, started, TEST_TIMEOUT_MS } from './container-lab.js';
import { stopAll } from './processes.js';
import { FAKES, Lab, missingTool } from './sites-lab.js';

// `container`: builds in a container from Node.js, never with a real engine
// (setup.ts, barriers.test.ts). What is refused before anything is fetched is
// tested on every system. The rest runs on the stage of container-lab.ts. The
// rule for apvm in a container itself, and every error's reason: Rust tests
// (crates/napi/src/{container,container_upkeep,error}.rs).
//
// `containerStatus()` and `cleanContainers()`, further down, have an engine with
// images; what is apvm's there and what may go is tested in crates/container.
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
    const defaults = Object.assign(Object.create(null) as object, { container: true });
    class FromNull extends (null as unknown as ObjectConstructor) {}
    const more = '(expected container); only `build()` takes more, such as `signal` and `timeoutMs`';
    const wrongs: [unknown, string][] = [
      [true, 'options must be an object, got a boolean'],
      ['container', 'options must be an object, got a string'],
      [[], 'options must be an object, got an array'],
      [new Map([['container', true]]), 'options must be a plain object'],
      [Object.create({ container: true }), 'options must be a plain object'],
      [Object.create(defaults), 'options must be a plain object'],
      [Object.create(FromNull.prototype), 'options must be a plain object'],
      [Object.defineProperty({}, 'contaner', { value: true }), `options: unknown option \`contaner\` ${more}`],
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

  it('reads its last argument as before when somebody adds to Object.prototype', async () => {
    const apvm = await Apvm.create({});
    const proto = Object.prototype as Record<string, unknown>;
    const errors: Promise<Refusal>[] = [];
    // Of another type, so that one that were read would throw.
    proto.container = 'polluted';
    try {
      const hidden = Object.defineProperty({}, 'container', { value: false });
      for (const options of [{}, { container: false }, hidden, Object.create(null) as object]) {
        errors.push(refusal(apvm.buildFromPr('backwpup', 1, OUT, undefined, undefined, undefined, options)));
      }
    } finally {
      delete proto.container;
    }
    for (const { code, message } of await Promise.all(errors)) {
      expect(code).toBe('InvalidArg');
      expect(message).toMatch(/private/i);
    }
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
    cutOff: 'ContainerFailed',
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
  expect([Object.keys(reasons).length, configs.length, options.length, origins.length]).toStrictEqual([15, 3, 4, 2]);
});

describe('the options of cleanContainers()', () => {
  // Rejected before any engine is asked: below, with one that would tell.
  const thrown = new Error('mine');
  const defaults = Object.assign(Object.create(null) as object, { dryRun: true });
  class FromNull extends (null as unknown as ObjectConstructor) {
    get dryRun(): boolean { return true; }
  }
  const wrongs: [string, unknown, string][] = [
    ['a boolean', true, 'must be an object, got a boolean'],
    ['a string', 'dryRun', 'must be an object, got a string'],
    ['an array', [], 'must be an object, got an array'],
    ['a map', new Map([['dryRun', true]]), 'must be a plain object'],
    ['inherited options', Object.create({ dryRun: true }), 'must be a plain object'],
    ['what inherits options that inherit nothing', Object.create(defaults), 'must be a plain object'],
    ['an instance of a class without a parent', Object.create(FromNull.prototype), 'must be a plain object'],
    ['a misspelled key that is not enumerable', Object.defineProperty({}, 'dryrun', { value: true }), ': unknown option `dryrun` (expected dryRun)'],
    ['another case', { dryrun: true }, ': unknown option `dryrun` (expected dryRun)'],
    ['one key too many', { dryRun: true, force: true }, ': unknown option `force` (expected dryRun)'],
    ['an engine', { dryRun: true, containerEngine: 'podman' }, ': unknown option `containerEngine` (expected dryRun)'],
    ['no boolean', { dryRun: 'true' }, ': `dryRun` must be a boolean, got a string'],
    ['undefined', { dryRun: undefined }, ': `dryRun` is undefined or null; omit the key instead'],
    ['null', { dryRun: null }, ': `dryRun` is undefined or null; omit the key instead'],
  ];

  it.each(wrongs)('%s is refused', async (_what, options, message) => {
    const apvm = await Apvm.create({});
    const refused = await refusal(apvm.cleanContainers(options as never));
    expect([refused.code, refused.message]).toStrictEqual(['InvalidArg', expect.stringContaining(message)]);
    expect(refused.message).toMatch(/^cleanContainers\(\) options/);
  });

  it('a getter that throws is refused too', async () => {
    const apvm = await Apvm.create({});
    const refused = await refusal(apvm.cleanContainers({ get dryRun(): boolean { throw thrown; } }));
    expect([refused.code, refused.message]).toStrictEqual(['InvalidArg', expect.stringContaining('mine')]);
  });
});

it('the upkeep is typed', () => {
  // Checked by `npm run typecheck`: every word, and no other.
  const problems: Record<JsContainerProblem['reason'], 1> = {
    insideContainer: 1, noEngine: 1, notRunning: 1, noPermission: 1, notDocker: 1, tooOld: 1,
  };
  const kinds: Record<JsContainerImage['kind'], 1> = { base: 1, php: 1, nameless: 1, download: 1 };
  const reasons: Record<JsContainerKept['reason'], 1> = {
    running: 1, starting: 1, in_use: 1, needed: 1, making: 1, young: 1, refused: 1,
  };
  const things: Record<JsContainerKept['kind'], 1> = { image: 1, container: 1, volume: 1 };
  const options: CleanContainersOptions[] = [{}, { dryRun: true }];
  // @ts-expect-error — no such option.
  options.push({ dryrun: true });
  const status: JsContainerStatus = {
    inside: false, engine: null, context: null, address: null, remote: null, otherEngine: null, otherProblem: null, problem: null,
    images: [], leftoverContainers: 0, leftoverVolumes: 0, bytes: 0,
  };
  // @ts-expect-error — a clean-up without an engine rejects.
  const engine: JsContainerCleanReport['engine'] = null;
  const calls = (apvm: Apvm): [Promise<JsContainerStatus>, Promise<JsContainerCleanReport>, Promise<JsContainerCleanReport>] =>
    [apvm.containerStatus(), apvm.cleanContainers(), apvm.cleanContainers({ dryRun: true })];
  expect([calls.length, engine, status.engine, options.length]).toStrictEqual([1, null, null, 3]);
  expect([problems, kinds, reasons, things].map((words) => Object.keys(words).length)).toStrictEqual([6, 4, 7, 3]);
});

describe.skipIf(!hasStage)('what apvm keeps in an engine (fake engine)', () => {
  let dir = '';

  beforeEach(() => {
    dir = realpathSync(mkdtempSync(join(tmpdir(), 'apvm-upkeep-')));
  });

  afterEach(() => removeBestEffort(dir, 'container.test'));

  /**
   * Child-script prelude: `docker` has this apvm's `base` and `php`, those of
   * another version (`oldBase`, `oldPhp`), a `download`, two leftover containers
   * and a volume, and an image and a container of the user's; `podman` has
   * nothing. `fill(...rows)` puts it all there, with these containers besides;
   * `names` (what `docker` has left) and `removed` (whether it was told to
   * remove anything).
   */
  const HOUSE = `
    const docker = engine('docker');
    const podman = engine('podman');
    podman.store([]);
    // A build tells how this apvm names its images.
    await (await Apvm.create({ container: true, containerEngine: 'docker' })).build(rocket);
    const [base, php] = docker.stored('images');
    const download = docker.calls().find((args) => args[0] === 'pull' && args.at(-1).includes('/php@')).at(-1);
    const [oldBase, oldPhp] = ['base', 'php8.4'].map((tag) => 'localhost/apvm-build:0123456789ab-' + tag);
    const volume = '0a1b2c3d'.repeat(8); // As Docker names them
    const image = (name, id, bytes, layers) => [name, 'yes', 3600, 'sha256:' + id, bytes, layers, name].join('|');
    const fill = (...containers) => docker.store([
      image(oldBase, 'b1', 165e6, 'p,q'),
      image(oldPhp, 'b2', 219e6, 'p,q,r'),
      image(base, 'c1', 168e6, 'x,y'),
      image(php, 'c2', 205e6, 'x,y,z'),
      download + '|no|30|sha256:e1|96000000|e|',
      'nginx:1|no|99999|sha256:d0|70000000|n|nginx:1',
    ], [
      '0a0a0a0a0a0a|apvm-build-1-01234567|yes|exited|2 minutes ago|sha256:0f',
      '0b0b0b0b0b0b|apvm-image-2-89abcdef|yes|created|3 hours ago|sha256:0f',
      '0d0d0d0d0d0d|web|no|running|2 days ago|sha256:d0',
      ...containers,
    ], [volume + ' 5']);
    const names = () => ['images', 'containers', 'volumes'].map((kind) =>
      docker.stored(kind).map((row) => row.split(/[| ]/)[kind === 'containers' ? 1 : 0]));
    const removed = () => docker.calls().filter((args) => args[0] === 'rm' || args[1] === 'rm').length;
    fill();
    const known = { base, php, download, oldBase, oldPhp, volume };
  `;

  it('is told, stays at a dry run and is removed by a clean-up, and nothing else is', () => {
    const { printed } = staged(
      dir,
      `
      ${HOUSE}
      const before = [names(), removed()];
      const apvm = await Apvm.create({});
      const status = await apvm.containerStatus();
      // What removes nothing: options that are refused, before anything is asked
      const asked = docker.calls().length;
      const refused = [];
      for (const options of [{ dryrun: true }, { dryRun: undefined }, { dryRun: 'yes' }, true]) {
        refused.push((await caught(apvm.cleanContainers(options))).code);
      }
      const askedForThose = docker.calls().length - asked;
      const dry = await apvm.cleanContainers({ dryRun: true });
      const untouched = JSON.stringify([names(), removed()]) === JSON.stringify(before);
      const cleaned = await apvm.cleanContainers();
      const left = names();
      const again = [await apvm.cleanContainers({}), await apvm.cleanContainers({ dryRun: false })];
      const empty = await apvm.containerStatus();
      console.log(JSON.stringify({ known, status, refused, askedForThose, dry, untouched, cleaned, left, again, empty }));
    `,
    );
    const { known, ...rest } = printed as { known: Record<string, string> };
    const created = '2026-12-27T10:20:30.5Z';
    const image = (tag: string, kind: string, more: Partial<JsContainerImage>) =>
      ({ tag, kind, php: null, created, current: true, shared: false, ...more });
    const images = [
      image(known.base, 'base', { bytes: 168e6 }),
      image(known.php, 'php', { php: '7.4', bytes: 37e6 }),
      image(known.oldBase, 'base', { bytes: 165e6, current: false }),
      image(known.oldPhp, 'php', { php: '8.4', bytes: 54e6, current: false }),
      image(known.download, 'download', { bytes: 96e6 }),
    ];
    const engine = { engine: 'docker', context: null, address: 'unix:///var/run/docker.sock', remote: false, otherEngine: 'podman', otherProblem: null };
    const report = {
      dryRun: false,
      ...engine,
      imagesRemoved: images,
      containersRemoved: ['apvm-build-1-01234567', 'apvm-image-2-89abcdef'],
      volumesRemoved: [known.volume],
      bytesFreed: 520e6,
      kept: [],
    };
    const nothing = { ...report, imagesRemoved: [], containersRemoved: [], volumesRemoved: [], bytesFreed: 0 };
    const status = { inside: false, ...engine, problem: null, images, leftoverContainers: 2, leftoverVolumes: 1, bytes: 520e6 };
    expect(rest).toStrictEqual({
      status,
      refused: Array(4).fill('InvalidArg'),
      askedForThose: 0,
      dry: { ...report, dryRun: true },
      untouched: true,
      cleaned: report,
      left: [['nginx:1'], ['web'], []],
      again: [nothing, nothing],
      empty: { ...status, images: [], leftoverContainers: 0, leftoverVolumes: 0, bytes: 0 },
    });
  }, TEST_TIMEOUT_MS);

  it('stays where it is in use or the engine refuses, and each reason is told', () => {
    const { printed } = staged(
      dir,
      `
      ${HOUSE}
      fill('0c0c0c0c0c0c|apvm-build-7-abcdef01|yes|running|8 seconds ago|sha256:c2');
      docker.answer('image-rm', 'case "$3" in *-php8.4) fail "conflict: a snapshot needs it" 1 ;; esac\\n' + STORE['image-rm']);
      const apvm = await Apvm.create({});
      const { kept: foreseen } = await apvm.cleanContainers({ dryRun: true });
      const { kept, imagesRemoved, containersRemoved } = await apvm.cleanContainers();
      console.log(JSON.stringify({
        known, foreseen, kept, images: imagesRemoved.map(({ tag }) => tag), containersRemoved, left: names(),
      }));
    `,
    );
    const { known, kept, ...rest } = printed as { known: Record<string, string>; kept: JsContainerKept[] };
    const running = {
      kind: 'container', name: 'apvm-build-7-abcdef01', reason: 'running', message: 'it is running: an apvm works in it',
    };
    const needed = { kind: 'image', reason: 'needed', message: 'an image that stays is built on it' };
    const inUse = { kind: 'image', name: known.php, reason: 'in_use', message: 'a container uses it' };
    const refused = { kind: 'image', name: known.oldPhp, reason: 'refused' };
    expect(kept).toStrictEqual([
      running,
      { ...needed, name: known.base },
      inUse,
      { ...needed, name: known.oldBase },
      { ...refused, message: expect.stringMatching(/^the engine did not remove it: .*a snapshot needs it$/) },
    ]);
    expect(rest).toStrictEqual({
      foreseen: [running, { ...needed, name: known.base }, inUse],
      images: [known.download],
      containersRemoved: ['apvm-build-1-01234567', 'apvm-image-2-89abcdef'],
      left: [[known.oldBase, known.oldPhp, known.base, known.php, 'nginx:1'], ['web', 'apvm-build-7-abcdef01'], []],
    });
  }, TEST_TIMEOUT_MS);

  it('stays when it is a volume that the engine refuses to remove, and its words are told', () => {
    const { printed } = staged(
      dir,
      `
      ${HOUSE}
      docker.answer('volume', 'if [ "$2" = rm ]; then echo "remove $3: device or resource busy" >&2; exit 1; fi\\n' + STORE.volume);
      const { kept, volumesRemoved } = await (await Apvm.create({})).cleanContainers();
      console.log(JSON.stringify({ volume, kept, volumesRemoved, left: names()[2] }));
    `,
    );
    const { volume, ...rest } = printed as { volume: string };
    const message = `the engine did not remove it: remove ${volume}: device or resource busy`;
    const kept = [{ kind: 'volume', name: volume, reason: 'refused', message }];
    expect(rest).toStrictEqual({ kept, volumesRemoved: [], left: [volume] });
  }, TEST_TIMEOUT_MS);

  it('goes or stays as the options say, whatever somebody adds to Object.prototype', () => {
    const { printed } = staged(
      dir,
      `
      ${HOUSE}
      const apvm = await Apvm.create({});
      const inherited = Object.create(Object.assign(Object.create(null), { dryRun: true }));
      const refused = (await caught(apvm.cleanContainers(inherited))).code;
      const polluted = async (dryRun, options) => {
        Object.prototype.dryRun = dryRun;
        const promise = apvm.cleanContainers(options);
        delete Object.prototype.dryRun;
        return [(await promise).dryRun, names()[0].length];
      };
      const hidden = Object.defineProperty({}, 'dryRun', { value: true });
      const seen = [await polluted(false, { dryRun: true }), await polluted(false, hidden), await polluted(true, {})];
      console.log(JSON.stringify({ refused, seen }));
    `,
    );
    // What is left: all 6 images, then the user's.
    expect(printed).toStrictEqual({ refused: 'InvalidArg', seen: [[true, 6], [true, 6], [false, 1]] });
  }, TEST_TIMEOUT_MS);

  it("is looked for in the instance's engine only", () => {
    const { printed } = staged(
      dir,
      `
      ${HOUSE}
      const asked = docker.calls().length;
      const apvm = await Apvm.create({ containerEngine: 'podman' });
      const status = await apvm.containerStatus();
      const cleaned = await apvm.cleanContainers();
      console.log(JSON.stringify({
        engines: [status.engine, status.otherEngine, cleaned.engine, cleaned.otherEngine],
        // Nobody asked it
        problems: [status.otherProblem, cleaned.otherProblem],
        found: [status.images, cleaned.imagesRemoved], asked: docker.calls().length - asked, left: names()[0].length,
      }));
    `,
    );
    expect(printed).toStrictEqual({ engines: ['podman', 'docker', 'podman', 'docker'], problems: [null, null], found: [[], []], asked: 0, left: 6 });
  }, TEST_TIMEOUT_MS);

  it('is looked for in Podman when Docker does not answer, and why is told', () => {
    const { printed } = staged(
      dir,
      `
      ${HOUSE}
      docker.answer('ps', 'echo "Cannot connect to the Docker daemon" >&2; exit 1');
      const apvm = await Apvm.create({});
      const seen = [await apvm.containerStatus(), await apvm.cleanContainers({ dryRun: true })];
      console.log(JSON.stringify(seen.map(({ engine, otherEngine, otherProblem }) => ({ engine, otherEngine, otherProblem }))));
    `,
    );
    const message = expect.stringMatching(/^docker is installed but does not answer: Cannot connect to the Docker daemon/);
    const seen = { engine: 'podman', otherEngine: 'docker', otherProblem: { reason: 'notRunning', message } };
    expect(printed).toStrictEqual([seen, seen]);
  }, TEST_TIMEOUT_MS);

  it('cannot be told or removed without an engine that answers: a status says so, a clean-up rejects', () => {
    const { printed } = staged(
      dir,
      `
      const seen = {};
      const look = async (name, config) => {
        const apvm = await Apvm.create(config);
        seen[name] = [await apvm.containerStatus(), await caught(apvm.cleanContainers()), await caught(apvm.cleanContainers({ dryRun: true }))];
      };
      // No program but those of the stage, which has no engine yet.
      const PATH = process.env.PATH;
      process.env.PATH = at('tools');
      await look('none', {});
      await look('chosen', { containerEngine: 'podman' });
      process.env.PATH = PATH;
      const docker = engine('docker');
      docker.answer('ps', 'echo "Cannot connect to the Docker daemon" >&2; exit 1');
      await look('silent', { containerEngine: 'docker' });
      console.log(JSON.stringify(seen));
    `,
    );
    const looked = (engine: string | null, reason: string, problem: unknown, message: unknown) => {
      const status = {
        inside: false, engine, context: null, address: null, remote: null, otherEngine: null, otherProblem: null, problem: { reason, message: problem },
        images: [], leftoverContainers: 0, leftoverVolumes: 0, bytes: 0,
      };
      const rejected = { code: 'ContainerUnavailable', reason, engine, message };
      return [status, rejected, rejected];
    };
    const silent = expect.stringMatching(/^docker is installed but does not answer: Cannot connect to the Docker daemon/);
    expect(printed).toStrictEqual({
      none: looked(null, 'noEngine', expect.stringContaining('neither is installed'),
        "nothing was removed: neither Docker nor Podman is installed (looked for 'docker' and 'podman' on PATH)"),
      chosen: looked('podman', 'noEngine', expect.stringContaining("'podman' is not on PATH"),
        "nothing was removed: the chosen container engine podman is not installed ('podman' is not on PATH)"),
      silent: looked('docker', 'notRunning', silent, silent),
    });
  }, TEST_TIMEOUT_MS);

  it('may be gone in part when the engine stops answering: the rejection says so', () => {
    const { printed } = staged(
      dir,
      `
      ${HOUSE}
      docker.answer('image-rm', STORE['image-rm'] + '\\n: >"$state/forbidden"');
      const apvm = await Apvm.create({});
      console.log(JSON.stringify(await caught(apvm.cleanContainers())));
    `,
    );
    expect(printed).toStrictEqual({
      code: 'ContainerUnavailable',
      reason: 'notRunning',
      engine: 'docker',
      message: expect.stringContaining("Some of apvm's images, containers or volumes may be gone already"),
    });
  }, TEST_TIMEOUT_MS);

  // The engine's program hangs, and must not outlive who called it.
  const HANGS = `'echo $$ >"$state/hangs"; exec sleep 60'`;

  it.each([
    ['containerStatus()', 'image-ls'],
    ['cleanContainers()', 'image-rm'],
  ])('process.exit() during %s is prompt, and ends the program of the engine', async (method, call) => {
    const { printed, lingeredMs } = staged(
      dir,
      `
      ${HOUSE}
      docker.answer('${call}', ${HANGS});
      const apvm = await Apvm.create({});
      apvm.${method}.catch(() => {});
      fs.writeSync(1, JSON.stringify({ program: await readPid(path.join(docker.state, 'hangs')) }));
      ending();
      process.exit(0);
    `,
    );
    expect(lingeredMs).toBeLessThan(5000);
    expect(await stopAll(printed as Record<string, number>)).toStrictEqual({ program: true });
  }, TEST_TIMEOUT_MS);

  it('a worker that ends takes the program of the engine along', () => {
    const { printed } = staged(
      dir,
      `
      ${HOUSE}
      docker.answer('image-rm', ${HANGS});
      const { Worker } = require('node:worker_threads');
      const worker = new Worker(\`
        const { Apvm } = require(require('node:worker_threads').workerData);
        Apvm.create({}).then((apvm) => apvm.cleanContainers()).catch(() => {});
      \`, { eval: true, workerData: ADDON });
      const program = await readPid(path.join(docker.state, 'hangs'));
      const ran = running(program);
      await worker.terminate();
      const stopped = { program: await stopsSoon(program) };
      killSurvivors({ program }, stopped);
      console.log(JSON.stringify({ ran, stopped }));
    `,
    );
    expect(printed).toStrictEqual({ ran: true, stopped: { program: true } });
  }, TEST_TIMEOUT_MS);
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
      // GitHub answers 401 to such a token, so nobody but the clone is asked for
      // the commit. Without one it would say that it has none like this.
      const githubToken = 'not-a-token';
      for (const apvm of [await Apvm.create({ githubToken }), await Apvm.create({ githubToken, container: true })]) {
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
