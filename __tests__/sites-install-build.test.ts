import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { Apvm, JsIfInstalled, SiteManager } from '../index.js';
import type { JsBuildEvent, JsInstallBuildResult, JsPlanReport } from '../index.js';
import { copyFileSync, existsSync, readdirSync, readFileSync, realpathSync } from 'node:fs';
import { chmod, mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { spawnSync } from 'node:child_process';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { removeBestEffort } from './cleanup.js';
import { FAKES, LAB_CALL_WORST_MS, Lab, missingTool, recorder, rejection, settle } from './sites-lab.js';

// apvm.installBuild() (plan §11, P8.7). Hermetically (the lab, ./sites-lab.ts):
// the refusals, a dry run and plans no site acts on, none of which may build
// (the instance's cache directory is removed after create(): a build would
// make it again), and `repoPath` builds the build rejects offline (unusable,
// untrusted, or stopped at a time limit). The build itself needs the network:
// the gated E2Es at the end (APVM_E2E_BUILD=1 with the E2E harness and a
// GitHub token), including ConfirmationRequired: a reason only binding the
// built package reveals (a network-only build on a multisite:
// network_restore). napi has no hook to inject a build; Rust tests cover the
// rejection and its run-log note (sites_install_build/tests.rs) and core's
// bind_gated on a fake multisite. An offline build that is installed:
// license.test.ts.

/**
 * One lab-backed installBuild() call that builds nothing: the plan's probe
 * and reads, like an install() dry run (sites-install.test.ts's
 * `INSTALL_CALL_WORST_MS`): three lab calls' worth.
 */
const PLAN_CALL_WORST_MS = 3 * LAB_CALL_WORST_MS;

/** The project and reference every hermetic call names (never resolved: nothing is built). */
const BACKWPUP_FREE = { project: 'backwpup', gitRef: 'release:latest-stable', variants: ['free'] } as const;

/** The result an applied call resolves with. */
function asResult(outcome: JsPlanReport | JsInstallBuildResult): JsInstallBuildResult {
  if ('dryRun' in outcome) throw new Error('expected a result');
  return outcome;
}

/** Every build event a callback received. */
function buildRecorder(): { builds: JsBuildEvent[]; onBuild: (err: Error | null, event: JsBuildEvent) => void } {
  const builds: JsBuildEvent[] = [];
  return { builds, onBuild: (err, event) => !err && builds.push(event) };
}

describe.skipIf(process.platform === 'win32' || missingTool !== undefined)('apvm.installBuild (lab)', () => {
  let lab: Lab;
  let apvm: Apvm;
  let cacheDir = '';
  let sites = 0;
  const savedCacheDir = process.env.APVM_CACHE_DIR;

  beforeAll(async () => {
    lab = await Lab.create('apvm-napi-install-build-');
    await lab.sshConfig('refused', '#fake-ssh: fail refused\n');
    // APVM_CACHE_DIR wins over `cacheDir` (setup.ts sets it): point it here.
    cacheDir = lab.path('cache');
    process.env.APVM_CACHE_DIR = cacheDir;
    apvm = await Apvm.create({});
    process.env.APVM_CACHE_DIR = savedCacheDir;
    // create() opened the cache; only a build would make it again.
    expect(existsSync(cacheDir)).toBe(true);
    await rm(cacheDir, { recursive: true, force: true });
  });

  afterAll(async () => {
    process.env.APVM_CACHE_DIR = savedCacheDir;
    if (lab) await removeBestEffort(lab.base, 'sites-install-build.test');
  });

  /**
   * A fresh site holding `plugins` (`SLUG STATUS` lines) with its own lock
   * and staging directory, an inventory of it (site `shop` on `server`),
   * and a manager logging into its own directory.
   */
  async function fresh(
    plugins: string,
    server = 'lab',
    servers: object[] = [],
  ): Promise<{ name: string; tmp: string; logDir: string; manager: SiteManager }> {
    sites += 1;
    const name = `site${sites}`;
    await lab.lifecycleSite(name, plugins);
    const tmp = lab.path(`${name}-tmp`);
    await mkdir(tmp);
    await chmod(tmp, 0o700);
    const inventory = await lab.inventory(
      [lab.site('shop', name, server, { remote_tmp_dir: tmp })],
      `${name}.json`,
      realpathSync(join(FAKES, 'fake-ssh')),
      servers,
      [],
    );
    const logDir = lab.path(`${name}-logs`);
    const manager = SiteManager.create({ inventory, controlDir: lab.path('mux'), logDir });
    return { name, tmp, logDir, manager };
  }

  /** The `wp plugin <verb>` calls that change site `name`'s plugins, in order. */
  function changes(name: string): string[] {
    const verbs = ['install', 'activate', 'deactivate', 'uninstall', 'delete'];
    return lab.wpCalls(name).filter((call) => verbs.some((verb) => call.startsWith(`plugin ${verb} `)));
  }

  /** The run log's last line, without its timestamp: a failed call's `failed: <code>: <message>`. */
  function lastLine(log: string): string {
    return (readFileSync(log, 'utf8').trimEnd().split('\n').at(-1) ?? '').replace(/^\S+ /, '');
  }

  /** A git repository `name` in the lab with one commit (`head`) and no `origin`. */
  async function commitRepo(name: string): Promise<{ repoPath: string; head: string }> {
    const repoPath = lab.path(name);
    await mkdir(repoPath);
    const git = (...args: string[]): string => {
      const run = spawnSync('git', ['-c', 'user.name=t', '-c', 'user.email=t@t', '-c', 'commit.gpgsign=false', ...args], { cwd: repoPath, encoding: 'utf8' });
      if (run.status !== 0) throw new Error(`git ${args.join(' ')}: ${run.stderr}`);
      return run.stdout.trim();
    };
    git('init', '-q');
    await writeFile(join(repoPath, 'backwpup.php'), '<?php\n');
    git('add', '.');
    git('commit', '-q', '-m', 'init');
    return { repoPath, head: git('rev-parse', 'HEAD') };
  }

  it('rejects bad input (InvalidArg) and a variant conflict (VariantConflict) before any build, connection or log', async () => {
    // Every ssh call this server gets is logged: there must be none.
    const sshLog = lab.path('refusals-ssh.log');
    await lab.sshConfig('ssh_config_logged', `#fake-ssh: log ${sshLog}\n`);
    const logged = { id: 'logged', host: 'logged.test', ssh: { ssh_config_file: lab.path('ssh_config_logged') } };
    const { name, tmp, logDir, manager } = await fresh('', 'logged', [logged]);
    const shop = { sites: ['shop'] };
    const { builds, onBuild } = buildRecorder();
    const ok = { ...BACKWPUP_FREE, variants: [...BACKWPUP_FREE.variants] };
    // setup.ts points APVM_LICENSES at a file of this test file's own.
    const stored = { version: 1, licenses: [{ name: 'reseller', email: 'qa@example.test', key: 'fakekey2' }] };
    await writeFile(process.env.APVM_LICENSES!, JSON.stringify(stored), { mode: 0o600 });
    // Each call starts only when awaited: a rejection never waits unhandled.
    const refused: [string, string, () => Promise<unknown>, RegExp][] = [
      ['no sites', 'InvalidArg', () => apvm.installBuild(undefined as never, shop, ok), /^apvm\.installBuild\(\): `sites` is required$/],
      ['sites not a manager', 'InvalidArg', () => apvm.installBuild({} as never, shop, ok), /`sites` must be a SiteManager .*got an object$/],
      ['no options', 'InvalidArg', () => apvm.installBuild(manager, shop, undefined as never), /^apvm\.installBuild\(\): `options` is required$/],
      ['no project', 'InvalidArg', () => apvm.installBuild(manager, shop, { gitRef: 'develop' } as never), /`options\.project` is required$/],
      ['no gitRef', 'InvalidArg', () => apvm.installBuild(manager, shop, { project: 'imagify' } as never), /`options\.gitRef` is required$/],
      ['empty gitRef', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, gitRef: '' }), /`options\.gitRef` must not be empty$/],
      ['empty version', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, version: '' }), /`options\.version` must not be empty$/],
      ['unsafe version', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, version: '1; touch x' }), /^apvm\.installBuild\(\): `options\.version` must use letters, digits, '\.', '_', '\+' or '-' \(max 64 characters\), got '1; touch x'$/],
      ['zips (install()’s)', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, zips: ['a.zip'] } as never), /^apvm\.installBuild\(\): unknown field `options\.zips` \(expected ifInstalled, activate, network, keepSiblings, healthCheck, allowFileMods, dryRun, lockWaitSecs, project, gitRef, variants, version, noCache, allowBindConfirmations, approvedForkCommit, trustFork, repoPath, includeUncommitted, fromRepo, license, container, buildTimeoutMs, buildStepTimeoutMs\)$/],
      ['variants not a list', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, variants: 'free' } as never), /`options\.variants` must be an array of strings/],
      ['non-boolean noCache', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, noCache: 1 } as never), /`options\.noCache` must be a boolean/],
      ['non-boolean allowBindConfirmations', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, allowBindConfirmations: 'yes' } as never), /`options\.allowBindConfirmations` must be a boolean/],
      ['bad ifInstalled', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, ifInstalled: 'force' } as never), /^apvm\.installBuild\(\): `options\.ifInstalled` must be one of 'fail', 'skip', 'replace', 'reinstall', got 'force'$/],
      ['network without activate', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, network: true }), /^apvm\.installBuild\(\): `options\.network` needs `activate: true`$/],
      ['bad lockWaitSecs', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, lockWaitSecs: -1 }), /`options\.lockWaitSecs` must be a whole number/],
      ['unknown target', 'InvalidArg', () => apvm.installBuild(manager, { sites: ['ghost'] }, ok), /ghost/],
      ['non-function onEvent', 'InvalidArg', () => apvm.installBuild(manager, shop, ok, 'x' as never), /^apvm\.installBuild\(\): `onEvent` must be a function/],
      ['non-function onBuild', 'InvalidArg', () => apvm.installBuild(manager, shop, ok, undefined, 'x' as never), /^apvm\.installBuild\(\): `onBuild` must be a function/],
      ['unknown project', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, project: 'nope' }), /nope/],
      ['no variant of several', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, variants: [] }), /has variants: give the ones to install \(of free, pro-de, pro-en\)/],
      ['unknown variant', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, variants: ['gold'] }), /has no variant 'gold'/],
      ['variant twice', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, variants: ['free', 'free'] }), /variant 'free' is given twice/],
      ['two variants of one slug', 'VariantConflict', () => apvm.installBuild(manager, shop, { ...ok, variants: ['pro-de', 'pro-en'] }, undefined, onBuild), /all install to 'backwpup-pro'/],
      ['both fork approvals', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, approvedForkCommit: 'c'.repeat(40), trustFork: true }), /^apvm\.installBuild\(\): `approvedForkCommit` and `trustFork: true` cannot be combined/],
      ['non-string approvedForkCommit', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, approvedForkCommit: 1 } as never), /`options\.approvedForkCommit` must be a string/],
      ['non-boolean trustFork', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, trustFork: 'yes' } as never), /`options\.trustFork` must be a boolean/],
      // A local repository's shape is checked here; the repository itself is opened only when the build starts.
      ['relative repoPath', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, repoPath: 'src/backwpup' }), /^apvm\.installBuild\(\): `repoPath` must be an absolute path to a directory inside a local git repository$/],
      ['includeUncommitted without repoPath', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, includeUncommitted: true }), /^apvm\.installBuild\(\): `includeUncommitted: true` requires `repoPath`/],
      ['non-string repoPath', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, repoPath: 1 } as never), /`options\.repoPath` must be a string/],
      ['non-boolean includeUncommitted', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, includeUncommitted: 'yes' } as never), /`options\.includeUncommitted` must be a boolean/],
      // `null` is absent (`err.commit` of an unknown commit is `null`): not both approvals, so the variant rules are reached.
      ['null approvedForkCommit beside trustFork', 'VariantConflict', () => apvm.installBuild(manager, shop, { ...ok, variants: ['pro-de', 'pro-en'], approvedForkCommit: null, trustFork: true }, undefined, onBuild), /all install to 'backwpup-pro'/],
      ['null trustFork beside approvedForkCommit', 'VariantConflict', () => apvm.installBuild(manager, shop, { ...ok, variants: ['pro-de', 'pro-en'], approvedForkCommit: 'c'.repeat(40), trustFork: null }, undefined, onBuild), /all install to 'backwpup-pro'/],
      ['null repoPath beside includeUncommitted: true', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, repoPath: null, includeUncommitted: true }), /`includeUncommitted: true` requires `repoPath`/],
      ['null repoPath beside includeUncommitted: false', 'VariantConflict', () => apvm.installBuild(manager, shop, { ...ok, variants: ['pro-de', 'pro-en'], repoPath: null, includeUncommitted: false }, undefined, onBuild), /all install to 'backwpup-pro'/],
      // Another GitHub repository: its name, its conflict with repoPath and a release gitRef are refused here, before any site.
      ['invalid fromRepo', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, gitRef: 'branch:develop', fromRepo: 'https://github.com/o/r' }), /^apvm\.installBuild\(\): `fromRepo`: Invalid repository 'https:\/\/github\.com\/o\/r': URLs and hosts are not accepted, only OWNER\/REPO$/],
      ['fromRepo without a slash', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, gitRef: 'branch:develop', fromRepo: 'o' }), /^apvm\.installBuild\(\): `fromRepo`: Invalid repository 'o'/],
      ['fromRepo with repoPath', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, gitRef: 'branch:develop', fromRepo: 'o/r', repoPath: lab.path('repo') }), /^apvm\.installBuild\(\): `fromRepo` and `repoPath` cannot be combined/],
      ['fromRepo with a release gitRef', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, fromRepo: 'o/r' }), /^apvm\.installBuild\(\): `fromRepo` can't build a `release:` `gitRef`/],
      ['non-string fromRepo', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, fromRepo: 1 } as never), /`options\.fromRepo` must be a string/],
      ['null fromRepo beside a release gitRef', 'VariantConflict', () => apvm.installBuild(manager, shop, { ...ok, variants: ['pro-de', 'pro-en'], fromRepo: null }, undefined, onBuild), /all install to 'backwpup-pro'/],
      // A license is read, and checked against the project, before any site; what was given is never repeated.
      ['unknown license', 'InvalidArg', () => apvm.installBuild(manager, shop, { project: 'wp-rocket', gitRef: 'pr:1', license: 'fakekey1' }), /^no license has that name \(stored: reseller\)$/],
      ['unknown license of a dry run', 'InvalidArg', () => apvm.installBuild(manager, shop, { project: 'wp-rocket', gitRef: 'pr:1', license: 'fakekey1', dryRun: true }), /^no license has that name \(stored: reseller\)$/],
      ['license of another project', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, license: 'reseller' }), /^'backwpup' takes no license: only wp-rocket does$/],
      ['non-string license', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, license: { key: 'fakekey1' } } as never), /^apvm\.installBuild\(\): `options\.license` must be a string, got an object$/],
      ['null license', 'VariantConflict', () => apvm.installBuild(manager, shop, { ...ok, variants: ['pro-de', 'pro-en'], license: null }, undefined, onBuild), /all install to 'backwpup-pro'/],
      // The build's time limits: build()'s range, but a wrong type rejects too. `null` and `undefined` are the default.
      ['buildTimeoutMs 0', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, buildTimeoutMs: 0 }), /^apvm\.installBuild\(\): `buildTimeoutMs` must be a whole number of milliseconds from 1 to 86400000 \(24 h\), got 0$/],
      ['fractional buildStepTimeoutMs', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, buildStepTimeoutMs: 1.5 }), /^apvm\.installBuild\(\): `buildStepTimeoutMs` must be a whole number of milliseconds from 1 to 86400000 \(24 h\), got 1\.5$/],
      // @ts-expect-error — a string is not a number of milliseconds.
      ['string buildTimeoutMs', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, buildTimeoutMs: '1000' }), /^apvm\.installBuild\(\): `options\.buildTimeoutMs` must be a number, got a string$/],
      // @ts-expect-error — nor for a step.
      ['string buildStepTimeoutMs', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, buildStepTimeoutMs: '1000' }), /^apvm\.installBuild\(\): `options\.buildStepTimeoutMs` must be a number, got a string$/],
      ['build()’s timeoutMs', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, timeoutMs: 1000 } as never), /unknown field `options\.timeoutMs`/],
      ['null time limits', 'VariantConflict', () => apvm.installBuild(manager, shop, { ...ok, variants: ['pro-de', 'pro-en'], buildTimeoutMs: null, buildStepTimeoutMs: null }, undefined, onBuild), /all install to 'backwpup-pro'/],
      ['undefined time limits', 'VariantConflict', () => apvm.installBuild(manager, shop, { ...ok, variants: ['pro-de', 'pro-en'], buildTimeoutMs: undefined, buildStepTimeoutMs: undefined }, undefined, onBuild), /all install to 'backwpup-pro'/],
    ];
    for (const [label, code, call, message] of refused) {
      const error = await rejection(call());
      expect(error.code, label).toBe(code);
      expect(error.message, label).toMatch(message);
    }
    await settle();
    expect(builds).toStrictEqual([]);
    expect(existsSync(cacheDir)).toBe(false);
    expect(existsSync(sshLog)).toBe(false);
    expect(existsSync(logDir) ? readdirSync(logDir) : []).toStrictEqual([]);
    expect(lab.wpCalls(name)).toStrictEqual([]);
    expect(readdirSync(tmp)).toStrictEqual([]);
  }, LAB_CALL_WORST_MS);

  it('dryRun resolves with the plan and builds nothing (no cache, no build event, no change)', async () => {
    const { name, tmp, manager } = await fresh('');
    const { events, onEvent } = recorder();
    const { builds, onBuild } = buildRecorder();
    const plan: JsPlanReport = await apvm.installBuild(
      manager,
      { sites: ['shop'] },
      { ...BACKWPUP_FREE, variants: ['free'], activate: true, dryRun: true },
      onEvent,
      onBuild,
    );
    expect(plan).toMatchObject({ operation: 'install', dryRun: true, ok: true, failed: [], packages: [] });
    const items = plan.sites[0].items;
    expect(items.map((i) => [i.plugin, i.now.status, i.disposition])).toStrictEqual([['backwpup', 'absent', 'act']]);
    expect(items[0].steps.map((s) => s.action)).toStrictEqual(['install', 'repair_ownership', 'activate', 'boot_check']);
    // The run log records the build asked for.
    expect(plan.log!.endsWith('-install.log')).toBe(true);
    expect(readFileSync(plan.log!, 'utf8')).toContain(
      "build: project backwpup ref 'release:latest-stable' variants free version - no-cache no",
    );
    await settle();
    expect(events.length).toBeGreaterThan(0);
    expect(builds).toStrictEqual([]);
    expect(existsSync(cacheDir)).toBe(false);
    expect(changes(name)).toStrictEqual([]);
    expect(readdirSync(tmp)).toStrictEqual([]);
  }, PLAN_CALL_WORST_MS);

  it('dryRun with repoPath records the local source and never opens the repository (opened when the build starts)', async () => {
    const { name, tmp, manager } = await fresh('');
    const { builds, onBuild } = buildRecorder();
    // Absolute, but no repository: only the build would find out.
    const repoPath = lab.path('no-such-repo');
    const plan: JsPlanReport = await apvm.installBuild(
      manager,
      { sites: ['shop'] },
      { ...BACKWPUP_FREE, variants: ['free'], dryRun: true, repoPath, includeUncommitted: true },
      undefined,
      onBuild,
    );
    expect(plan).toMatchObject({ operation: 'install', dryRun: true, ok: true, packages: [] });
    expect(readFileSync(plan.log!, 'utf8')).toContain(`no-cache no local '${repoPath}' +uncommitted`);
    await settle();
    expect(builds).toStrictEqual([]);
    expect(existsSync(repoPath)).toBe(false);
    expect(existsSync(cacheDir)).toBe(false);
    expect(changes(name)).toStrictEqual([]);
    expect(readdirSync(tmp)).toStrictEqual([]);
  }, PLAN_CALL_WORST_MS);

  it('dryRun with fromRepo records the other repository and looks nothing up (looked up when the build starts)', async () => {
    const { name, tmp, manager } = await fresh('');
    const { builds, onBuild } = buildRecorder();
    const plan: JsPlanReport = await apvm.installBuild(
      manager,
      { sites: ['shop'] },
      { ...BACKWPUP_FREE, gitRef: 'branch:develop', variants: ['free'], dryRun: true, fromRepo: 'Some-Owner/backwpup.git' },
      undefined,
      onBuild,
    );
    expect(plan).toMatchObject({ operation: 'install', dryRun: true, ok: true, packages: [] });
    // As typed, without its `.git`.
    expect(readFileSync(plan.log!, 'utf8')).toContain("ref 'branch:develop' variants free version - no-cache no repo 'Some-Owner/backwpup'");
    await settle();
    expect(builds).toStrictEqual([]);
    expect(existsSync(cacheDir)).toBe(false);
    expect(changes(name)).toStrictEqual([]);
    expect(readdirSync(tmp)).toStrictEqual([]);
  }, PLAN_CALL_WORST_MS);

  it('dryRun with time limits records them and builds nothing', async () => {
    const { name, tmp, manager } = await fresh('');
    const { builds, onBuild } = buildRecorder();
    const plan: JsPlanReport = await apvm.installBuild(
      manager,
      { sites: ['shop'] },
      { ...BACKWPUP_FREE, variants: ['free'], dryRun: true, buildTimeoutMs: 7_200_000, buildStepTimeoutMs: 1500 },
      undefined,
      onBuild,
    );
    expect(plan).toMatchObject({ operation: 'install', dryRun: true, ok: true, packages: [] });
    expect(readFileSync(plan.log!, 'utf8')).toContain('version - no-cache no build-timeout 2 h build-step-timeout 1500 ms\n');
    await settle();
    expect(builds).toStrictEqual([]);
    expect(existsSync(cacheDir)).toBe(false);
    expect(changes(name)).toStrictEqual([]);
    expect(readdirSync(tmp)).toStrictEqual([]);
  }, PLAN_CALL_WORST_MS);

  it('a build stopped at a time limit rejects with BuildTimedOut, naming the option to raise, no site changed', async () => {
    const { name, tmp, manager } = await fresh('');
    // Offline: a local repository, approved. 1 ms ends its build at once.
    const { repoPath } = await commitRepo('time-limit-repo');
    const local = { project: 'backwpup', gitRef: 'HEAD', variants: ['free'], repoPath, trustFork: true };
    for (const option of ['buildTimeoutMs', 'buildStepTimeoutMs'] as const) {
      const stopped = (await rejection(
        apvm.installBuild(manager, { sites: ['shop'] }, { ...local, [option]: 1 }),
      )) as { code?: string; message: string; log?: string; timeoutMs?: number; step?: string | null };
      expect(stopped.code, option).toBe('BuildTimedOut');
      expect(stopped.timeoutMs, option).toBe(1);
      // Which step was stopped depends on the machine.
      if (option === 'buildTimeoutMs') expect(stopped.step).toBeNull();
      else expect(stopped.step).toEqual(expect.any(String));
      const hint = `. To give it longer, raise the option \`${option}\` (milliseconds) of \`installBuild()\``;
      expect(stopped.message.endsWith(hint), stopped.message).toBe(true);
      expect(lastLine(stopped.log!)).toBe(`failed: build_timed_out: ${stopped.message}`);
    }
    await settle();
    expect(changes(name)).toStrictEqual([]);
    expect(lab.wpPlugins(name)).toBe('');
    expect(readdirSync(tmp)).toStrictEqual([]);
  }, 2 * PLAN_CALL_WORST_MS);

  it('a repoPath build rejects when the build opens the repository (unusable: InvalidArg; no origin: LocalRepoNotTrusted), no site changed', async () => {
    // A site with steps, so the call plans, then builds: offline, as a local build needs no network.
    const { name, tmp, manager } = await fresh('');
    const shop = { sites: ['shop'] };
    const local = { project: 'backwpup', gitRef: 'HEAD', variants: ['free'] };

    // Absolute, but no repository there.
    const unusable = (await rejection(
      apvm.installBuild(manager, shop, { ...local, repoPath: lab.path('no-such-repo') }),
    )) as { code?: string; message: string; log?: string };
    expect(unusable.code).toBe('InvalidArg');
    expect(unusable.message).toMatch(/^Local repository '/);
    expect(lastLine(unusable.log!)).toBe(`failed: invalid_input: ${unusable.message}`);

    // A repository with a commit but no `origin`: untrusted, rejected before anything is cloned or run.
    const { repoPath, head } = await commitRepo('no-origin-repo');
    const untrusted = (await rejection(apvm.installBuild(manager, shop, { ...local, repoPath }))) as {
      code?: string;
      message: string;
      log?: string;
      reason?: string;
      commit?: string;
      origin?: string | null;
    };
    expect(untrusted.code).toBe('LocalRepoNotTrusted');
    expect(untrusted).toMatchObject({ reason: 'noOrigin', commit: head, origin: null });
    expect(untrusted.message).toContain('retry `installBuild()` with `approvedForkCommit`');
    expect(lastLine(untrusted.log!)).toBe(`failed: not_approved: ${untrusted.message}`);

    await settle();
    expect(existsSync(cacheDir)).toBe(false);
    expect(changes(name)).toStrictEqual([]);
    expect(lab.wpPlugins(name)).toBe('');
    expect(readdirSync(tmp)).toStrictEqual([]);
  }, 2 * PLAN_CALL_WORST_MS);

  it('a plan no site acts on (skip, fail) resolves with build null and builds nothing', async () => {
    const { name, tmp, manager } = await fresh('backwpup active\n');
    const shop = { sites: ['shop'] };
    const { builds, onBuild } = buildRecorder();
    // `skip`: skipped on purpose, ok; the empty run's events are sent.
    const { events, onEvent } = recorder();
    const skipped = asResult(
      await apvm.installBuild(manager, shop, { ...BACKWPUP_FREE, variants: ['free'], ifInstalled: JsIfInstalled.Skip, dryRun: false }, onEvent, onBuild),
    );
    expect(skipped.build).toBeNull();
    expect(skipped.report).toMatchObject({ operation: 'install', dryRun: false, ok: true, filesChanged: false, packages: [] });
    expect(skipped.report.sites[0].items[0]).toMatchObject({ plugin: 'backwpup', outcome: 'skipped', code: null });
    await settle();
    expect(events.at(-2)).toMatchObject({ type: 'run_started', sites: [] });
    expect(events.at(-1)).toMatchObject({ type: 'run_finished', done: 0, failed: 0 });
    // Default `fail`: blocked, not ok, still nothing built.
    const blocked = asResult(await apvm.installBuild(manager, shop, { ...BACKWPUP_FREE, variants: ['free'] }, undefined, onBuild));
    expect(blocked.build).toBeNull();
    expect(blocked.report.ok).toBe(false);
    expect(blocked.report.sites[0].items[0]).toMatchObject({ outcome: 'blocked', code: 'already_installed' });
    await settle();
    expect(builds).toStrictEqual([]);
    expect(existsSync(cacheDir)).toBe(false);
    expect(changes(name)).toStrictEqual([]);
    expect(lab.wpPlugins(name)).toBe('backwpup active\n');
    expect(readdirSync(tmp)).toStrictEqual([]);
  }, 2 * PLAN_CALL_WORST_MS);
});

