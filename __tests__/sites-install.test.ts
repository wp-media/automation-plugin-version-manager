import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { JsIfInstalled, SiteManager } from '../index.js';
import type { JsPlanReport, JsReport } from '../index.js';
import { existsSync, readdirSync, readFileSync, realpathSync } from 'node:fs';
import { chmod, mkdir, writeFile } from 'node:fs/promises';
import { basename, isAbsolute, join, relative, resolve } from 'node:path';
import { crc32 } from 'node:zlib';
import { removeBestEffort } from './cleanup.js';
import { CLEAN_EXIT, exitOf, PROCESS_PRELUDE, runStrictNode, stopAll } from './processes.js';
import { FAKES, isRunLogOf, LAB_CALL_WORST_MS, Lab, missingTool, recorder, rejection, settle } from './sites-lab.js';

// SiteManager.install() (plan §11, P8.4), hermetically: each test gets its
// own site (fake-wp's `plugins` state, folders on disk) and its own lock and
// staging directory (`remote_tmp_dir`); the zips are written here. Uploads
// go through the real staging scripts (the lab has no checksum tool, so they
// are checked by size, with a warning). The lab: ./sites-lab.ts.

/**
 * One install() call: probe, read, lock, upload and verify the zips, install,
 * own, activate, boot check and release; a dry run stops after the read. As
 * a lifecycle call (sites-lifecycle.test.ts's `APPLY_CALL_WORST_MS`) plus
 * the staging steps: three lab calls' worth. Measured under load: two to five
 * calls per test took 75–90 s in all, under 45 s per call.
 */
const INSTALL_CALL_WORST_MS = 3 * LAB_CALL_WORST_MS;

/**
 * The timeout of a test making `calls` install() calls (dry runs counted).
 *
 * @param calls - How many install() calls the test awaits.
 * @returns The test's timeout in milliseconds.
 */
function installTest(calls: number): number {
  return calls * INSTALL_CALL_WORST_MS;
}

/** Margin for a child's Node start and exit: a test that blocks on a child (spawnSync) times out after it. */
const CHILD_MARGIN_MS = 10_000;

/** How long the throwing-onEvent child may run: two installs. */
const ON_EVENT_CHILD_TIMEOUT_MS = 2 * INSTALL_CALL_WORST_MS;

/** How long the process.exit() child may run (it waits up to 45 s for the install to start). */
const STALL_CHILD_TIMEOUT_MS = 60_000;

/** `stopAll` on the stalled child's two processes: up to 5 s each (`stopsSoon`). */
const STOP_ALL_WORST_MS = 2 * 5_000;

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

/** Little-endian bytes of `value` in `size` bytes. */
function le(value: number, size: 2 | 4): Buffer {
  const out = Buffer.alloc(size);
  if (size === 2) out.writeUInt16LE(value);
  else out.writeUInt32LE(value);
  return out;
}

/**
 * A zip of `files` (`[name, content]`), stored (no compression): what
 * plugin zips need here, without a zip library.
 */
function storedZip(files: [string, string][]): Buffer {
  const locals: Buffer[] = [];
  const centrals: Buffer[] = [];
  let offset = 0;
  for (const [name, content] of files) {
    const nameBytes = Buffer.from(name, 'utf8');
    const data = Buffer.from(content, 'utf8');
    const crc = crc32(data);
    // version 2.0, no flags, stored, 1980-01-01 00:00.
    const common = [le(20, 2), le(0, 2), le(0, 2), le(0, 2), le(0x21, 2), le(crc, 4), le(data.length, 4), le(data.length, 4), le(nameBytes.length, 2), le(0, 2)];
    const local = Buffer.concat([le(0x04034b50, 4), ...common, nameBytes, data]);
    centrals.push(
      Buffer.concat([le(0x02014b50, 4), le(20, 2), ...common, le(0, 2), le(0, 2), le(0, 2), le(0, 4), le(offset, 4), nameBytes]),
    );
    locals.push(local);
    offset += local.length;
  }
  const central = Buffer.concat(centrals);
  const end = Buffer.concat([
    le(0x06054b50, 4), le(0, 2), le(0, 2), le(files.length, 2), le(files.length, 2), le(central.length, 4), le(offset, 4), le(0, 2),
  ]);
  return Buffer.concat([...locals, central, end]);
}

