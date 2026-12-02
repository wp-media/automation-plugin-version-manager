import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { JsExpectedState, SiteManager } from '../index.js';
import type { JsPlanReport, JsReport } from '../index.js';
import { existsSync, readdirSync, realpathSync } from 'node:fs';
import { chmod, mkdir, writeFile } from 'node:fs/promises';
import { basename, join } from 'node:path';
import { removeBestEffort } from './cleanup.js';
import { CLEAN_EXIT, exitOf, PROCESS_PRELUDE, runStrictNode, stopAll } from './processes.js';
import { FAKES, isRunLogOf, LAB_CALL_WORST_MS, Lab, missingTool, recorder, rejection, settle } from './sites-lab.js';

// SiteManager's lifecycle methods (plan §11, P7.5), hermetically: each test
// gets its own site (a WordPress root whose plugins are fake-wp's `plugins`
// state, with folders on disk for the ownership checks) and its own site
// lock directory (`remote_tmp_dir`). The lab: ./sites-lab.ts.

/**
 * One lifecycle call: probe, read, lock, the actions (sibling switch,
 * ownership repairs), a health check and release, about three read calls'
 * worth of fake-ssh calls. Measured with an endpoint scanner checking every
 * exec: up to ~34 s per call (three took 100.8 s).
 */
const APPLY_CALL_WORST_MS = 3 * LAB_CALL_WORST_MS;

/** A test of up to three lifecycle calls, or of up to five reads (`status`). */
const LIFECYCLE_TEST_TIMEOUT_MS = 3 * APPLY_CALL_WORST_MS;

/** How long the process.exit() child may run (it waits up to 45 s for the activation to start). */
const STALL_CHILD_TIMEOUT_MS = 60_000;

/** The plan a dry run resolves with. */
function asPlan(report: JsPlanReport | JsReport): JsPlanReport {
  if (!report.dryRun) throw new Error('expected a plan');
  return report;
}

/** The result an applied run resolves with. */
function asResult(report: JsPlanReport | JsReport): JsReport {
  if (report.dryRun) throw new Error('expected a result');
  return report;
}