// ── Gated E2E: a real build installed on the E2E harness ─────────────────────

/** The harness script (tests/e2e/sites/harness.sh). */
const HARNESS = join(dirname(fileURLToPath(import.meta.url)), '..', 'tests', 'e2e', 'sites', 'harness.sh');

/** The sites the E2E changes (group `qa`). */
const E2E_SITES = ['single', 'ftpsite'];

/** The GitHub token the private BackWPup releases need. */
const token = process.env.GITHUB_TOKEN ?? process.env.GH_TOKEN;

/** Whether the network build E2E runs: the harness is up (its env eval'd), APVM_E2E_BUILD=1 and a token. */
const e2e = process.env.APVM_E2E_SITES === '1' && process.env.APVM_E2E_BUILD === '1' && token !== undefined;

/**
 * The E2E's budget: a release download (a few MB) plus three calls over
 * real SSH on two sites (the CLI's equivalent took about a minute).
 */
const E2E_TIMEOUT_MS = 10 * 60_000;

/** Restore the E2E sites to their snapshot (`harness.sh reset`). */
function resetSites(): void {
  const reset = spawnSync(HARNESS, ['reset', ...E2E_SITES], { stdio: 'inherit' });
  if (reset.status !== 0) throw new Error(`harness.sh reset failed (${reset.status})`);
}

