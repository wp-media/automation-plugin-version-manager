import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { existsSync, mkdtempSync, realpathSync, writeFileSync } from 'node:fs';
import { rm, symlink, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { inspect } from 'node:util';
import { Apvm, JsReleaseSelector } from '../index.js';
import type { BuildOptions } from '../index.js';
import { removeBestEffort } from './cleanup.js';
import { CLEAN_EXIT, exitOf, runStrictNode } from './processes.js';
import { FAKES, Lab, missingTool, which } from './sites-lab.js';

// The `license` option of build() and installBuild(), fully offline: what is
// refused, and that no error repeats what was given; then real builds of a
// stand-in for WP Rocket, some of them installed on the lab's fake sites, also
// with a default license of the CLI, which must never count here. The refusals
// of installBuild(): sites-install-build.test.ts. Every key is fake.

/** The stored licenses' keys: no output may hold one. */
const KEYS = { reseller: 'fakekey1', agency: 'fakekey2' };

/** The stored licenses' email, which no output may hold either. */
const EMAIL = 'qa@example.test';

/** The text of a license file with a license per name of `KEYS`. */
const LICENSES = JSON.stringify({
  version: 1,
  licenses: Object.entries(KEYS).map(([name, key]) => ({ name, email: EMAIL, key })),
});

/** The file, in apvm's format, that makes `name` the CLI's default license: the license file's path plus `.default`. */
const defaultOf = (name: keyof typeof KEYS): string => JSON.stringify({ version: 1, name });

/** Child-script code that makes `name` the default of `STAGE`'s `licenses.json`. */
const setDefault = (name: keyof typeof KEYS): string => `
  fs.writeFileSync(at('licenses.json.default'), ${JSON.stringify(defaultOf(name))}, { mode: 0o600 });
`;

/** What `text` holds of the keys and the email. */
function secretsIn(text: string): string[] {
  return [...Object.values(KEYS), EMAIL].filter((secret) => text.includes(secret));
}

/** Everything a caller can see of `error`: message, stack, cause and every own property. */
function everythingOf(error: unknown): string {
  return `${String(error)}\n${(error as Error).stack}\n${inspect(error, { showHidden: true, depth: null })}`;
}

/** The error `call` throws or rejects with, checked to hold no secret. */
async function refusal(call: () => Promise<unknown>): Promise<Error & { code?: string }> {
  try {
    await call();
  } catch (error) {
    expect(secretsIn(everythingOf(error))).toStrictEqual([]);
    return error as Error & { code?: string };
  }
  throw new Error('expected a refusal');
}

describe('a license that cannot be used', () => {
  /** The file setup.ts points APVM_LICENSES at. */
  const file = process.env.APVM_LICENSES!;
  const outputDir = join(tmpdir(), `apvm-license-unused-${process.pid}`);
  const options: BuildOptions = { project: 'wp-rocket', gitRef: 'branch:develop', outputDir };

  /** Write the license file, private. */
  const store = (text: string): void => writeFileSync(file, text, { mode: 0o600 });

  afterAll(() => rm(file, { force: true }));

  it('rejects an unknown name with InvalidArg and never repeats it: it may be a key', async () => {
    const apvm = await Apvm.create({ cacheEnabled: false });
    await rm(file, { force: true });
    const none = await refusal(() => apvm.build({ ...options, license: 'fakekey1' }));
    expect(none.code).toBe('InvalidArg');
    expect(none.message).toBe("no license has that name (none is stored; add one with 'apvm license add')");
    store(LICENSES);
    for (const license of ['fakekey1', '', 'Fakekey1', 'x\nfakekey1']) {
      const unknown = await refusal(() => apvm.build({ ...options, license }));
      expect(unknown.code, license).toBe('InvalidArg');
      expect(unknown.message, license).toBe('no license has that name (stored: agency, reseller)');
    }
    expect(existsSync(outputDir)).toBe(false);
  });

  it('rejects a project that takes no license with InvalidArg', async () => {
    store(LICENSES);
    const apvm = await Apvm.create({ cacheEnabled: false });
    const other = await refusal(() => apvm.build({ ...options, project: 'imagify', license: 'reseller' }));
    expect(other.code).toBe('InvalidArg');
    expect(other.message).toBe("'imagify' takes no license: only wp-rocket does");
    expect(existsSync(outputDir)).toBe(false);
  });

  it('rejects a broken license file with InvalidArg, without its content', async () => {
    store(LICENSES.slice(0, -1));
    const apvm = await Apvm.create({ cacheEnabled: false });
    const broken = await refusal(() => apvm.build({ ...options, license: 'reseller' }));
    expect(broken.code).toBe('InvalidArg');
    expect(broken.message).toMatch(/^license file '.+' is not valid \(line 1, column \d+\)/);
  });

  it('throws for another type, as other options do, without quoting it', async () => {
    const apvm = await Apvm.create({ cacheEnabled: false });
    for (const license of [{ key: 'fakekey1' }, ['fakekey1'], 1, true]) {
      const wrong = await refusal(async () => apvm.build({ ...options, license } as never));
      expect(wrong.code).toBe('InvalidArg');
    }
  });

  /** The refusal of a stored key in `argument`, which it names and does not quote. */
  const keyIn = (argument: string): string =>
    `${argument} contains a stored license key, which is not repeated here: a license is given by its name, and its key only to 'apvm license add' or 'apvm license edit'. If the value is meant as it is, pass it another way (a commit instead of a branch, a group instead of a site) or rename it`;

  /** Options of either call that hold a key, and the option the refusal names. */
  const typedKeys: [string, Partial<BuildOptions>][] = [
    ['project', { project: 'fakekey1' }],
    ['gitRef', { gitRef: 'branch:fakekey1' }],
    ['gitRef', { gitRef: 'release:FakeKey1', fromRepo: 'o/r' }],
    // Another license's key is as secret.
    ['version', { version: '1.0-fakekey2' }],
    ['version', { version: '1; fakekey1' }],
    ['variants', { variants: ['free', 'fakekey1'] }],
    ['approvedForkCommit', { approvedForkCommit: 'fakekey1', trustFork: true }],
    ['repoPath', { repoPath: join(tmpdir(), 'fakekey1') }],
    ['repoPath', { repoPath: 'fakekey1' }],
    ['fromRepo', { fromRepo: 'fakekey1' }],
    ['fromRepo', { fromRepo: 'fakekey1/wp-rocket' }],
  ];

  it('refuses a stored key in another option of build() by the option, before the option is used', async () => {
    store(LICENSES);
    const apvm = await Apvm.create({ cacheEnabled: false });
    const told: unknown[] = [];
    const cases: typeof typedKeys = [...typedKeys, ['outputDir', { outputDir: join(outputDir, 'fakekey1') }]];
    for (const [option, given] of cases) {
      const typed = await refusal(() =>
        apvm.build({ ...options, license: 'reseller', ...given }, (error, event) => void told.push(error ?? event)),
      );
      expect(typed.code, option).toBe('InvalidArg');
      expect(typed.message).toBe(keyIn(`\`${option}\``));
    }
    expect(told).toStrictEqual([]);
    expect(existsSync(outputDir)).toBe(false);
  });

  it('refuses a stored key in another option of installBuild(), a target or a field name, before a run log starts', async () => {
    store(LICENSES);
    const apvm = await Apvm.create({ cacheEnabled: false });
    const logDir = `${outputDir}-logs`;
    const manager = apvm.sites({ logDir });
    const install = (given: object, targets: object): Promise<Error & { code?: string }> => {
      const call = { project: 'wp-rocket', gitRef: 'pr:1', license: 'reseller' };
      // Not a spread, which would call the getter below here.
      Object.defineProperties(call, Object.getOwnPropertyDescriptors(given));
      return refusal(() => apvm.installBuild(manager, targets, call as never));
    };
    const shop = { sites: ['shop'] };
    const cases: [string, object, object][] = [
      ...typedKeys.map(([option, given]): [string, object, object] => [`\`options.${option}\``, given, shop]),
      ['`options.ifInstalled`', { ifInstalled: 'fakekey1' }, shop],
      ['`targets.sites`', {}, { sites: ['shop', 'fakekey1'] }],
      ['`targets.groups`', { dryRun: true }, { groups: ['fakekey1'] }],
      ['`targets.servers`', {}, { servers: ['fakekey1'] }],
      // Refusals that would quote what no option is named after.
      ['an argument', { fakekey1: true }, shop],
      ['an argument', {}, { fakekey1: ['shop'] }],
      ['an argument', { variants: Object.assign(['a'], { fakekey1: 1 }) }, shop],
      ['an argument', { get version() { throw new Error('fakekey1'); } }, shop],
    ];
    for (const [argument, given, targets] of cases) {
      const typed = await install(given, targets);
      expect(typed.code, argument).toBe('InvalidArg');
      expect(typed.message).toBe(keyIn(argument));
    }
    // An option that throws before the license is reached hides neither it nor what follows.
    const throwing = {
      get activate() { throw new Error('unreadable'); },
      project: 'wp-rocket',
      gitRef: 'pr:1',
      license: 'reseller',
      version: '1; fakekey1',
    };
    const typed = await refusal(() => apvm.installBuild(manager, shop, throwing as never));
    expect(typed.message).toBe(keyIn('`options.version`'));
    expect(existsSync(logDir)).toBe(false);
  });

  it('gives any other refusal as without a license, once the license is read', async () => {
    store(LICENSES);
    const apvm = await Apvm.create({ cacheEnabled: false });
    const manager = apvm.sites();
    for (const given of [{ fromRepo: 'nope' }, { repoPath: 'nope' }, { timeoutMs: 0 }]) {
      const plain = await refusal(() => apvm.build({ ...options, ...given }));
      const licensed = await refusal(() => apvm.build({ ...options, ...given, license: 'reseller' }));
      expect([licensed.code, licensed.message]).toStrictEqual([plain.code, plain.message]);
      const unknown = await refusal(() => apvm.build({ ...options, ...given, license: 'other' }));
      expect(unknown.message).toBe('no license has that name (stored: agency, reseller)');
    }
    for (const given of [{ fromRepo: 'nope' }, { version: 'a b' }, { zips: [] }, { ifInstalled: 'nope' }, { project: '' }]) {
      const install = (license: string | null): Promise<Error & { code?: string }> =>
        refusal(() =>
          apvm.installBuild(manager, { sites: ['shop'] }, { project: 'wp-rocket', gitRef: 'pr:1', ...given, license } as never),
        );
      const plain = await install(null);
      const licensed = await install('reseller');
      expect([licensed.code, licensed.message]).toStrictEqual([plain.code, plain.message]);
      expect((await install('other')).message).toBe('no license has that name (stored: agency, reseller)');
    }
    // Without a license, the file is not read and a value is shown as ever.
    expect(await apvm.build({ ...options, fromRepo: 'fakekey1' }).catch((error: Error) => error.message)).toContain("'fakekey1'");
  });

  it('throws for a key in an option of another type without quoting it', async () => {
    store(LICENSES);
    const apvm = await Apvm.create({ cacheEnabled: false });
    for (const option of ['noCache', 'trustFork', 'includeUncommitted', 'timeoutMs', 'stepTimeoutMs', 'signal', 'variants']) {
      const call = (): unknown => apvm.build({ ...options, license: 'reseller', [option]: 'fakekey1' } as never);
      expect(call, option).toThrow();
      await refusal(async () => call());
    }
    // napi itself quotes an object or a list given for a string: only without a license.
    for (const option of ['project', 'gitRef', 'version', 'outputDir']) {
      for (const value of [{ key: 'fakekey1' }, ['fakekey1']]) {
        const given = { ...options, [option]: value };
        for (const call of [
          async () => apvm.build({ ...given, license: 'reseller' } as never),
          async () => apvm.warmCache({ ...given, license: 'reseller' } as never),
        ]) {
          // warmCache() has no `outputDir`: it rejects the license instead.
          expect((await refusal(call)).message).toMatch(
            new RegExp(`^(Failed to convert JavaScript value into rust type \`String\` on \\w+Options\\.${option}|\`license\` is not a .*)$`),
          );
        }
        expect(() => apvm.build(given as never)).toThrow('fakekey1');
      }
    }
  });

  it('rejects any license in warmCache() with InvalidArg', async () => {
    const apvm = await Apvm.create({ cacheEnabled: false });
    for (const license of ['reseller', 'fakekey1']) {
      const warm = await refusal(() =>
        apvm.warmCache({ project: 'wp-rocket', gitRef: 'branch:develop', license } as never),
      );
      expect(warm.code).toBe('InvalidArg');
      expect(warm.message).toBe(
        '`license` is not a `warmCache()` option: a license goes only into a delivered zip, and warming the cache delivers none',
      );
    }
  });

  it('treats null and undefined as absent: the license file is not even read', async () => {
    store('not a license file');
    const apvm = await Apvm.create({ cacheEnabled: false });
    for (const license of [null, undefined]) {
      const unknown = await refusal(() => apvm.build({ ...options, project: 'nope', license }));
      expect(unknown.message).toContain('nope');
    }
    const warm = await refusal(() => apvm.warmCache({ project: 'nope', gitRef: 'pr:1', license: null } as never));
    expect(warm.message).toContain('nope');
  });
});

describe('a default license of the CLI, without a build', () => {
  /** The file setup.ts points APVM_LICENSES at. */
  const file = process.env.APVM_LICENSES!;

  afterAll(() => Promise.all([file, `${file}.default`].map((path) => rm(path, { force: true }))));

  // Pull requests and releases need GitHub's API, so they cannot be built
  // here. But a call with any license reads the file first, and then refuses
  // a stored key as its project without repeating it: one that quotes it had
  // no license.
  it('is taken by no method', async () => {
    writeFileSync(file, LICENSES, { mode: 0o600 });
    writeFileSync(`${file}.default`, defaultOf('reseller'), { mode: 0o600 });
    const apvm = await Apvm.create({ cacheEnabled: false });
    const project = KEYS.reseller;
    const outputDir = join(tmpdir(), `apvm-default-license-unused-${process.pid}`);
    const licensed = await refusal(() => apvm.build({ project, gitRef: 'pr:1', outputDir, license: 'reseller' }));
    expect(licensed.message).toContain('`project` contains a stored license key');
    const calls: Record<string, () => Promise<unknown>> = {
      build: () => apvm.build({ project, gitRef: 'pr:1', outputDir }),
      buildFromPr: () => apvm.buildFromPr(project, 1, outputDir),
      buildFromBranch: () => apvm.buildFromBranch(project, 'develop', outputDir),
      buildFromTag: () => apvm.buildFromTag(project, 'v1.0', outputDir),
      buildFromCommit: () => apvm.buildFromCommit(project, 'abc1234', outputDir),
      downloadRelease: () => apvm.downloadRelease(project, 'v1.0', outputDir),
      downloadReleaseBySelector: () => apvm.downloadReleaseBySelector(project, JsReleaseSelector.LatestStable, outputDir),
      warmCache: () => apvm.warmCache({ project, gitRef: 'pr:1' }),
    };
    for (const [method, call] of Object.entries(calls)) {
      await expect(call(), method).rejects.toThrow(`Project not found: ${project}`);
    }
  });
});

/**
 * Child-script prelude, offline: git takes a scratch repository for WP
 * Rocket's, and `composer` does nothing; `rsync` and `zip` are the real ones.
 * Everything, the temporary directory included, is under `dir`.
 *
 * Defines `apvm`, `at` (a path in `dir`), `rocket` (a build's options),
 * `told` (every event), `entry` (a file in a zip) and `holding` (which files
 * under `dir` hold a key, zips read unpacked).
 */
const STAGE = `
  const fs = require('node:fs');
  const path = require('node:path');
  const zlib = require('node:zlib');
  const { execFileSync } = require('node:child_process');
  const at = (...parts) => path.join(dir, ...parts);
  for (const folder of ['repo', 'tools', 'tmp']) fs.mkdirSync(at(folder), { recursive: true });
  // \`gh\` too: the real one could hand out a token.
  for (const [tool, code] of [['composer', 0], ['gh', 1]]) {
    fs.writeFileSync(at('tools', tool), '#!/bin/sh\\nexit ' + code + '\\n', { mode: 0o755 });
  }
  fs.writeFileSync(at('repo/wp-rocket.php'), [
    '<?php', '/**', ' * Plugin Name: WP Rocket', ' * Version: 1.0', ' */',
    "define( 'WP_ROCKET_VERSION', '1.0' );",
    "if ( is_readable( __DIR__ . '/licence-data.php' ) ) { require __DIR__ . '/licence-data.php'; }", '',
  ].join('\\n'));
  fs.writeFileSync(at('repo/licence-data.php'), "<?php\\ndefine( 'WP_ROCKET_KEY', '' );\\n");
  fs.writeFileSync(at('licenses.json'), licenses, { mode: 0o600 });
  const github = 'https://github.com/wp-media/wp-rocket.git';
  const environment = {
    PATH: at('tools') + ':' + process.env.PATH,
    TMPDIR: at('tmp'),
    APVM_CACHE_DIR: at('cache'),
    APVM_LICENSES: at('licenses.json'),
    GIT_CONFIG_GLOBAL: '/dev/null',
    GIT_CONFIG_COUNT: '1',
    GIT_CONFIG_KEY_0: 'url.file://' + at('repo') + '.insteadOf',
    GIT_CONFIG_VALUE_0: github,
  };
  Object.assign(process.env, environment);
  const git = (...args) => execFileSync('git', ['-c', 'user.name=T', '-c', 'user.email=t@localhost', ...args], { cwd: at('repo') });
  git('init', '-q', '-b', 'develop');
  git('add', '.');
  git('commit', '-q', '-m', 'WP Rocket');

  // The entries of a zip, by its central directory.
  const entries = (zip) => {
    const end = zip.lastIndexOf('PK\\x05\\x06', undefined, 'latin1');
    let next = zip.readUInt32LE(end + 16);
    return Array.from({ length: zip.readUInt16LE(end + 10) }, () => {
      const [method, size, name, extra, comment, start] = [
        zip.readUInt16LE(next + 10), zip.readUInt32LE(next + 20), zip.readUInt16LE(next + 28),
        zip.readUInt16LE(next + 30), zip.readUInt16LE(next + 32), zip.readUInt32LE(next + 42),
      ];
      const from = start + 30 + zip.readUInt16LE(start + 26) + zip.readUInt16LE(start + 28);
      const data = zip.subarray(from, from + size);
      const label = zip.toString('utf8', next + 46, next + 46 + name);
      next += 46 + name + extra + comment;
      return [label, method === 0 ? data : zlib.inflateRawSync(data)];
    });
  };
  const entry = (file, name) => entries(fs.readFileSync(file)).find(([label]) => label === name)[1].toString();
  const holds = (bytes) => ['fakekey1', 'fakekey2'].some((key) => bytes.includes(key));
  const holding = () => fs.readdirSync(dir, { recursive: true, withFileTypes: true })
    .filter((found) => found.isFile())
    .map((found) => path.join(found.parentPath, found.name))
    .filter((file) => {
      const bytes = fs.readFileSync(file);
      return holds(bytes) || (bytes.subarray(0, 4).equals(Buffer.from('PK\\x03\\x04')) && entries(bytes).some(([, data]) => holds(data)));
    })
    .map((file) => path.relative(dir, file))
    .sort();

  const { Apvm, SiteManager } = require(ADDON);
  const told = [];
  const onEvent = (err, event) => told.push(err ?? event);
  const rocket = { project: 'wp-rocket', gitRef: 'branch:develop', version: '1.0' };
`;

/** The tools a build of WP Rocket needs that this machine lacks. */
const missing = ['git', 'rsync', 'zip'].filter((tool) => which(tool) === undefined);

/** How long a child may take: some builds of a few files, and the lab's calls. */
const CHILD_TIMEOUT_MS = 90_000;

/** The timeout of a test that blocks on such a child. */
const TEST_TIMEOUT_MS = CHILD_TIMEOUT_MS + 10_000;

/** Run `script` after `STAGE` with everything in `dir`; what it printed, as JSON. */
function staged(dir: string, values: object, script: string): Record<string, unknown> {
  const names = Object.keys(values).join(', ');
  const child = runStrictNode(
    `
    const dir = ${JSON.stringify(dir)};
    const licenses = ${JSON.stringify(LICENSES)};
    const { ${names} } = ${JSON.stringify(values)};
    ${STAGE}
    (async () => {
      const apvm = await Apvm.create({});
      ${script}
    })();
  `,
    undefined,
    CHILD_TIMEOUT_MS,
  );
  expect(exitOf(child)).toStrictEqual(CLEAN_EXIT);
  // The child prints what it returns, and every event it was told.
  expect(secretsIn(String(child.stdout))).toStrictEqual([]);
  return JSON.parse(String(child.stdout)) as Record<string, unknown>;
}

describe.skipIf(process.platform === 'win32' || missing.length > 0)('a licensed build', () => {
  let dir = '';

  beforeAll(() => {
    dir = realpathSync(mkdtempSync(join(tmpdir(), 'apvm-licensed-')));
  });

  afterAll(() => removeBestEffort(dir, 'license.test'));

  it('delivers the license in its own zip, shares one cached build, and has the key nowhere else', () => {
    const printed = staged(
      dir,
      {},
      `
      const { Worker } = require('node:worker_threads');
      const outputDir = at('out');
      const seen = (output) => {
        const [artifact] = output.result.artifacts;
        const php = entry(artifact.path, 'wp-rocket/licence-data.php');
        return {
          license: output.license,
          file: path.relative(dir, artifact.path),
          filename: artifact.filename,
          fromCache: output.fromCache,
          private: (fs.statSync(artifact.path).mode & 0o777) === 0o600,
          keys: [php.includes("'fakekey1'"), php.includes("'fakekey2'")],
        };
      };
      const builds = [
        seen(await apvm.build({ ...rocket, outputDir, license: 'reseller' }, onEvent)),
        seen(await apvm.build({ ...rocket, outputDir, license: 'agency' }, onEvent)),
        seen(await apvm.build({ ...rocket, outputDir }, onEvent)),
        seen(await apvm.build({ ...rocket, outputDir, license: null }, onEvent)),
        seen(await apvm.buildFromBranch('wp-rocket', 'develop', outputDir, '1.0', undefined, onEvent)),
      ];
      const warm = (await apvm.warmCache(rocket, onEvent)).license;
      // A key must not get into the cache.
      const inCache = await apvm.build({ ...rocket, outputDir: at('cache/out'), license: 'reseller' }, onEvent)
        .catch(({ code, message }) => ({ code, message: message.replaceAll(dir, '') }));

      // A worker's process.env is its own copy: the main thread's names another file.
      process.env.APVM_LICENSES = at('none.json');
      const worker = new Worker(\`
        const { parentPort, workerData } = require('node:worker_threads');
        process.env.APVM_LICENSES = workerData.file;
        const { Apvm } = require(workerData.addon);
        Apvm.create({}).then((apvm) => apvm.build(workerData.options))
          .then((output) => output.license, (err) => err.message)
          .then((result) => parentPort.postMessage(result));
      \`, { eval: true, workerData: { addon: ADDON, file: at('licenses.json'), options: { ...rocket, outputDir: at('worker'), license: 'reseller' } }, env: { ...process.env } });
      const inWorker = await new Promise((resolve, reject) => worker.once('message', resolve).once('error', reject));
      const inMain = await apvm.build({ ...rocket, outputDir, license: 'reseller' }).catch((err) => err.message);
      console.log(JSON.stringify({ builds, warm, inCache, inWorker, inMain, holding: holding(), left: fs.readdirSync(at('tmp')), told }));
    `,
    );
    const build = (license: string | null, fromCache: boolean, keys: [boolean, boolean]): object => {
      const filename = license ? `wp-rocket-1.0-licensed-${license}.zip` : 'wp-rocket-1.0.zip';
      return { license, file: `out/${filename}`, filename, fromCache, private: expect.any(Boolean), keys };
    };
    const { told, ...rest } = printed;
    expect(rest).toStrictEqual({
      builds: [
        { ...build('reseller', false, [true, false]), private: true },
        { ...build('agency', true, [false, true]), private: true },
        build(null, true, [false, false]),
        build(null, true, [false, false]),
        build(null, true, [false, false]),
      ],
      warm: null,
      inCache: {
        code: 'GenericFailure',
        message: expect.stringContaining('a zip with a license must not get into the cache'),
      },
      inWorker: 'reseller',
      inMain: "no license has that name (none is stored; add one with 'apvm license add')",
      holding: [
        'licenses.json',
        'out/wp-rocket-1.0-licensed-agency.zip',
        'out/wp-rocket-1.0-licensed-reseller.zip',
        'worker/wp-rocket-1.0-licensed-reseller.zip',
      ],
      left: [],
    });
    // The events name the licenses, and `staged` found no key in them.
    const labels = (told as { step?: { label: string } }[]).map((event) => event.step?.label);
    expect(labels.filter((label) => label?.startsWith('Added license'))).toStrictEqual([
      "Added license 'reseller'",
      "Added license 'agency'",
    ]);
  }, TEST_TIMEOUT_MS);
});

describe.skipIf(process.platform === 'win32' || missing.length > 0)('a default license of the CLI', () => {
  let dir = '';

  beforeEach(() => {
    dir = realpathSync(mkdtempSync(join(tmpdir(), 'apvm-default-license-')));
  });

  afterEach(() => removeBestEffort(dir, 'license.test'));

  /** Child-script code: `seen`, what a build's output says of its license and its zip's name. */
  const SEEN = 'const seen = ({ license, result }) => [license, result.artifacts[0].filename];';

  /** What `seen` gives for a build without a license. */
  const PLAIN = [null, 'wp-rocket-1.0.zip'];

  it('never licenses a build or the cache', () => {
    const { told, ...rest } = staged(
      dir,
      {},
      `
      ${setDefault('reseller')}
      ${SEEN}
      const outputDir = at('out');
      git('tag', 'v1.0');
      const commit = git('rev-parse', 'HEAD').toString().trim();
      const builds = [
        seen(await apvm.build({ ...rocket, outputDir }, onEvent)),
        seen(await apvm.build({ ...rocket, outputDir, license: null }, onEvent)),
        seen(await apvm.build({ ...rocket, outputDir, license: undefined }, onEvent)),
        seen(await apvm.buildFromBranch('wp-rocket', 'develop', outputDir, '1.0', undefined, onEvent)),
        seen(await apvm.buildFromTag('wp-rocket', 'v1.0', outputDir, '1.0', undefined, onEvent)),
        seen(await apvm.buildFromCommit('wp-rocket', commit, outputDir, '1.0', undefined, onEvent)),
      ];
      const warm = (await apvm.warmCache(rocket, onEvent)).license;
      console.log(JSON.stringify({ builds, warm, holding: holding(), told }));
    `,
    );
    expect(rest).toStrictEqual({ builds: Array(6).fill(PLAIN), warm: null, holding: ['licenses.json'] });
    expect((told as object[]).length).toBeGreaterThan(0);
  }, TEST_TIMEOUT_MS);

  // On a terminal `apvm build` uses the default. Linux only: the `script` of
  // macOS takes other options.
  it.skipIf(process.platform !== 'linux' || which('script') === undefined)(
    'never licenses a build of a process whose stdin, stdout and stderr are a terminal',
    () => {
      const printed = staged(
        dir,
        {},
        `
        ${setDefault('reseller')}
        fs.writeFileSync(at('build.js'), \`
          const [addon, options, answer] = JSON.parse(process.env.BUILD);
          const terminals = [process.stdin, process.stdout, process.stderr].map((stream) => stream.isTTY === true);
          ${SEEN}
          require(addon).Apvm.create({}).then((apvm) => apvm.build(options))
            .then((output) => require('node:fs').writeFileSync(answer, JSON.stringify({ terminals, build: seen(output) })));
        \`);
        const answer = at('answer.json');
        execFileSync('script', ['-qec', '"$NODE" "$SCRIPT"', '/dev/null'], {
          stdio: ['ignore', 'pipe', 'pipe'],
          // Before this child is killed itself, which would leave \`script\` running.
          timeout: ${CHILD_TIMEOUT_MS / 2},
          env: {
            ...process.env, SHELL: '/bin/sh', NODE: process.execPath, SCRIPT: at('build.js'),
            BUILD: JSON.stringify([ADDON, { ...rocket, outputDir: at('out') }, answer]),
          },
        });
        console.log(JSON.stringify({ ...JSON.parse(fs.readFileSync(answer, 'utf8')), holding: holding() }));
      `,
      );
      expect(printed).toStrictEqual({ terminals: [true, true, true], build: PLAIN, holding: ['licenses.json'] });
    },
    TEST_TIMEOUT_MS,
  );

  it('changes nothing for a license given by its name, nor does a broken one', () => {
    const { told, ...rest } = staged(
      dir,
      {},
      `
      ${SEEN}
      const build = (folder, license) => apvm.build({ ...rocket, outputDir: at(folder), license }, onEvent)
        .then(seen, ({ code, message }) => [code, message]);
      const all = async (folder) => [
        await build(folder, 'reseller'), await build(folder, ''), await build(folder, 'unknown'), await build(folder),
      ];
      ${setDefault('agency')}
      const valid = await all('valid');
      fs.writeFileSync(at('licenses.json.default'), 'not a default');
      const broken = await all('broken');
      const keys = ['valid', 'broken'].map((folder) =>
        /'(fakekey.)'/.exec(entry(at(folder, 'wp-rocket-1.0-licensed-reseller.zip'), 'wp-rocket/licence-data.php'))[1] === 'fakekey1');
      console.log(JSON.stringify({ valid, broken, keys, told }));
    `,
    );
    const refused = ['InvalidArg', 'no license has that name (stored: agency, reseller)'];
    const each = [['reseller', 'wp-rocket-1.0-licensed-reseller.zip'], refused, refused, PLAIN];
    expect(rest).toStrictEqual({ valid: each, broken: each, keys: [true, true] });
    expect((told as object[]).length).toBeGreaterThan(0);
  }, TEST_TIMEOUT_MS);
});

/** The lab's server gets this tool too: uploads are then checked by their SHA-256. */
const checksumTool = 'sha256sum';

describe.skipIf(process.platform === 'win32' || missing.length > 0 || missingTool !== undefined)(
  'a licensed installBuild (lab)',
  () => {
    let lab: Lab;

    beforeAll(async () => {
      lab = await Lab.create('apvm-napi-license-');
      // A `wp` that keeps each zip it is told to install, in order.
      const wp = lab.path('wp-keeping');
      const script = [
        '#!/bin/sh',
        `for word; do case "$word" in *.zip) cat "$word" > "${lab.path('received')}-$(ls "${lab.base}" | grep -c '^received')";; esac; done`,
        `exec "${realpathSync(join(FAKES, 'fake-wp'))}" "$@"`,
      ];
      await writeFile(wp, `${script.join('\n')}\n`, { mode: 0o755 });
      await lab.bin('bin-keeping', wp);
      const tool = which(checksumTool);
      if (tool) await symlink(tool, lab.path(`bin-keeping/${checksumTool}`));
      await lab.sshConfig('ssh_config', '', 'bin-keeping');
    });

    afterAll(async () => {
      if (lab) await removeBestEffort(lab.base, 'license.test lab');
    });

    it('installs the licensed package; its run log has neither the key nor the hash, an unlicensed one has the hash', async () => {
      await lab.lifecycleSite('licensed', '');
      await lab.lifecycleSite('plain', '');
      const sites = ['licensed', 'plain'].map((name) => lab.site(name, name));
      const inventory = await lab.inventory(sites, 'inventory.json', undefined, [], []);
      const printed = staged(
        lab.path('stage'),
        { inventory, controlDir: lab.path('mux'), received: lab.path('received') },
        `
        const manager = apvm.sites({ inventory, controlDir, logDir: at('logs') });
        const install = async (site, options) => {
          const { report, build } = await apvm.installBuild(manager, { sites: [site] }, { ...rocket, ...options }, onEvent, onEvent);
          const log = fs.readFileSync(report.log, 'utf8');
          const [{ sha256, file }] = report.packages;
          return {
            ok: report.ok,
            // Why not, for the test's output.
            failed: report.sites.filter((it) => !it.ok).map(({ site, error, items }) => ({
              site, error, items: items.map(({ outcome, code, message, failure }) => ({ outcome, code, message, failure })),
            })),
            license: build.license,
            file: path.basename(file),
            hashReported: /^[0-9a-f]{64}$/.test(sha256),
            hashLogged: log.includes(sha256),
            anyHashLogged: /[0-9a-f]{64}/.test(log.replace(build.commit, '')),
            hashTold: JSON.stringify(told).includes(sha256),
            build: log.split('\\n').find((line) => line.includes(' build: ')).replace(/^\\S+ /, ''),
            package: log.split('\\n').find((line) => line.includes(' package 1: ')).replace(/^\\S+ /, '').replace(sha256, '<hash>'),
          };
        };
        const results = [await install('licensed', { license: 'reseller' }), await install('plain', {})];
        const uploaded = [0, 1].map((n) => entry(received + '-' + n, 'wp-rocket/licence-data.php').includes("'fakekey1'"));
        console.log(JSON.stringify({ results, uploaded, holding: holding(), left: fs.readdirSync(at('tmp')), told }));
      `,
      );
      const { told, ...rest } = printed;
      const common = { ok: true, failed: [], hashReported: true };
      const line = "build: project wp-rocket ref 'branch:develop' variants - version '1.0' no-cache no";
      expect(rest).toStrictEqual({
        results: [
          {
            ...common,
            license: 'reseller',
            file: 'wp-rocket-1.0-licensed-reseller.zip',
            hashLogged: false,
            hashTold: false,
            anyHashLogged: false,
            build: `${line} license 'reseller'`,
            package: expect.stringMatching(
              /^package 1: build '.+-licensed-reseller\.zip' slug wp-rocket variant — version 1\.0 size \d+$/,
            ),
          },
          {
            ...common,
            license: null,
            file: 'wp-rocket-1.0.zip',
            hashLogged: true,
            // The checksum the server printed, if it has the tool.
            hashTold: which(checksumTool) !== undefined,
            anyHashLogged: true,
            build: line,
            package: expect.stringMatching(
              /^package 1: build '.+\.zip' slug wp-rocket variant — version 1\.0 size \d+ sha256 <hash>$/,
            ),
          },
        ],
        uploaded: [true, false],
        holding: ['licenses.json'],
        left: [],
      });
      expect((told as object[]).length).toBeGreaterThan(0);
    }, TEST_TIMEOUT_MS);

    it('never installs the default license of the CLI', async () => {
      await lab.lifecycleSite('defaulted', '');
      const inventory = await lab.inventory([lab.site('defaulted', 'defaulted')], 'defaulted.json', undefined, [], []);
      const { told, ...rest } = staged(
        lab.path('stage-default'),
        { inventory, controlDir: lab.path('mux'), base: lab.base },
        `
        ${setDefault('reseller')}
        // How many zips the server got so far: the next one's number.
        const next = fs.readdirSync(base).filter((name) => name.startsWith('received-')).length;
        const manager = apvm.sites({ inventory, controlDir, logDir: at('logs') });
        const { report, build } = await apvm.installBuild(manager, { sites: ['defaulted'] }, rocket, onEvent, onEvent);
        const received = entry(path.join(base, 'received-' + next), 'wp-rocket/licence-data.php');
        console.log(JSON.stringify({
          ok: report.ok, license: build.license, file: path.basename(report.packages[0].file), licensed: holds(received),
          holding: holding(), told,
        }));
      `,
      );
      expect(rest).toStrictEqual({
        ok: true, license: null, file: 'wp-rocket-1.0.zip', licensed: false, holding: ['licenses.json'],
      });
      expect((told as object[]).length).toBeGreaterThan(0);
    }, TEST_TIMEOUT_MS);
  },
);