describe.skipIf(process.platform === 'win32' || missingTool !== undefined)('SiteManager install', () => {
  let lab: Lab;
  let control = '';
  let sites = 0;

  beforeAll(async () => {
    lab = await Lab.create('apvm-napi-install-');
    await lab.sshConfig('refused', '#fake-ssh: fail refused\n');
    await mkdir(lab.path('zips'));
    control = lab.path('mux');
  });

  afterAll(async () => {
    if (lab) await removeBestEffort(lab.base, 'sites-install.test');
  });

  /**
   * `zips/<name>` in the lab: `<slug>/<slug>.php` at version 1.0 (what
   * fake-wp lists once installed) with `headers` lines added; its path.
   */
  async function pluginZip(slug: string, headers = '', name = `${slug}.zip`): Promise<string> {
    const main = `<?php\n/**\n * Plugin Name: ${slug}\n * Version: 1.0\n${headers} */\n`;
    const file = lab.path(`zips/${name}`);
    await writeFile(file, storedZip([[`${slug}/${slug}.php`, main]]));
    return file;
  }

  /**
   * A fresh site holding `plugins` (`SLUG STATUS` lines) with its own lock
   * and staging directory, an inventory of it (site `shop` on `server`,
   * plus `down`: refused), and a manager logging into its own directory.
   */
  async function fresh(
    plugins: string,
    facts: object = {},
    server = 'lab',
    servers: object[] = [],
  ): Promise<{ name: string; tmp: string; logDir: string; manager: SiteManager; inventory: string }> {
    sites += 1;
    const name = `site${sites}`;
    await lab.lifecycleSite(name, plugins, facts);
    const tmp = lab.path(`${name}-tmp`);
    await mkdir(tmp);
    await chmod(tmp, 0o700);
    const inventory = await lab.inventory(
      [
        lab.site('shop', name, server, { remote_tmp_dir: tmp }),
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

  /** The `wp plugin <verb>` calls that change site `name`'s plugins, installs included, in order. */
  function changes(name: string): string[] {
    const verbs = ['install', 'activate', 'deactivate', 'uninstall', 'delete'];
    return lab.wpCalls(name).filter((call) => verbs.some((verb) => call.startsWith(`plugin ${verb} `)));
  }

  it('install() plans with dryRun, then stages, installs and activates in dependency order', async () => {
    const { name, tmp, logDir, manager } = await fresh('');
    const child = await pluginZip('child', ' * Requires Plugins: parent\n');
    const parent = await pluginZip('parent');
    const shop = { sites: ['shop'] };
    // A dry run: the packages and the plan; nothing uploaded or changed.
    const plan: JsPlanReport = await manager.install(shop, { zips: [child, parent], activate: true, dryRun: true });
    expect(plan).toMatchObject({ operation: 'install', dryRun: true, ok: true, failed: [], warnings: [] });
    expect(plan.packages).toStrictEqual([
      { plugin: 'child', name: 'child', version: '1.0', variant: null, variantKnown: null, file: child, size: expect.any(Number), sha256: expect.stringMatching(/^[0-9a-f]{64}$/) },
      { plugin: 'parent', name: 'parent', version: '1.0', variant: null, variantKnown: null, file: parent, size: expect.any(Number), sha256: expect.stringMatching(/^[0-9a-f]{64}$/) },
    ]);
    const items = plan.sites[0].items;
    expect(items.map((i) => [i.plugin, i.now.status, i.disposition])).toStrictEqual([
      ['child', 'absent', 'act'],
      ['parent', 'absent', 'act'],
    ]);
    expect(items[0].steps.map((s) => s.action)).toStrictEqual(['install', 'repair_ownership', 'activate', 'boot_check']);
    expect(plan.log!.endsWith('-install.log')).toBe(true);
    expect(changes(name)).toStrictEqual([]);
    expect(readdirSync(tmp)).toStrictEqual([]); // nothing staged, no lock left
    // Applied: one staging directory, removed afterwards; parent first.
    const { events, onEvent } = recorder();
    const result: JsReport = await manager.install(shop, { zips: [child, parent], activate: true }, onEvent);
    expect(result).toMatchObject({ operation: 'install', dryRun: false, ok: true, filesChanged: true });
    expect(result.packages.map((p) => p.plugin)).toStrictEqual(['child', 'parent']);
    const site = result.sites[0];
    expect(site).toMatchObject({ site: 'shop', ok: true, filesChanged: true, error: null });
    expect(site.warnings.map((w) => w.kind)).toContain('no_checksum_tool');
    expect(site.items.map((i) => [i.plugin, i.outcome, i.code])).toStrictEqual([
      ['child', 'done', null],
      ['parent', 'done', null],
    ]);
    expect(site.items[0].stepsDone.map((s) => s.action)).toStrictEqual(['install', 'activate', 'boot_check']);
    expect(lab.wpPlugins(name)).toBe('child active\nparent active\n');
    const installs = changes(name).filter((c) => c.startsWith('plugin install '));
    expect(installs).toHaveLength(2);
    installs.forEach((call, index) => {
      expect(call).toMatch(new RegExp(`^plugin install ${tmp}/apvm\\.[^/]+/package-${index + 1}\\.zip$`));
    });
    expect(changes(name).filter((c) => c.startsWith('plugin activate '))).toStrictEqual([
      'plugin activate parent',
      'plugin activate child',
    ]);
    expect(readdirSync(tmp)).toStrictEqual([]); // staging and lock removed
    // The run log lists each package before the run.
    const log = readFileSync(result.log!, 'utf8');
    expect(log).toContain(`package 1: zips[0] '${child}' slug child variant — version 1.0 size `);
    expect(log).toContain(`package 2: zips[1] '${parent}' slug parent variant — version 1.0 size `);
    // Each run kept its own log (a same-second second run's is `-install-2.log`).
    const logs = [basename(plan.log!), basename(result.log!)];
    expect(new Set(logs).size).toBe(2);
    expect(logs.every((f) => isRunLogOf(f, 'install'))).toBe(true);
    expect(readdirSync(logDir).sort()).toStrictEqual(logs.sort());
    await settle();
    expect(events[0].type).toBe('run_started');
    expect(events.at(-1)?.type).toBe('run_finished');
    expect(events).toContainEqual(expect.objectContaining({ type: 'site_finished', site: 'shop', ok: true }));
  }, installTest(2));

  it('ifInstalled: fail blocks, skip skips, replace keeps it active, reinstall removes then restores it', async () => {
    const { name, tmp, manager } = await fresh('alpha active\n');
    const zips = [await pluginZip('alpha')];
    const shop = { sites: ['shop'] };
    // Default `fail`: blocked, nothing sent.
    const failed = asResult(await manager.install(shop, { zips }));
    expect(failed.ok).toBe(false);
    expect(failed.sites[0].items[0]).toMatchObject({ plugin: 'alpha', outcome: 'blocked', code: 'already_installed' });
    expect(changes(name)).toStrictEqual([]);
    // `skip`: skipped on purpose, ok.
    const skipped = asResult(await manager.install(shop, { zips, ifInstalled: JsIfInstalled.Skip }));
    expect(skipped.ok).toBe(true);
    expect(skipped.sites[0].items[0]).toMatchObject({ outcome: 'skipped', code: null });
    expect(changes(name)).toStrictEqual([]);
    // `replace`: files replaced with --force, still active (no activation);
    // the same version cannot confirm the replacement (a warning).
    const replaced = asResult(await manager.install(shop, { zips, ifInstalled: JsIfInstalled.Replace }));
    expect(replaced.ok).toBe(true);
    const item = replaced.sites[0].items[0];
    expect(item).toMatchObject({ outcome: 'done', code: null });
    expect(item.stepsDone[0].action).toBe('replace');
    expect(item.warnings.map((w) => w.kind)).toStrictEqual(['replace_unconfirmed']);
    expect(changes(name)).toHaveLength(1);
    expect(changes(name)[0]).toMatch(/^plugin install .*\/package-1\.zip --force$/);
    expect(lab.wpPlugins(name)).toBe('alpha active\n');
    // `reinstall`: deactivated, uninstalled (data and files), installed fresh, activated again.
    const before = changes(name).length;
    const plan = asPlan(await manager.install(shop, { zips, ifInstalled: JsIfInstalled.Reinstall, dryRun: true }));
    expect(plan.sites[0].items[0].steps.map((s) => s.action)).toEqual(
      expect.arrayContaining(['deactivate', 'uninstall', 'install', 'reactivate']),
    );
    const reinstalled = asResult(await manager.install(shop, { zips, ifInstalled: JsIfInstalled.Reinstall }));
    expect(reinstalled.ok).toBe(true);
    expect(reinstalled.sites[0].items[0].outcome).toBe('done');
    const sent = changes(name).slice(before).map((c) => c.split(' ').slice(0, 3).join(' '));
    expect(sent).toStrictEqual(['plugin deactivate alpha', 'plugin uninstall alpha', `plugin install ${sent[2].split(' ')[2]}`, 'plugin activate alpha']);
    expect(sent[2]).toMatch(/\/package-1\.zip$/);
    expect(lab.wpPlugins(name)).toBe('alpha active\n');
    expect(readdirSync(tmp)).toStrictEqual([]);
  }, installTest(5));

  it('activate with network: true widens a site activation on replace and on reinstall', async () => {
    const shop = { sites: ['shop'] };
    for (const ifInstalled of [JsIfInstalled.Replace, JsIfInstalled.Reinstall]) {
      // The main site of a network, alpha active on it alone, no other site.
      const { name, manager } = await fresh('alpha active\n', { multisite: true });
      await writeFile(lab.path(`${name}/.fake-wp/network-only`), '');
      await writeFile(lab.path(`${name}/.fake-wp/subsites`), '');
      const zips = [await pluginZip('alpha')];
      const options = { zips, ifInstalled, activate: true, network: true, healthCheck: false };
      const result = asResult(await manager.install(shop, options));
      expect(result.ok).toBe(true);
      const item = result.sites[0].items[0];
      expect(item.outcome).toBe('done');
      // Activated on request, network-wide (not kept or restored on this site).
      expect(changes(name).at(-1)).toMatch(/^plugin activate alpha .*--network/);
      expect(lab.wpPlugins(name)).toBe('alpha active-network\n');
    }
    // Two installs, the reinstall with the multisite reads (the network
    // before the plan and again before its uninstall): measured 107 s in
    // all under load, so a third call's worth of margin.
  }, installTest(3));

  it('DISALLOW_FILE_MODS blocks an install (file_mods_disallowed) unless allowFileMods', async () => {
    const { name, tmp, manager } = await fresh('', { disallow_file_mods: true });
    const zips = [await pluginZip('beta')];
    const shop = { sites: ['shop'] };
    const blocked = asResult(await manager.install(shop, { zips }));
    expect(blocked.ok).toBe(false);
    expect(blocked.filesChanged).toBe(false);
    expect(blocked.sites[0].items[0]).toMatchObject({ outcome: 'blocked', code: 'file_mods_disallowed' });
    expect(changes(name)).toStrictEqual([]);
    expect(readdirSync(tmp)).toStrictEqual([]); // nothing staged
    const allowed = asResult(await manager.install(shop, { zips, allowFileMods: true }));
    expect(allowed.ok).toBe(true);
    expect(allowed.sites[0].items[0]).toMatchObject({ outcome: 'done' });
    expect(lab.wpPlugins(name)).toBe('beta inactive\n');
  }, installTest(2));

  it('a package warning reaches the report with its file; the same zip twice is installed once', async () => {
    const { manager } = await fresh('');
    const several = lab.path('zips/several.zip');
    const main = '<?php\n/**\n * Plugin Name: gamma\n * Version: 1.0\n */\n';
    await writeFile(several, storedZip([['gamma/gamma.php', main], ['gamma/more.php', '<?php\n/* Plugin Name: More */\n']]));
    const plan = asPlan(await manager.install({ sites: ['shop'] }, { zips: [several, several], dryRun: true }));
    expect(plan.warnings.map((w) => [w.kind, w.file])).toStrictEqual([
      ['duplicate_source', undefined],
      ['package_several_plugin_files', several],
      ['package_several_plugin_files', several],
    ]);
    expect(plan.sites[0].items.map((i) => i.plugin)).toStrictEqual(['gamma']);
  }, installTest(1));

  /** `zips/<name>`: BackWPup Pro (pro-en: its license marker) at version 1.0; its path. */
  async function proZip(name = 'backwpup-pro.zip'): Promise<string> {
    const main = '<?php\n/**\n * Plugin Name: BackWPup Pro\n * Version: 1.0\n */\n';
    const license = "<?php $u = 'https://backwpup.com/';\n";
    const file = lab.path(`zips/${name}`);
    await writeFile(
      file,
      storedZip([
        ['backwpup-pro/backwpup-pro.php', main],
        ['backwpup-pro/inc/Pro/License/License.php', license],
      ]),
    );
    return file;
  }

  it('activate switches an active sibling off first; keepSiblings keeps both active', async () => {
    const zips = [await proZip()];
    const shop = { sites: ['shop'] };
    // No keepSiblings: the plan says so, and the sibling goes off before the activation.
    const { name, manager } = await fresh('backwpup active\n');
    const plan = asPlan(await manager.install(shop, { zips, activate: true, dryRun: true }));
    expect(plan.packages.map((p) => [p.plugin, p.variant, p.variantKnown])).toStrictEqual([['backwpup-pro', 'pro-en', true]]);
    const planned = plan.sites[0].items[0];
    expect(planned.steps.map((s) => [s.action, s.plugin])).toStrictEqual([
      ['install', 'backwpup-pro'],
      ['repair_ownership', 'backwpup-pro'],
      ['switch_off', 'backwpup'],
      ['activate', 'backwpup-pro'],
      ['boot_check', 'backwpup-pro'],
    ]);
    expect(planned.notes.map((n) => n.kind)).toStrictEqual(['switch']);
    const switched = asResult(await manager.install(shop, { zips, activate: true }));
    expect(switched.ok).toBe(true);
    const done = switched.sites[0].items[0];
    expect(done.outcome).toBe('done');
    expect(done.stepsDone.map((s) => [s.action, s.plugin])).toStrictEqual([
      ['install', 'backwpup-pro'],
      ['switch_off', 'backwpup'],
      ['activate', 'backwpup-pro'],
      ['boot_check', 'backwpup-pro'],
    ]);
    expect(changes(name).map((c) => c.replace(/^plugin install .*$/, 'plugin install'))).toStrictEqual([
      'plugin install',
      'plugin deactivate backwpup',
      'plugin activate backwpup-pro',
    ]);
    expect(lab.wpPlugins(name)).toBe('backwpup inactive\nbackwpup-pro active\n');
    // keepSiblings: no switch, both active.
    const other = await fresh('backwpup active\n');
    const kept = asResult(await other.manager.install(shop, { zips, activate: true, keepSiblings: true }));
    expect(kept.ok).toBe(true);
    const item = kept.sites[0].items[0];
    expect(item.stepsDone.map((s) => s.action)).toStrictEqual(['install', 'activate', 'boot_check']);
    expect(item.notes.map((n) => n.kind)).toStrictEqual(['sibling_stays_active']);
    expect(lab.wpPlugins(other.name)).toBe('backwpup active\nbackwpup-pro active\n');
  }, installTest(3));

  it('healthCheck: false activates without the boot check, which would fail here', async () => {
    const { name, manager } = await fresh('');
    await writeFile(lab.path(`${name}/.fake-wp/boot-fails`), '');
    const shop = { sites: ['shop'] };
    // The default checks the boot, and fails here (left active).
    const checked = asResult(await manager.install(shop, { zips: [await pluginZip('alpha')], activate: true }));
    expect(checked.ok).toBe(false);
    expect(checked.sites[0].items[0]).toMatchObject({ outcome: 'failed', code: 'health_check_failed' });
    expect(checked.sites[0].items[0].failure).toMatchObject({ action: 'boot_check', plugin: 'alpha' });
    const plan = asPlan(await manager.install(shop, { zips: [await pluginZip('beta')], activate: true, healthCheck: false, dryRun: true }));
    expect(plan.sites[0].items[0].steps.map((s) => s.action)).toStrictEqual(['install', 'repair_ownership', 'activate']);
    const unchecked = asResult(await manager.install(shop, { zips: [await pluginZip('beta')], activate: true, healthCheck: false }));
    expect(unchecked.ok).toBe(true);
    expect(unchecked.sites[0].items[0]).toMatchObject({ outcome: 'done', code: null });
    expect(unchecked.sites[0].items[0].stepsDone.map((s) => s.action)).toStrictEqual(['install', 'activate']);
    expect(lab.wpPlugins(name)).toBe('alpha active\nbeta active\n');
    // Only the default's boot check ran (`option get siteurl`).
    expect(lab.wpCalls(name).filter((c) => c.startsWith('option get siteurl'))).toHaveLength(1);
  }, installTest(3));

  it('a throwing or rejecting onEvent neither breaks an install nor leaves an exception pending', async () => {
    const { name, inventory } = await fresh('');
    const zips = [await pluginZip('gamma'), await pluginZip('delta')];
    // Strict Node-API exception policy: an exception left pending crashes the child.
    const child = runStrictNode(
      `
      const { SiteManager } = require(ADDON);
      const { inventory, control, zips } = ${JSON.stringify({ inventory, control, zips })};
      const escaped = [];
      process.on('uncaughtException', (e) => escaped.push(String(e)));
      process.on('unhandledRejection', (e) => escaped.push(String(e)));
      (async () => {
        const sites = SiteManager.create({ inventory, controlDir: control });
        let calls = 0;
        const throwing = () => { calls += 1; throw new Error('boom'); };
        const rejecting = async () => { calls += 1; throw new Error('async boom'); };
        const first = await sites.install({ sites: ['shop'] }, { zips: [zips[0]], activate: true }, throwing);
        const second = await sites.install({ sites: ['shop'] }, { zips: [zips[1]] }, rejecting);
        await new Promise((resolve) => setTimeout(resolve, 100));
        const outcomes = [first, second].map((r) => r.sites[0].items[0].outcome);
        console.log(JSON.stringify({ ok: [first.ok, second.ok], outcomes, called: calls > 3, escaped }));
      })().catch((e) => { console.error(e); process.exitCode = 2; });
    `,
      undefined,
      ON_EVENT_CHILD_TIMEOUT_MS,
    );
    expect(exitOf(child)).toStrictEqual(CLEAN_EXIT);
    expect(JSON.parse(String(child.stdout))).toStrictEqual({
      ok: [true, true],
      outcomes: ['done', 'done'],
      called: true,
      escaped: [],
    });
    expect(lab.wpPlugins(name)).toBe('gamma active\ndelta inactive\n');
  }, ON_EVENT_CHILD_TIMEOUT_MS + CHILD_MARGIN_MS);

  it('a relative zip path is resolved against process.cwd() at the call, and reported absolute', async () => {
    const { manager } = await fresh('');
    const zip = await pluginZip('epsilon');
    const given = relative(process.cwd(), zip);
    expect(isAbsolute(given)).toBe(false);
    const plan = asPlan(await manager.install({ sites: ['shop'] }, { zips: [given], dryRun: true }));
    const file = plan.packages[0].file;
    // Absolute as resolved (std::path::absolute: `..` kept, symlinks not followed).
    expect(file).toBe(join(process.cwd(), '/') + given);
    expect(resolve(file)).toBe(zip);
    expect(plan.sites[0].items.map((i) => [i.plugin, i.disposition])).toStrictEqual([['epsilon', 'act']]);
  }, installTest(1));

  it('rejects an invalid zip (PackageInvalid) and bad input (InvalidArg) before reaching any site or writing a log', async () => {
    // Every ssh call this server gets is logged: there must be none.
    const sshLog = lab.path('refusals-ssh.log');
    await lab.sshConfig('ssh_config_logged', `#fake-ssh: log ${sshLog}\n`);
    const logged = { id: 'logged', host: 'logged.test', ssh: { ssh_config_file: lab.path('ssh_config_logged') } };
    const { name, tmp, logDir, manager } = await fresh('', {}, 'logged', [logged]);
    const alpha = await pluginZip('alpha');
    const broken = lab.path('zips/broken.zip');
    await writeFile(broken, 'not a zip');
    const shop = { sites: ['shop'] };
    // The first refused zip names its file and the rule; the good one before it changes nothing.
    const invalid = await rejection(manager.install(shop, { zips: [alpha, broken] }));
    expect(invalid.code).toBe('PackageInvalid');
    expect(invalid.message).toMatch(/^invalid plugin package '.*broken\.zip': /);
    const missing = await rejection(manager.install(shop, { zips: [lab.path('zips/none.zip')] }));
    expect(missing.code).toBe('PackageInvalid');
    // Each call starts only when awaited: a rejection never waits unhandled.
    const refused: [string, () => Promise<unknown>, RegExp][] = [
      ['no options', () => manager.install(shop, undefined as never), /^install\(\): `options` is required$/],
      ['no zips', () => manager.install(shop, {} as never), /^install\(\): `options\.zips` must name at least one plugin zip$/],
      ['empty zips', () => manager.install(shop, { zips: [] }), /at least one plugin zip/],
      ['empty path', () => manager.install(shop, { zips: [''] }), /^install\(\): `options\.zips\[0\]` must not be empty$/],
      ['non-string zip', () => manager.install(shop, { zips: [5] } as never), /`options\.zips\[0\]`/],
      ['unknown target', () => manager.install({ sites: ['ghost'] }, { zips: [alpha] }), /ghost/],
      ['no target', () => manager.install({}, { zips: [alpha] }), /name/],
      ['another method’s option', () => manager.install(shop, { zips: [alpha], activate: true, noLoad: true } as never), /^install\(\): unknown field `options\.noLoad` \(expected zips, ifInstalled, activate, network, keepSiblings, healthCheck, allowFileMods, dryRun, lockWaitSecs\)$/],
      ['unknown key', () => manager.install(shop, { zips: [alpha], zip: alpha } as never), /^install\(\): unknown field `options\.zip` \(expected zips, /],
      ['bad ifInstalled', () => manager.install(shop, { zips: [alpha], ifInstalled: 'force' } as never), /^install\(\): `options\.ifInstalled` must be one of 'fail', 'skip', 'replace', 'reinstall', got 'force'$/],
      ['network without activate', () => manager.install(shop, { zips: [alpha], network: true }), /^install\(\): `options\.network` needs `activate: true`$/],
      ['keepSiblings without activate', () => manager.install(shop, { zips: [alpha], keepSiblings: true }), /`options\.keepSiblings` needs `activate: true`/],
      ['non-boolean activate', () => manager.install(shop, { zips: [alpha], activate: 'yes' } as never), /`options\.activate` must be a boolean/],
      ['bad lockWaitSecs', () => manager.install(shop, { zips: [alpha], lockWaitSecs: -1 }), /`options\.lockWaitSecs` must be a whole number of seconds from 0 to 86400, got -1$/],
      ['non-function onEvent', () => manager.install(shop, { zips: [alpha] }, 'x' as never), /^install\(\): `onEvent` must be a function/],
    ];
    for (const [label, call, message] of refused) {
      const error = await rejection(call());
      expect(error.code, label).toBe('InvalidArg');
      expect(error.message, label).toMatch(message);
    }
    expect(existsSync(sshLog)).toBe(false);
    expect(existsSync(logDir) ? readdirSync(logDir) : []).toStrictEqual([]);
    expect(lab.wpCalls(name)).toStrictEqual([]);
    expect(readdirSync(tmp)).toStrictEqual([]);
  });

  it('process.exit() mid-install kills the in-flight ssh and leaves the site lock', async () => {
    // A server whose `wp` stalls in `plugin install` (recording its PID).
    const pidFile = lab.path('wp.pid');
    const stallingWp = lab.path('stalling-wp');
    const fakeWp = realpathSync(join(FAKES, 'fake-wp'));
    await writeFile(
      stallingWp,
      `#!/bin/sh\ncase " $* " in *" plugin install "*) echo $$ > '${pidFile}'; sleep 30 ;; esac\nexec '${fakeWp}' "$@"\n`,
      { mode: 0o755 },
    );
    await lab.bin('bin-stall', stallingWp);
    await lab.sshConfig('ssh_config_stall', '', 'bin-stall');
    const stall = { id: 'stall', host: 'stall.test', ssh: { ssh_config_file: lab.path('ssh_config_stall') } };
    const { name, tmp, inventory } = await fresh('', {}, 'stall', [stall]);
    const zip = await pluginZip('delta');
    const lock = lab.lockDir(name, tmp);
    // The install starts after the plan, the re-probe, the lock and the upload.
    const child = runStrictNode(
      `
      ${PROCESS_PRELUDE}
      const { SiteManager } = require(ADDON);
      const { inventory, control, pidFile, zip } = ${JSON.stringify({ inventory, control, pidFile, zip })};
      (async () => {
        SiteManager.create({ inventory, controlDir: control })
          .install({ sites: ['shop'] }, { zips: [zip] }).catch(() => {});
        let wp = 0;
        for (let i = 0; i < 2250 && !wp; i += 1) {
          const text = fs.existsSync(pidFile) ? fs.readFileSync(pidFile, 'utf8') : '';
          if (text.endsWith('\\n')) wp = Number(text.trim());
          else await sleep(20);
        }
        if (!wp) throw new Error('the install never started');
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
    // The install may still have been running: the lock stays until it
    // expires or `apvm site unlock` clears it, and so does the staged zip
    // (the 24 h sweep removes it); fake-wp never got the install.
    expect(existsSync(join(lock, 'holder'))).toBe(true);
    expect(readdirSync(tmp).filter((entry) => entry.startsWith('apvm.'))).toHaveLength(1);
    expect(lab.wpPlugins(name)).toBe('');
  }, STALL_CHILD_TIMEOUT_MS + CHILD_MARGIN_MS + STOP_ALL_WORST_MS);
});