/** The harness variable `name` (set by `harness.sh env`). */
function harnessEnv(name: string): string {
  const value = process.env[name];
  if (!value) throw new Error(`${name} is not set`);
  return value;
}

/**
 * An instance with the token and a manager over the harness's server
 * `deploy` holding `sites` and `groups`, everything (inventory, known_hosts
 * copy, cache, logs) in `scratch`.
 */
async function harnessApvm(
  scratch: string,
  sites: object[],
  groups: object[] = [],
): Promise<{ apvm: Apvm; manager: SiteManager }> {
  const knownHosts = join(scratch, 'known_hosts');
  copyFileSync(harnessEnv('APVM_E2E_KNOWN_HOSTS'), knownHosts);
  const sshConfig = join(scratch, 'ssh_config');
  await writeFile(sshConfig, '', { mode: 0o600 });
  const inventory = join(scratch, 'inventory.json');
  const doc = {
    version: 1,
    defaults: {
      ssh: {
        port: Number(harnessEnv('APVM_E2E_SSH_PORT')),
        identity_file: harnessEnv('APVM_E2E_SSH_KEY'),
        known_hosts_file: knownHosts,
        ssh_config_file: sshConfig,
        multiplex: false,
      },
    },
    servers: [{ id: 'deploy', host: harnessEnv('APVM_E2E_SSH_HOST'), ssh: { user: 'deploy' } }],
    sites,
    groups,
  };
  await writeFile(inventory, JSON.stringify(doc, null, 2), { mode: 0o600 });
  const saved = process.env.APVM_CACHE_DIR;
  process.env.APVM_CACHE_DIR = join(scratch, 'cache');
  const apvm = await Apvm.create({ githubToken: token });
  process.env.APVM_CACHE_DIR = saved;
  const manager = apvm.sites({ inventory, controlDir: join(scratch, 'mux'), logDir: join(scratch, 'logs') });
  return { apvm, manager };
}

