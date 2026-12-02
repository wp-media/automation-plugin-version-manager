import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { SiteManager } from '../index.js';
import type { JsPlanReport, JsReport } from '../index.js';
import { readFileSync, realpathSync } from 'node:fs';
import { chmod, mkdir, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { removeBestEffort } from './cleanup.js';
import { FAKES, Lab, missingTool } from './sites-lab.js';

// SiteManager's lifecycle methods on a multisite (plan §6.11, P10.2),
// hermetically: fake-wp answers as the main site of a network (facts
// `multisite: true`), its `network-only` state says which plugins are
// network-only and its `subsites` state which other sites (blog 2, …, at
// http://lab.test/s<ID>/) activated what on their own. The lab:
// ./sites-lab.ts.

/** Each run probes, reads and locks its site over fake-ssh (seconds each). */
const MULTISITE_TEST_TIMEOUT_MS = 120_000;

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

describe.skipIf(process.platform === 'win32' || missingTool !== undefined)('SiteManager on a multisite', () => {
  let lab: Lab;
  let sites = 0;

  beforeAll(async () => {
    lab = await Lab.create('apvm-napi-multisite-');
  });

  afterAll(async () => {
    if (lab) await removeBestEffort(lab.base, 'sites-multisite.test');
  });

  /**
   * A fresh multisite main site holding `plugins` (`SLUG STATUS` lines),
   * `networkOnly` network-only, `subsites` (`ID SLUG…` lines) its other
   * sites, with its own lock directory; a manager of it as site `shop`.
   */
  async function network(
    plugins: string,
    networkOnly: string[],
    subsites: string,
  ): Promise<{ name: string; manager: SiteManager }> {
    sites += 1;
    const name = `net${sites}`;
    await lab.lifecycleSite(name, plugins, { multisite: true });
    await writeFile(lab.path(`${name}/.fake-wp/network-only`), networkOnly.map((s) => `${s}\n`).join(''));
    await writeFile(lab.path(`${name}/.fake-wp/subsites`), subsites);
    const tmp = lab.path(`${name}-tmp`);
    await mkdir(tmp);
    await chmod(tmp, 0o700);
    const inventory = await lab.inventory(
      [lab.site('shop', name, 'lab', { remote_tmp_dir: tmp })],
      `${name}.json`,
      realpathSync(join(FAKES, 'fake-ssh')),
      [],
      [],
    );
    return { name, manager: SiteManager.create({ inventory, controlDir: lab.path('mux') }) };
  }

  /** fake-wp's `subsites` state of site `name` now. */
  function subsitesOf(name: string): string {
    return readFileSync(lab.path(`${name}/.fake-wp/subsites`), 'utf8');
  }

  it('activate() network-activates a network-only plugin without the network option', async () => {
    const { name, manager } = await network('akismet inactive\nhello inactive\n', ['akismet'], '');
    const plan = asPlan(await manager.activate({ sites: ['shop'] }, { slugs: ['akismet', 'hello'] }, { dryRun: true }));
    const activations = plan.sites[0].items.map((item) => [item.plugin, item.steps.find((s) => s.action === 'activate')?.network]);
    expect(activations).toStrictEqual([
      ['akismet', true],
      ['hello', false],
    ]);
    const result = asResult(await manager.activate({ sites: ['shop'] }, { slugs: ['akismet', 'hello'] }));
    expect(result.ok).toBe(true);
    expect(lab.wpPlugins(name)).toBe('akismet active-network\nhello active\n');
    // `network: true` is allowed on a multisite (an input error on a single site).
    const again = asResult(await manager.activate({ sites: ['shop'] }, { slugs: ['akismet'] }, { network: true }));
    expect(again.sites[0].items[0].outcome).toBe('no-op');
  }, MULTISITE_TEST_TIMEOUT_MS);

  it('activate() with network: true widens a site activation', async () => {
    const { name, manager } = await network('hello active\n', [], '');
    const result = asResult(await manager.activate({ sites: ['shop'] }, { slugs: ['hello'] }, { network: true }));
    expect(result.sites[0].items[0].outcome).toBe('done');
    expect(lab.wpPlugins(name)).toBe('hello active-network\n');
  }, MULTISITE_TEST_TIMEOUT_MS);

  it('a network activation switches a sibling off on the other sites that activated it', async () => {
    const { name, manager } = await network('backwpup inactive\nbackwpup-pro inactive\n', [], '2 backwpup\n');
    const options = { network: true, healthCheck: false };
    const plan = asPlan(await manager.activate({ sites: ['shop'] }, { slugs: ['backwpup-pro'] }, { ...options, dryRun: true }));
    const item = plan.sites[0].items[0];
    expect(item.steps.map((s) => s.text)).toStrictEqual(['switch off backwpup on site 2 (http://lab.test/s2/)', 'activate (network)']);
    expect(item.notes.map((n) => n.kind)).toStrictEqual(['switch']);
    const result = asResult(await manager.activate({ sites: ['shop'] }, { slugs: ['backwpup-pro'] }, options));
    expect(result.sites[0].items[0].outcome).toBe('done');
    expect(subsitesOf(name)).toBe('2\n');
    expect(lab.wpPlugins(name)).toBe('backwpup inactive\nbackwpup-pro active-network\n');
  }, MULTISITE_TEST_TIMEOUT_MS);

  it('uninstall() deactivates the plugin on each other site first, verified, then removes it', async () => {
    const { name, manager } = await network('akismet inactive\nhello inactive\n', [], '2 akismet hello\n3 hello\n');
    const plan = asPlan(await manager.uninstall({ sites: ['shop'] }, { slugs: ['akismet'] }, { dryRun: true }));
    const steps = plan.sites[0].items[0].steps;
    expect(steps.map((s) => s.action)).toStrictEqual(['deactivate_subsite', 'repair_ownership', 'uninstall']);
    expect(steps[0]).toMatchObject({
      plugin: 'akismet',
      subsite: { id: 2, url: 'http://lab.test/s2/' },
      text: 'deactivate on site 2 (http://lab.test/s2/)',
    });
    const result = asResult(await manager.uninstall({ sites: ['shop'] }, { slugs: ['akismet'] }));
    expect(result.ok).toBe(true);
    const item = result.sites[0].items[0];
    expect(item.outcome).toBe('done');
    expect(item.stepsDone.map((s) => s.action)).toStrictEqual(['deactivate_subsite', 'uninstall']);
    // Site 2's own activation is gone, its other plugin and site 3 untouched.
    expect(subsitesOf(name)).toBe('2 hello\n3 hello\n');
    expect(lab.wpPlugins(name)).toBe('hello inactive\n');
  }, MULTISITE_TEST_TIMEOUT_MS);
});
