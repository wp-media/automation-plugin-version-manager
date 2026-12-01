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
// make it again). The build itself needs the network: the gated E2E at the
// end (APVM_E2E_BUILD=1 with the E2E harness and a GitHub token).
//
// The ConfirmationRequired path (a reason binding adds, network_restore) is
// unreachable until multisite mutations open (P10.2), and napi has no hook to
// inject a build: it is unit-tested in Rust (sites_install_build/tests.rs).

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

  it('rejects bad input (InvalidArg) and a variant conflict (VariantConflict) before any build, connection or log', async () => {
    // Every ssh call this server gets is logged: there must be none.
    const sshLog = lab.path('refusals-ssh.log');
    await lab.sshConfig('ssh_config_logged', `#fake-ssh: log ${sshLog}\n`);
    const logged = { id: 'logged', host: 'logged.test', ssh: { ssh_config_file: lab.path('ssh_config_logged') } };
    const { name, tmp, logDir, manager } = await fresh('', 'logged', [logged]);
    const shop = { sites: ['shop'] };
    const { builds, onBuild } = buildRecorder();
    const ok = { ...BACKWPUP_FREE, variants: [...BACKWPUP_FREE.variants] };
    // Each call starts only when awaited: a rejection never waits unhandled.
    const refused: [string, string, () => Promise<unknown>, RegExp][] = [
      ['no sites', 'InvalidArg', () => apvm.installBuild(undefined as never, shop, ok), /^apvm\.installBuild\(\): `sites` is required$/],
      ['sites not a manager', 'InvalidArg', () => apvm.installBuild({} as never, shop, ok), /`sites` must be a SiteManager .*got an object$/],
      ['no options', 'InvalidArg', () => apvm.installBuild(manager, shop, undefined as never), /^apvm\.installBuild\(\): `options` is required$/],
      ['no project', 'InvalidArg', () => apvm.installBuild(manager, shop, { gitRef: 'develop' } as never), /`options\.project` is required$/],
      ['no gitRef', 'InvalidArg', () => apvm.installBuild(manager, shop, { project: 'imagify' } as never), /`options\.gitRef` is required$/],
      ['empty gitRef', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, gitRef: '' }), /`options\.gitRef` must not be empty$/],
      ['empty version', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, version: '' }), /`options\.version` must not be empty$/],
      ['zips (install()’s)', 'InvalidArg', () => apvm.installBuild(manager, shop, { ...ok, zips: ['a.zip'] } as never), /^apvm\.installBuild\(\): unknown field `options\.zips` \(expected ifInstalled, activate, network, keepSiblings, healthCheck, allowFileMods, dryRun, lockWaitSecs, project, gitRef, variants, version, noCache, allowBindConfirmations\)$/],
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

describe.skipIf(!e2e)('apvm.installBuild (E2E harness, network build)', () => {
  let scratch = '';

  beforeAll(() => resetSites());

  afterAll(async () => {
    resetSites();
    if (scratch) await removeBestEffort(scratch, 'sites-install-build.test e2e');
  });

  it('installs a BackWPup release on both sites, then a skip rerun builds nothing', async () => {
    const env = (name: string): string => {
      const value = process.env[name];
      if (!value) throw new Error(`${name} is not set`);
      return value;
    };
    scratch = realpathSync(await mkdtemp(join(tmpdir(), 'apvm-napi-install-build-e2e-')));
    const knownHosts = join(scratch, 'known_hosts');
    copyFileSync(env('APVM_E2E_KNOWN_HOSTS'), knownHosts);
    const sshConfig = join(scratch, 'ssh_config');
    await writeFile(sshConfig, '', { mode: 0o600 });
    const inventory = join(scratch, 'inventory.json');
    const doc = {
      version: 1,
      defaults: {
        ssh: {
          port: Number(env('APVM_E2E_SSH_PORT')),
          identity_file: env('APVM_E2E_SSH_KEY'),
          known_hosts_file: knownHosts,
          ssh_config_file: sshConfig,
          multiplex: false,
        },
      },
      servers: [{ id: 'deploy', host: env('APVM_E2E_SSH_HOST'), ssh: { user: 'deploy' } }],
      sites: [
        { id: 'single', server: 'deploy', path: '/var/www/single', url: 'http://single.test' },
        { id: 'ftpsite', server: 'deploy', path: '/home/ftpuser/public_html', url: 'http://ftpsite.test' },
      ],
      groups: [{ id: 'qa', sites: E2E_SITES }],
    };
    await writeFile(inventory, JSON.stringify(doc, null, 2), { mode: 0o600 });
    const saved = process.env.APVM_CACHE_DIR;
    process.env.APVM_CACHE_DIR = join(scratch, 'cache');
    const apvm = await Apvm.create({ githubToken: token });
    process.env.APVM_CACHE_DIR = saved;
    const manager = apvm.sites({ inventory, controlDir: join(scratch, 'mux'), logDir: join(scratch, 'logs') });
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