describe.skipIf(!e2e)('apvm.installBuild (E2E harness, network build)', () => {
  let scratch = '';

  beforeAll(() => resetSites());

  afterAll(async () => {
    resetSites();
    if (scratch) await removeBestEffort(scratch, 'sites-install-build.test e2e');
  });

  it('installs a BackWPup release on both sites, then a skip rerun builds nothing', async () => {
    scratch = realpathSync(await mkdtemp(join(tmpdir(), 'apvm-napi-install-build-e2e-')));
    const { apvm, manager } = await harnessApvm(
      scratch,
      [
        { id: 'single', server: 'deploy', path: '/var/www/single', url: 'http://single.test' },
        { id: 'ftpsite', server: 'deploy', path: '/home/ftpuser/public_html', url: 'http://ftpsite.test' },
      ],
      [{ id: 'qa', sites: E2E_SITES }],
    );
    const qa = { groups: ['qa'] };
    const source = { project: 'backwpup', gitRef: 'release:latest-stable', variants: ['free'] };
    // Dry run: the plan; nothing built or changed.
    const { builds, onBuild } = buildRecorder();
    const plan = await apvm.installBuild(manager, qa, { ...source, activate: true, dryRun: true }, undefined, onBuild);
    expect(plan.sites.map((s) => [s.site, s.items.map((i) => [i.plugin, i.now.status, i.disposition])])).toStrictEqual([
      ['single', [['backwpup', 'absent', 'act']]],
      ['ftpsite', [['backwpup', 'absent', 'act']]],
    ]);
    await settle();
    expect(builds).toStrictEqual([]);
    // Applied: downloaded once, installed and activated on both sites.
    const result = asResult(await apvm.installBuild(manager, qa, { ...source, activate: true }, undefined, onBuild));
    expect(result.report.ok).toBe(true);
    expect(result.report.sites.map((s) => [s.site, s.items.map((i) => [i.plugin, i.outcome])])).toStrictEqual([
      ['single', [['backwpup', 'done']]],
      ['ftpsite', [['backwpup', 'done']]],
    ]);
    expect(result.report.packages.map((p) => p.plugin)).toStrictEqual(['backwpup']);
    expect(result.build).not.toBeNull();
    expect(result.build!.fromCache).toBe(false);
    expect(result.build!.resolvedRef.source.type).toBe('release');
    await settle();
    expect(builds.map((e) => e.type)).toContain('build_succeeded');
    for (const site of E2E_SITES) expect(await manager.isActive(site, 'backwpup'), site).toBe(true);
    // Installed everywhere, `skip`: no site runs a step, nothing built.
    const again = asResult(await apvm.installBuild(manager, qa, { ...source, ifInstalled: JsIfInstalled.Skip }));
    expect(again.build).toBeNull();
    expect(again.report.sites.flatMap((s) => s.items.map((i) => i.outcome))).toStrictEqual(['skipped', 'skipped']);
  }, E2E_TIMEOUT_MS);
});