describe.skipIf(process.platform === 'win32' || missingTool !== undefined)('SiteManager lifecycle', () => {
  let lab: Lab;
  let control = '';
  let sites = 0;

  beforeAll(async () => {
    lab = await Lab.create('apvm-napi-lifecycle-');
    await lab.sshConfig('refused', '#fake-ssh: fail refused\n');
    control = lab.path('mux');
  });

  afterAll(async () => {
    if (lab) await removeBestEffort(lab.base, 'sites-lifecycle.test');
  });

  /**
   * A fresh site holding `plugins` (`SLUG STATUS` lines) with its own lock
   * directory, an inventory of it (as site `shop`, with `record`'s fields,
   * plus `down`: refused), and a manager logging into its own directory.
   */
  async function fresh(
    plugins: string,
    facts: object = {},
    server = 'lab',
    servers: object[] = [],
    record: object = {},
  ): Promise<{ name: string; tmp: string; logDir: string; manager: SiteManager; inventory: string }> {
    sites += 1;
    const name = `site${sites}`;
    await lab.lifecycleSite(name, plugins, facts);
    const tmp = lab.path(`${name}-tmp`);
    await mkdir(tmp);
    await chmod(tmp, 0o700);
    const inventory = await lab.inventory(
      [
        lab.site('shop', name, server, { remote_tmp_dir: tmp, ...record }),
        lab.site('down', name, 'down', { remote_tmp_dir: tmp }),
      ],
      `${name}.json`,
      realpathSync(join(FAKES, 'fake-ssh')),
      servers,
      [],
    );
    const logDir = lab.path(`${name}-logs`);
    const manager = SiteManager.create({ inventory, controlDir: control, logDir });
    return { name, tmp, logDir, manager, inventory };
  }

  /** The `wp plugin <verb>` calls the site saw, in order. */
  function mutations(name: string): string[] {
    const verbs = ['activate', 'deactivate', 'uninstall', 'delete'];
    return lab.wpCalls(name).filter((call) => verbs.some((verb) => call.startsWith(`plugin ${verb} `)));
  }

  it('activate() plans with dryRun, then switches the sibling off, activates and boots', async () => {
    const { name, tmp, logDir, manager } = await fresh('backwpup active\nbackwpup-pro inactive\n');
    const before = lab.wpPlugins(name);
    // A dry run: the plan, nothing changed.
    const plan = asPlan(await manager.activate({ sites: ['shop'] }, { slugs: ['backwpup-pro'] }, { dryRun: true }));
    expect(plan.operation).toBe('activate');
    expect(plan.ok).toBe(true);
    expect(plan.failed).toStrictEqual([]);
    const planned = plan.sites[0];
    expect(planned.site).toBe('shop');
    expect(planned.wpUser).toStrictEqual({ id: 1, login: 'admin', source: 'picked' });
    const item = planned.items[0];
    expect(item).toMatchObject({
      plugin: 'backwpup-pro',
      now: expect.objectContaining({ status: 'inactive', version: '1.0' }),
      disposition: 'act',
      code: null,
      message: null,
    });
    expect(item.steps.map((s) => [s.action, s.plugin, s.network, s.subsite, s.text])).toStrictEqual([
      ['switch_off', 'backwpup', false, null, 'switch off backwpup'],
      ['activate', 'backwpup-pro', false, null, 'activate'],
      ['boot_check', 'backwpup-pro', false, null, 'boot check'],
    ]);
    expect(item.notes.map((n) => n.kind)).toStrictEqual(['switch']);
    expect(plan.log!.endsWith('-activate.log')).toBe(true);
    expect(lab.wpPlugins(name)).toBe(before);
    expect(mutations(name)).toStrictEqual([]);
    // Applied (no confirmation: the call is the intent).
    const { events, onEvent } = recorder();
    const result = asResult(await manager.activate({ sites: ['shop'] }, { slugs: ['backwpup-pro'] }, null, onEvent));
    expect(result).toMatchObject({ operation: 'activate', ok: true, filesChanged: false });
    const site = result.sites[0];
    expect(site).toMatchObject({ site: 'shop', ok: true, filesChanged: false, error: null, warnings: [] });
    expect(site.wpUser).toStrictEqual({ id: 1, login: 'admin', source: 'picked' });
    const done = site.items[0];
    expect(done).toMatchObject({
      plugin: 'backwpup-pro',
      outcome: 'done',
      code: null,
      failure: null,
      switchedOff: [],
      ownership: null,
    });
    expect(done.stepsDone.map((s) => [s.step, s.action, s.plugin])).toStrictEqual([
      [0, 'switch_off', 'backwpup'],
      [1, 'activate', 'backwpup-pro'],
      [2, 'boot_check', 'backwpup-pro'],
    ]);
    expect(done.stepsDone[1].command).toMatch(/wp plugin activate backwpup-pro/);
    expect(done.notes.map((n) => n.kind)).toStrictEqual(['switch']);
    expect(lab.wpPlugins(name)).toBe('backwpup inactive\nbackwpup-pro active\n');
    expect(mutations(name)).toStrictEqual(['plugin deactivate backwpup', 'plugin activate backwpup-pro']);
    expect(existsSync(lab.lockDir(name, tmp))).toBe(false); // released
    // Each run kept its own log (a same-second second run's is `-activate-2.log`).
    const logs = [basename(plan.log!), basename(result.log!)];
    expect(new Set(logs).size).toBe(2);
    expect(logs.every((f) => isRunLogOf(f, 'activate'))).toBe(true);
    expect(readdirSync(logDir).sort()).toStrictEqual(logs.sort());
    await settle();
    expect(events[0].type).toBe('run_started');
    expect(events.at(-1)?.type).toBe('run_finished');
    expect(events).toContainEqual(expect.objectContaining({ type: 'site_finished', site: 'shop', ok: true }));
    expect(events.filter((e) => e.type === 'command').map((e) => e.command!.command)).toContain(
      'wp plugin activate backwpup-pro',
    );
    // Again: nothing to do.
    const again = asResult(await manager.activate({ sites: ['shop'] }, { slugs: ['backwpup-pro'] }));
    expect(again.sites[0].items[0].outcome).toBe('no-op');
  }, LIFECYCLE_TEST_TIMEOUT_MS);

  it('activate() keeps a sibling with keepSiblings and reports a failed boot with its code', async () => {
    const { name, manager } = await fresh('backwpup active\nbackwpup-pro inactive\nhello inactive\n');
    const kept = asResult(
      await manager.activate({ sites: ['shop'] }, { slugs: ['backwpup-pro'] }, { keepSiblings: true, healthCheck: false }),
    );
    const item = kept.sites[0].items[0];
    expect(item.outcome).toBe('done');
    expect(item.stepsDone.map((s) => s.action)).toStrictEqual(['activate']); // no switch, no boot check
    expect(item.notes.map((n) => n.kind)).toStrictEqual(['sibling_stays_active']);
    expect(lab.wpPlugins(name)).toBe('backwpup active\nbackwpup-pro active\nhello inactive\n');
    // WordPress no longer boots after the activation: failed, left active.
    await writeFile(lab.path(`${name}/.fake-wp/boot-fails`), '');
    const broken = asResult(await manager.activate({ sites: ['shop'] }, { slugs: ['hello'] }));
    expect(broken.ok).toBe(false);
    const hello = broken.sites[0].items[0];
    expect(hello).toMatchObject({ outcome: 'failed', code: 'health_check_failed' });
    expect(hello.stepsDone.map((s) => s.action)).toStrictEqual(['activate']);
    expect(hello.failure).toMatchObject({ step: 1, action: 'boot_check', plugin: 'hello' });
    // deactivate({ noLoad }) recovers it without loading it; an absent plugin is skipped.
    const recovered = asResult(
      await manager.deactivate({ sites: ['shop'] }, { slugs: ['hello', 'missing'] }, { noLoad: true }),
    );
    expect(recovered.ok).toBe(true);
    expect(recovered.sites[0].items.map((i) => [i.plugin, i.outcome])).toStrictEqual([
      ['hello', 'done'],
      ['missing', 'skipped'],
    ]);
    expect(lab.wpCalls(name)).toContain('plugin deactivate hello --skip-plugins=hello');
  }, LIFECYCLE_TEST_TIMEOUT_MS);

  it('uninstall() deactivates first, then removes; filesChanged says so', async () => {
    const { name, manager } = await fresh('akismet active\nhello inactive\n');
    const plan = asPlan(await manager.uninstall({ sites: ['shop'] }, { slugs: ['akismet'] }, { dryRun: true }));
    // The site's ownership policy (`mirror`, the default) repairs before a removal.
    expect(plan.sites[0].items[0].steps.map((s) => s.action)).toStrictEqual([
      'deactivate',
      'repair_ownership',
      'uninstall',
    ]);
    const result = asResult(await manager.uninstall({ sites: ['shop'] }, { slugs: ['akismet'] }));
    expect(result).toMatchObject({ operation: 'uninstall', ok: true, filesChanged: true });
    const item = result.sites[0].items[0];
    expect(item.outcome).toBe('done');
    expect(item.stepsDone.map((s) => s.action)).toStrictEqual(['deactivate', 'uninstall']);
    expect(item.ownership).toMatchObject({ commands: [], repairs: [] });
    expect(item.ownership!.findings.owner).toMatchObject({ count: 0, error: null, unsupported: false });
    expect(lab.wpPlugins(name)).toBe('hello inactive\n');
    expect(mutations(name)).toStrictEqual(['plugin deactivate akismet', 'plugin uninstall akismet']);
  }, LIFECYCLE_TEST_TIMEOUT_MS);

  it('reset() keeps the files and activates again; deletePlugins() needs allowFileMods under DISALLOW_FILE_MODS', async () => {
    const { name, manager } = await fresh('akismet active\nhello inactive\n');
    const reset = asResult(await manager.reset({ sites: ['shop'] }, { slugs: ['akismet'] }, { activate: true }));
    expect(reset.operation).toBe('reset');
    const item = reset.sites[0].items[0];
    expect(item.outcome).toBe('done');
    expect(item.stepsDone.map((s) => s.action)).toStrictEqual([
      'deactivate',
      'reset',
      'reactivate',
      'boot_check',
    ]);
    expect(lab.wpCalls(name)).toContain('plugin uninstall akismet --skip-delete');
    expect(lab.wpPlugins(name)).toBe('akismet active\nhello inactive\n');

    const locked = await fresh('hello inactive\n', { disallow_file_mods: true });
    const blocked = asResult(await locked.manager.deletePlugins({ sites: ['shop'] }, { slugs: ['hello'] }));
    expect(blocked.ok).toBe(false);
    expect(blocked.sites[0].items[0]).toMatchObject({ outcome: 'blocked', code: 'file_mods_disallowed' });
    expect(lab.wpPlugins(locked.name)).toBe('hello inactive\n');
    const deleted = asResult(
      await locked.manager.deletePlugins({ sites: ['shop'] }, { slugs: ['hello'] }, { allowFileMods: true }),
    );
    expect(deleted).toMatchObject({ operation: 'delete', ok: true, filesChanged: true });
    expect(deleted.sites[0].items[0].stepsDone.map((s) => s.action)).toStrictEqual(['delete']);
    expect(lab.wpPlugins(locked.name)).toBe('');
  }, LIFECYCLE_TEST_TIMEOUT_MS);

  it('ownership() reports missing group bits, and repairs them only with fix', async () => {
    const { name, manager } = await fresh('akismet inactive\n');
    // The plugins directory grants group write: the plugin must too.
    await chmod(lab.path(`${name}/wp-content/plugins`), 0o775);
    const plan = asPlan(await manager.ownership({ sites: ['shop'] }, { slugs: ['akismet'] }, { dryRun: true }));
    expect(plan.operation).toBe('ownership');
    expect(plan.sites[0].items[0].steps.map((s) => s.action)).toStrictEqual(['check_ownership']);
    const checked = asResult(await manager.ownership({ sites: ['shop'] }, { slugs: ['akismet'] }));
    expect(checked.ok).toBe(false);
    const item = checked.sites[0].items[0];
    expect(item).toMatchObject({ outcome: 'failed', code: 'ownership_unfixable' });
    const ownership = item.ownership!;
    expect(ownership.entry).toBe(lab.path(`${name}/wp-content/plugins/akismet`));
    expect(ownership.expected).toMatchObject({ uid: process.getuid!(), gid: process.getgid!(), dirBits: '0070', fileBits: '0060' });
    expect(ownership.findings.dirs).toMatchObject({ count: 1 });
    expect(ownership.findings.files).toMatchObject({ count: 1 });
    expect(ownership.repairs).toStrictEqual([]);
    // What an administrator could run (apvm repairs it itself with `fix`).
    expect(ownership.commands).toHaveLength(2);
    expect(item.failure).toMatchObject({ step: 0, action: 'check_ownership', plugin: 'akismet' });
    const fixed = asResult(await manager.ownership({ sites: ['shop'] }, { slugs: ['akismet'] }, { fix: true }));
    expect(fixed.ok).toBe(true);
    const repaired = fixed.sites[0].items[0];
    expect(repaired.outcome).toBe('done');
    // Directories, then files: each `chmod g+…` as the identity, re-checked.
    expect(repaired.ownership!.repairs.map((r) => [r.rung, r.exitCode, r.error])).toStrictEqual([
      ['chmod', 0, null],
      ['chmod', 0, null],
    ]);
    expect(repaired.ownership!.commands).toStrictEqual([]);
    expect(repaired.ownership!.findings.dirs).toMatchObject({ count: 0 });
  }, LIFECYCLE_TEST_TIMEOUT_MS);

  it('status({ ownership: true }) is met, not met or undetermined, with the check', async () => {
    const { name, manager } = await fresh('akismet active\n');
    const shop = { sites: ['shop'] };
    const akismet = { slugs: ['akismet'] };
    // The plugin has every bit its plugins directory grants: met.
    const met = await manager.status(shop, akismet, { ownership: true });
    expect(met).toMatchObject({ verdict: 'met', ok: true });
    expect(met.rows[0]).toMatchObject({ plugin: 'akismet', check: 'met', code: null });
    expect(met.rows[0].ownership).toMatchObject({
      entry: lab.path(`${name}/wp-content/plugins/akismet`),
      commands: [],
      repairs: [],
      repairAllowed: false,
      mirrorRoot: false,
      precaution: null,
    });
    // The directory grants group write: the plugin lacks it, not met.
    await chmod(lab.path(`${name}/wp-content/plugins`), 0o775);
    const notMet = await manager.status(shop, akismet, { ownership: true, expect: JsExpectedState.Active });
    expect(notMet).toMatchObject({ verdict: 'not_met', ok: false });
    const row = notMet.rows[0];
    expect(row).toMatchObject({ check: 'not_met', code: 'expectation_not_met' });
    expect(row.message).toMatch(/^ownership: /);
    expect(row.ownership!.findings.dirs).toMatchObject({ count: 1 });
    expect(row.ownership!.commands).toHaveLength(2);
    expect(row.ownership!.precaution).toMatch(/^apvm never runs these as root; review them/);
    // Nothing is repaired, and without `ownership` nothing is checked.
    const plain = await manager.status(shop, akismet, { expect: JsExpectedState.Active });
    expect(plain.verdict).toBe('met');
    expect(plain.rows[0].ownership).toBeNull();
    // A site whose ownership policy is off: undetermined, never met.
    const off = await fresh('akismet active\n', {}, 'lab', [], { ownership: 'off' });
    const unknown = await off.manager.status(shop, akismet, { ownership: true });
    expect(unknown.verdict).toBe('undetermined');
    expect(unknown.rows[0]).toMatchObject({ check: 'undetermined', code: 'undetermined', ownership: null });
    expect(unknown.rows[0].message).toMatch(/^ownership not checked: .*policy is off/);
    // An absent plugin has no files to check: refused before any site.
    const refused = await rejection(manager.status(shop, akismet, { ownership: true, expect: JsExpectedState.Absent }));
    expect(refused.code).toBe('InvalidArg');
    expect(refused.message).toMatch(/ownership/);
  }, LIFECYCLE_TEST_TIMEOUT_MS);

  it('ownership() on a site whose policy is off skips its items: no lock, no check', async () => {
    const { name, tmp, manager } = await fresh('akismet active\n', {}, 'lab', [], { ownership: 'off' });
    const shop = { sites: ['shop'] };
    const akismet = { slugs: ['akismet'] };
    // A literal `dryRun: true` types the promise as the plan.
    const plan: JsPlanReport = await manager.ownership(shop, akismet, { dryRun: true });
    expect(plan.ok).toBe(true);
    expect(plan.sites[0].items[0]).toMatchObject({
      plugin: 'akismet',
      disposition: 'skipped',
      code: null,
      message: "not checked: the site's ownership policy is off",
      steps: [],
    });
    // Without `dryRun`, the result.
    const result: JsReport = await manager.ownership(shop, akismet, { fix: true });
    expect(result).toMatchObject({ ok: true, filesChanged: false });
    expect(result.sites[0].items[0]).toMatchObject({
      outcome: 'skipped',
      code: null,
      message: "not checked: the site's ownership policy is off",
      ownership: null,
    });
    expect(existsSync(lab.lockDir(name, tmp))).toBe(false);
    expect(lab.wpPlugins(name)).toBe('akismet active\n');
  }, LIFECYCLE_TEST_TIMEOUT_MS);

  it('lockWaitSecs: 0 gives up on a busy site lock at once (site_locked), keeping it', async () => {
    const { name, tmp, manager } = await fresh('akismet active\n');
    // Another run holds the site (the default wait is 60 s).
    const lock = lab.lockDir(name, tmp);
    await mkdir(lock, { mode: 0o700 });
    await writeFile(join(lock, 'holder'), 'token=0123456789abcdef0123456789abcdef\nby=x@y\n');
    const started = Date.now();
    const result = await manager.deactivate({ sites: ['shop'] }, { slugs: ['akismet'] }, { lockWaitSecs: 0 });
    expect(Date.now() - started).toBeLessThan(30_000);
    expect(result.ok).toBe(false);
    expect(result.sites[0].items[0]).toMatchObject({ outcome: 'blocked', code: 'site_locked' });
    expect(existsSync(join(lock, 'holder'))).toBe(true);
    expect(lab.wpPlugins(name)).toBe('akismet active\n');
  }, LIFECYCLE_TEST_TIMEOUT_MS);

  it('an unreachable site fails its preflight alone, in the plan and the result', async () => {
    const { manager } = await fresh('akismet active\n');
    const plan = asPlan(await manager.deactivate({ sites: ['shop', 'down'] }, { slugs: ['akismet'] }, { dryRun: true }));
    expect(plan.ok).toBe(false);
    expect(plan.sites.map((s) => s.site)).toStrictEqual(['shop']);
    expect(plan.failed.map((f) => [f.site, f.code])).toStrictEqual([['down', 'ssh_unreachable']]);
    const result = asResult(await manager.deactivate({ sites: ['shop', 'down'] }, { slugs: ['akismet'] }));
    expect(result.ok).toBe(false);
    expect(result.sites.map((s) => [s.site, s.ok, s.error?.code ?? null])).toStrictEqual([
      ['shop', true, null],
      ['down', false, 'ssh_unreachable'],
    ]);
  }, LIFECYCLE_TEST_TIMEOUT_MS);

  it('rejects bad input with InvalidArg before reaching any site or writing a log', async () => {
    const { name, logDir, manager } = await fresh('akismet active\n');
    const shop = { sites: ['shop'] };
    const akismet = { slugs: ['akismet'] };
    // Each call starts only when awaited: a rejection never waits unhandled.
    const refused: [string, () => Promise<unknown>, RegExp][] = [
      ['no target', () => manager.activate({}, akismet), /name/],
      ['unknown site', () => manager.deactivate({ sites: ['ghost'] }, akismet), /ghost/],
      ['missing plugins', () => manager.uninstall(shop, undefined as never), /^uninstall\(\): `plugins` is required$/],
      ['two selections', () => manager.reset(shop, { slugs: ['a'], project: 'backwpup' }), /^reset\(\): .*exactly one/],
      ['bad slug', () => manager.deletePlugins(shop, { slugs: ['My Plugin'] }), /^deletePlugins\(\): `plugins\.slugs\[0\]`/],
      ['unknown project', () => manager.activate(shop, { project: 'nope' }), /nope/],
      ['another method’s option', () => manager.activate(shop, akismet, { fix: true } as never), /unknown/],
      ['allowFileMods on activate', () => manager.activate(shop, akismet, { allowFileMods: true } as never), /unknown/],
      ['non-boolean dryRun', () => manager.deactivate(shop, akismet, { dryRun: 'yes' } as never), /`options\.dryRun` must be a boolean/],
      ['keepSiblings without activate', () => manager.reset(shop, akismet, { keepSiblings: true }), /needs `activate: true`/],
      ['options not an object', () => manager.ownership(shop, akismet, 5 as never), /object/],
      ['negative lockWaitSecs', () => manager.deactivate(shop, akismet, { lockWaitSecs: -1 }), /`options\.lockWaitSecs` must be a whole number of seconds from 0 to 86400, got -1$/],
      ['fractional lockWaitSecs', () => manager.uninstall(shop, akismet, { lockWaitSecs: 1.5 }), /`options\.lockWaitSecs` must be a whole number of seconds from 0 to 86400, got 1\.5$/],
      ['lockWaitSecs above a day', () => manager.ownership(shop, akismet, { lockWaitSecs: 86_401 }), /`options\.lockWaitSecs` must be a whole number of seconds from 0 to 86400, got 86401$/],
      ['non-number lockWaitSecs', () => manager.activate(shop, akismet, { lockWaitSecs: '5' } as never), /`options\.lockWaitSecs` must be a number/],
      ['non-function onEvent', () => manager.uninstall(shop, akismet, null, 'x' as never), /^uninstall\(\): `onEvent` must be a function/],
    ];
    for (const [label, call, message] of refused) {
      const error = await rejection(call());
      expect(error.code, label).toBe('InvalidArg');
      expect(error.message, label).toMatch(message);
    }
    expect(existsSync(logDir) ? readdirSync(logDir) : []).toStrictEqual([]);
    expect(lab.wpCalls(name)).toStrictEqual([]);
    expect(lab.wpPlugins(name)).toBe('akismet active\n');
  });

  it('process.exit() mid-apply kills the in-flight ssh and leaves the site lock', async () => {
    // A server whose `wp` stalls in `plugin activate` (recording its PID).
    const pidFile = lab.path('wp.pid');
    const stallingWp = lab.path('stalling-wp');
    const fakeWp = realpathSync(join(FAKES, 'fake-wp'));
    await writeFile(
      stallingWp,
      `#!/bin/sh\ncase " $* " in *" plugin activate "*) echo $$ > '${pidFile}'; sleep 30 ;; esac\nexec '${fakeWp}' "$@"\n`,
      { mode: 0o755 },
    );
    await lab.bin('bin-stall', stallingWp);
    await lab.sshConfig('ssh_config_stall', '', 'bin-stall');
    const stall = { id: 'stall', host: 'stall.test', ssh: { ssh_config_file: lab.path('ssh_config_stall') } };
    const { name, tmp, inventory } = await fresh('hello inactive\n', {}, 'stall', [stall]);
    const lock = lab.lockDir(name, tmp);
    // Each remote command takes a fraction of a second over fake-ssh: the
    // activation starts after the plan, the re-probe and the lock.
    const child = runStrictNode(
      `
      ${PROCESS_PRELUDE}
      const { SiteManager } = require(ADDON);
      const { inventory, control, pidFile } = ${JSON.stringify({ inventory, control, pidFile })};
      (async () => {
        SiteManager.create({ inventory, controlDir: control })
          .activate({ sites: ['shop'] }, { slugs: ['hello'] }).catch(() => {});
        let wp = 0;
        for (let i = 0; i < 2250 && !wp; i += 1) {
          const text = fs.existsSync(pidFile) ? fs.readFileSync(pidFile, 'utf8') : '';
          if (text.endsWith('\\n')) wp = Number(text.trim());
          else await sleep(20);
        }
        if (!wp) throw new Error('the activation never started');
        let sleeping = 0;
        for (let i = 0; i < 250 && !sleeping; i += 1) {
          try {
            sleeping = Number(execFileSync('pgrep', ['-P', String(wp), 'sleep'], { encoding: 'utf8' }).trim().split('\\n')[0]);
          } catch {}
          if (!sleeping) await sleep(20);
        }
        fs.writeSync(1, JSON.stringify({ pids: { wp, sleep: sleeping }, before: { wp: running(wp), sleep: running(sleeping) } }));
        process.exit(0);
      })().catch((e) => { console.error(e); process.exitCode = 2; });
    `,
      undefined,
      STALL_CHILD_TIMEOUT_MS,
    );
    expect(exitOf(child)).toStrictEqual(CLEAN_EXIT);
    const { pids, before } = JSON.parse(String(child.stdout)) as {
      pids: Record<'wp' | 'sleep', number>;
      before: Record<'wp' | 'sleep', boolean>;
    };
    const stopped = await stopAll(pids);
    expect(before).toStrictEqual({ wp: true, sleep: true });
    expect(stopped).toStrictEqual({ wp: true, sleep: true });
    // The activation may still have been running: its lock stays until it
    // expires or `apvm site unlock` clears it, and fake-wp never got the
    // activation.
    expect(existsSync(join(lock, 'holder'))).toBe(true);
    expect(lab.wpPlugins(name)).toBe('hello inactive\n');
  }, LIFECYCLE_TEST_TIMEOUT_MS);
});