// ── Gated E2E: a bind-added reason on the harness's multisite ───────────────

/** Restore `multi` to its snapshot (`harness.sh reset multi`). */
function resetMulti(): void {
  const reset = spawnSync(HARNESS, ['reset', 'multi'], { stdio: 'inherit' });
  if (reset.status !== 0) throw new Error(`harness.sh reset multi failed (${reset.status})`);
}

/** Run `command` as root on the harness's target; it must succeed. Its trimmed stdout. */
function root(command: string): string {
  const out = spawnSync('ssh', ['-F', harnessEnv('APVM_E2E_SSH_CONFIG'), 'apvm-e2e-root', command], { encoding: 'utf8' });
  if (out.status !== 0) throw new Error(`${command}: ${out.stderr}`);
  return out.stdout.trim();
}

/** WP-CLI on `multi` as its owner, for setup and checks. */
const MULTI_WP = 'cd / && sudo -u www-data wp --path=/var/www/multi --skip-plugins --skip-themes';

/** BackWPup's status and version on `multi`. */
function multiBackwpup(): [string, string] {
  const field = (name: string): string => root(`${MULTI_WP} plugin get backwpup --field=${name}`);
  return [field('status'), field('version')];
}

describe.skipIf(!e2e)('apvm.installBuild (E2E harness, multisite, network build)', () => {
  let scratch = '';

  beforeAll(() => resetMulti());

  afterAll(async () => {
    resetMulti();
    if (scratch) await removeBestEffort(scratch, 'sites-install-build.test multisite e2e');
  });

  it('rejects ConfirmationRequired when the built package re-activates network-wide, applies with allowBindConfirmations', async () => {
    // BackWPup 1.0.0 (not network-only) active on the main site alone: only
    // the release's own header (`Network: true`) makes the reinstall restore
    // it network-wide, so the plan cannot show it before the build.
    root(
      "cd /var/www/multi/wp-content/plugins && mkdir backwpup && printf '<?php\\n/*\\nPlugin Name: backwpup\\nVersion: 1.0.0\\n*/\\n' > backwpup/backwpup.php && chown -R www-data:www-data backwpup",
    );
    root(`${MULTI_WP} plugin activate backwpup`);
    expect(multiBackwpup()).toStrictEqual(['active', '1.0.0']);
    scratch = realpathSync(await mkdtemp(join(tmpdir(), 'apvm-napi-install-build-multi-')));
    const { apvm, manager } = await harnessApvm(scratch, [
      { id: 'multi', server: 'deploy', path: '/var/www/multi', url: 'http://multi.test' },
    ]);
    const multi = { sites: ['multi'] };
    const source = { project: 'backwpup', gitRef: 'release:latest-stable', variants: ['free'], ifInstalled: JsIfInstalled.Reinstall };
    // Built, bound, refused before the apply: nothing changed, the run log noted.
    const { builds, onBuild } = buildRecorder();
    const error = (await rejection(apvm.installBuild(manager, multi, source, undefined, onBuild))) as {
      code?: string;
      message: string;
      log?: string;
    };
    expect(error.code).toBe('ConfirmationRequired');
    expect(error.message).toContain("site 'multi' re-activates 'backwpup' network-wide");
    expect(error.message).toMatch(/; nothing was changed\. Pass `allowBindConfirmations: true` to apply it$/);
    expect(typeof error.log).toBe('string');
    expect(readFileSync(error.log!, 'utf8')).toContain(`failed: confirmation_required: ${error.message}`);
    await settle();
    expect(builds.map((e) => e.type)).toContain('build_succeeded');
    expect(multiBackwpup()).toStrictEqual(['active', '1.0.0']);
    // Allowed: reinstalled from the release, re-activated network-wide.
    const result = asResult(await apvm.installBuild(manager, multi, { ...source, allowBindConfirmations: true }));
    expect(result.report.ok).toBe(true);
    expect(result.report.sites[0].items.map((i) => [i.plugin, i.outcome])).toStrictEqual([['backwpup', 'done']]);
    expect(result.build).not.toBeNull();
    const [status, version] = multiBackwpup();
    expect(status).toBe('active-network');
    expect(version).not.toBe('1.0.0');
  }, E2E_TIMEOUT_MS);
});
