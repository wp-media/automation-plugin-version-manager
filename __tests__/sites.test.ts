import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { Apvm, JsExpectedState, JsPluginStatus, SiteInventory, SiteManager } from '../index.js';
import type { JsSiteEvent } from '../index.js';
import { execFileSync } from 'node:child_process';
import { existsSync, readdirSync, realpathSync, statSync } from 'node:fs';
import { chmod, chown, mkdir, mkdtemp, readFile, symlink, writeFile } from 'node:fs/promises';
import { userInfo } from 'node:os';
import { delimiter, dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { removeBestEffort } from './cleanup.js';
import { CLEAN_EXIT, exitOf, PROCESS_PRELUDE, runStrictNode, stopAll } from './processes.js';
import { RETRY_TEST_TIMEOUT_MS } from './sites-lab.js';

// SiteManager — the read path from Node, hermetically (plan §12): the
// inventory points `defaults.ssh.binary` at the committed `fake-ssh`, which
// runs each remote command on this machine with `PATH` set to a lab `bin/`
// of real tools plus `fake-sudo` (as `sudo`) and `fake-wp` (as `wp`). Each
// "site" is a directory of this lab; `.fake-wp/` holds what WP-CLI reports.
// Unix only (the fakes are POSIX shell scripts).

/** The committed fake programs. */
const FAKES = join(dirname(fileURLToPath(import.meta.url)), '..', 'tests', 'support', 'fake-remote');
/** The real tools the "server" may run. */
const TOOLS = ['sh', 'id', 'stat', 'readlink', 'printenv', 'env', 'test', 'df', 'grep'];

/** `plugin list` of a site with BackWPup free and pro, Akismet, a must-use plugin and a drop-in. */
const PLUGINS = JSON.stringify([
  { name: 'akismet', status: 'inactive', version: '5.7.2', file: 'akismet/akismet.php', title: 'Akismet' },
  { name: 'backwpup', status: 'active', version: '5.7.6', file: 'backwpup/backwpup.php', title: 'BackWPup' },
  {
    name: 'backwpup-pro',
    status: 'inactive',
    version: '5.7.6',
    file: 'backwpup-pro/backwpup.php',
    title: 'BackWPup Pro',
  },
  { name: 'mu', status: 'must-use', version: '', file: 'mu.php', title: 'MU' },
  { name: 'advanced-cache.php', status: 'dropin', version: '', file: 'advanced-cache.php', title: '' },
]);

/** Where `program` is on this machine's PATH. */
function which(program: string): string | undefined {
  for (const dir of (process.env.PATH ?? '').split(delimiter)) {
    const candidate = join(dir, program);
    if (existsSync(candidate) && statSync(candidate).isFile()) return candidate;
  }
  return undefined;
}

/** The lab: a fake server's tools, WordPress roots and an inventory. */
class Lab {
  constructor(readonly base: string) {}

  /** `name` in the lab. */
  path(name: string): string {
    return join(this.base, name);
  }

  /** A WordPress root at `name`, owned by this user's group, reporting its own plugins directory. */
  async wordpress(name: string, plugins?: string): Promise<void> {
    const root = this.path(name);
    for (const sub of ['wp-content/plugins', 'wp-includes', '.fake-wp']) {
      await mkdir(join(root, sub), { recursive: true });
    }
    await writeFile(join(root, 'wp-includes/version.php'), '<?php\n');
    // BSD gives new entries their parent's group (wheel under /tmp): give
    // the site the user's own, as a hosting account has.
    for (const sub of ['', 'wp-content', 'wp-content/plugins']) {
      await chown(join(root, sub), process.getuid!(), process.getgid!());
      await chmod(join(root, sub), 0o755);
    }
    const dir = join(root, 'wp-content/plugins');
    const content = join(root, 'wp-content');
    const facts = {
      wp_cli_version: '2.12.0',
      php_version: '8.4.26',
      wp_version: '7.1.3',
      multisite: false,
      plugin_dir: dir,
      plugin_dir_realpath: dir,
      content_dir: content,
      content_dir_realpath: content,
      siteurl: 'http://lab.test',
      home: 'http://lab.test',
      disallow_file_mods: false,
    };
    await writeFile(join(root, '.fake-wp/facts.json'), JSON.stringify(facts));
    if (plugins !== undefined) await writeFile(join(root, '.fake-wp/plugins'), plugins);
  }

  /** A BackWPup site whose pro edition's license holds `license` (none: no file). */
  async backwpup(name: string, license?: string): Promise<void> {
    await this.wordpress(name);
    await writeFile(this.path(`${name}/.fake-wp/plugins.json`), PLUGINS);
    const dir = this.path(`${name}/wp-content/plugins/backwpup-pro/inc/Pro/License`);
    await mkdir(dir, { recursive: true });
    if (license !== undefined) await writeFile(join(dir, 'License.php'), license);
  }

  /** An ssh_config `name` (0600) with fake-ssh's `path` directive and `extra` directives. */
  async sshConfig(name: string, extra = ''): Promise<void> {
    await writeFile(this.path(name), `#fake-ssh: path ${this.path('bin')}\n${extra}`, { mode: 0o600 });
    await chmod(this.path(name), 0o600);
  }

  /**
   * The inventory file `name`: server `lab` (fake-ssh), server `down`
   * (refused), server `slow` (stalls 30 s before running anything), and
   * `sites`, all reached through `binary` (default: fake-ssh itself).
   */
  async inventory(sites: object[], name = 'inventory.json', binary = realpathSync(join(FAKES, 'fake-ssh'))): Promise<string> {
    const doc = {
      version: 1,
      defaults: {
        ssh: {
          user: 'deploy',
          identity_file: this.path('id_ed25519'),
          known_hosts_file: this.path('known_hosts'),
          ssh_config_file: this.path('ssh_config'),
          binary,
          multiplex: false,
        },
      },
      servers: [
        { id: 'lab', host: 'lab.test' },
        { id: 'down', host: 'down.test', ssh: { ssh_config_file: this.path('refused') } },
        { id: 'slow', host: 'slow.test', ssh: { ssh_config_file: this.path('stalled') } },
      ],
      sites,
      groups: [{ id: 'qa', sites: ['de', 'en'] }],
    };
    const file = this.path(name);
    await writeFile(file, JSON.stringify(doc, null, 2), { mode: 0o600 });
    return file;
  }

  /** A site record `id` on `server` at the lab's `root`. */
  site(id: string, root: string, server = 'lab', extra: object = {}): object {
    return { id, server, path: this.path(root), command_timeout_secs: 60, ...extra };
  }
}

/** Every event a callback received. */
function recorder(): { events: JsSiteEvent[]; onEvent: (err: Error | null, event: JsSiteEvent) => void } {
  const events: JsSiteEvent[] = [];
  return { events, onEvent: (err, event) => !err && events.push(event) };
}

/** Wait until the queued events reach the callback (they are delivered on later ticks). */
async function settle(): Promise<void> {
  await new Promise((resolve) => setImmediate(resolve));
}

/** The rejection's `err.code` and message. */
async function rejection(promise: Promise<unknown>): Promise<{ code?: string; message: string }> {
  try {
    await promise;
  } catch (e) {
    return e as { code?: string; message: string };
  }
  throw new Error('expected a rejection');
}

/** The thrown error's `err.code` and message. */
function thrown(call: () => unknown): { code?: string; message: string } {
  try {
    call();
  } catch (e) {
    return e as { code?: string; message: string };
  }
  throw new Error('expected a throw');
}

const missingTool = TOOLS.find((tool) => which(tool) === undefined);

describe.skipIf(process.platform === 'win32' || missingTool !== undefined)('SiteManager', () => {
  let lab: Lab;
  let inventory = '';
  let control = '';

  beforeAll(async () => {
    const base = realpathSync(await mkdtemp('/tmp/apvm-napi-sites-'));
    await chmod(base, 0o700);
    lab = new Lab(base);
    const bin = lab.path('bin');
    await mkdir(bin);
    for (const tool of TOOLS) await symlink(which(tool)!, join(bin, tool));
    await symlink(realpathSync(join(FAKES, 'fake-sudo')), join(bin, 'sudo'));
    await symlink(realpathSync(join(FAKES, 'fake-wp')), join(bin, 'wp'));
    await writeFile(join(bin, 'sudo-policy'), `allow ${userInfo().username}:*\n`);
    await writeFile(lab.path('id_ed25519'), 'not a real key\n');
    await lab.sshConfig('ssh_config');
    await lab.sshConfig('refused', '#fake-ssh: fail refused\n');
    await lab.sshConfig('stalled', '#fake-ssh: stall 30\n');
    await lab.wordpress('site', 'akismet active\nhello inactive\n');
    await lab.wordpress('nouser');
    await lab.backwpup('de', "<?php $u = 'https://backwpup.de/';\n");
    await lab.backwpup('en', "<?php $u = 'https://backwpup.com/';\n");
    await lab.backwpup('unknown');
    inventory = await lab.inventory([
      lab.site('lab', 'site'),
      lab.site('nouser', 'nouser', 'lab', { wp_user: false }),
      lab.site('de', 'de'),
      lab.site('en', 'en'),
      lab.site('unknown', 'unknown'),
      lab.site('down', 'site', 'down'),
    ]);
    control = lab.path('mux');
  });

  afterAll(async () => {
    if (lab) await removeBestEffort(lab.base, 'sites.test');
  });

  /** A manager of the lab's inventory, logging into `logDir` when given. */
  function manager(logDir?: string): SiteManager {
    return SiteManager.create({ inventory, controlDir: control, ...(logDir ? { logDir } : {}) });
  }

  it('probe() reports each site with its WordPress user, events and a 0600 run log', async () => {
    const logDir = lab.path('logs-probe');
    const { events, onEvent } = recorder();
    const report = await manager(logDir).probe({ sites: ['lab', 'nouser', 'down'] }, onEvent);
    expect(report.ok).toBe(false);
    expect(report.sites.map((s) => [s.site, s.ok, s.attempts])).toStrictEqual([
      ['lab', true, 1],
      ['nouser', true, 1],
      ['down', false, 1], // a probe is never retried
    ]);
    const lab0 = report.sites[0];
    expect(lab0.error).toBeNull();
    const probe = lab0.probe!;
    expect(probe.wpUser).toStrictEqual({ id: 1, login: 'admin', source: 'picked' });
    expect(probe.wordpress).toStrictEqual({
      version: '7.1.3',
      phpVersion: '8.4.26',
      multisite: false,
      siteurl: 'http://lab.test',
      home: 'http://lab.test',
      disallowFileMods: false,
    });
    expect(probe.wpCli.version).toBe('2.12.0');
    expect(probe.pluginsDir.path).toBe(lab.path('site/wp-content/plugins'));
    expect(probe.pluginsDir.mode).toBe('0755');
    expect(probe.identity.switch).toBe('login');
    // fake-ssh runs every command as the user running the tests.
    expect(probe.login.user.name).toBe(userInfo().username);
    expect(Array.isArray(probe.phpNotices)).toBe(true);
    // `wpUser: false` on the site: no user, on purpose (no warning).
    const nouser = report.sites[1].probe!;
    expect(nouser.wpUser).toBeNull();
    expect(nouser.warnings.map((w) => w.code)).not.toContain('wp_user_missing');
    const down = report.sites[2];
    expect(down.probe).toBeNull();
    expect(down.error?.code).toBe('ssh_unreachable');
    expect(down.error?.message).toMatch(/Connection refused/);
    // Events: the run, each site's steps, commands and end.
    await settle();
    const kinds = events.map((e) => e.type);
    expect(kinds[0]).toBe('run_started');
    expect(events[0].sites).toStrictEqual(['lab', 'nouser', 'down']);
    expect(kinds.at(-1)).toBe('run_finished');
    expect(events.at(-1)).toMatchObject({ done: 2, failed: 1 });
    expect(events).toContainEqual(expect.objectContaining({ type: 'site_step', site: 'lab', step: 'probing' }));
    const command = events.find((e) => e.type === 'command' && e.site === 'lab')!;
    expect(command.command).toMatchObject({ command: 'probe', exitCode: 0, exit: 'exit status 0' });
    expect(typeof command.command!.elapsedMs).toBe('number');
    expect(events).toContainEqual(
      expect.objectContaining({ type: 'site_finished', site: 'down', ok: false, code: 'ssh_unreachable' }),
    );
    // One run log per call, private, named after the operation.
    expect(report.log).not.toBeNull();
    expect(report.log!.startsWith(logDir)).toBe(true);
    expect(report.log!.endsWith('-probe.log')).toBe(true);
    expect(statSync(report.log!).mode & 0o777).toBe(0o600);
    expect(await readFile(report.log!, 'utf8')).toMatch(/down/);
  });

  it('probe() shows a configured WordPress user as configured', async () => {
    const file = lab.path('inventory-configured.json');
    const loaded = SiteInventory.load(inventory);
    loaded.upsertSite({ id: 'ops', server: 'lab', path: lab.path('site'), wpUser: 'admin' });
    loaded.save(file);
    const sites = SiteManager.create({ inventory: SiteInventory.load(file), controlDir: control });
    const report = await sites.probe({ sites: ['ops'] });
    expect(report.sites[0].probe?.wpUser).toStrictEqual({ id: 1, login: 'admin', source: 'configured' });
    expect(report.log).toBeNull(); // no logDir: no log
  });

  it(
    'listPlugins() annotates variants with apvm hints and an unreachable site fails alone',
    async () => {
      const { events, onEvent } = recorder();
      const report = await manager().listPlugins({ sites: ['de', 'en', 'unknown', 'down'] }, null, onEvent);
      expect(report.ok).toBe(false);
      const de = report.sites[0];
      expect(de.ok).toBe(true);
      expect(de.unnamed).toBe(0);
      expect(de.plugins!.map((p) => [p.name, p.variant, p.variantKnown])).toStrictEqual([
        ['akismet', null, null],
        ['backwpup', 'free', true],
        ['backwpup-pro', 'pro-de', true],
        ['mu', null, null],
        ['advanced-cache.php', null, null],
      ]);
      expect(de.plugins![2]).toStrictEqual({
        name: 'backwpup-pro',
        status: 'inactive',
        version: '5.7.6',
        file: 'backwpup-pro/backwpup.php',
        title: 'BackWPup Pro',
        variant: 'pro-de',
        variantKnown: true,
      });
      expect(de.plugins![3].version).toBeNull(); // no Version header
      expect(report.sites[1].plugins![2].variant).toBe('pro-en');
      const unknown = report.sites[2];
      expect(unknown.plugins![2]).toMatchObject({ variant: 'pro-?', variantKnown: false });
      expect(unknown.warnings.join('\n')).toMatch(/cannot read the variant markers of 'backwpup-pro'/);
      const down = report.sites[3];
      expect(down).toMatchObject({ site: 'down', ok: false, attempts: 3, plugins: null, unnamed: null });
      expect(down.error?.code).toBe('ssh_unreachable');
      await settle();
      const retries = events.filter((e) => e.type === 'site_retrying');
      expect(retries.map((e) => [e.site, e.code, e.attempt, e.attempts, e.delayMs])).toStrictEqual([
        ['down', 'ssh_unreachable', 2, 3, 1000],
        ['down', 'ssh_unreachable', 3, 3, 3000],
      ]);
      expect(events).toContainEqual(expect.objectContaining({ type: 'site_warning', site: 'unknown' }));
    },
    RETRY_TEST_TIMEOUT_MS,
  );

  it('listPlugins() filters by project, slug and status', async () => {
    const sites = manager();
    const byProject = await sites.listPlugins({ groups: ['qa'] }, { project: 'backwpup' });
    expect(byProject.sites.map((s) => s.site)).toStrictEqual(['de', 'en']);
    expect(byProject.sites[0].plugins!.map((p) => p.name)).toStrictEqual(['backwpup', 'backwpup-pro']);
    const active = await sites.listPlugins({ sites: ['de'] }, { status: JsPluginStatus.Active });
    expect(active.sites[0].plugins!.map((p) => p.name)).toStrictEqual(['backwpup']);
    const bySlug = await sites.listPlugins({ sites: ['de'] }, { slugs: ['akismet'] });
    expect(bySlug.sites[0].plugins!.map((p) => p.name)).toStrictEqual(['akismet']);
  });

  it('apvm.sites() uses the instance’s project hints', async () => {
    const apvm = await Apvm.create({});
    const report = await apvm.sites({ inventory, controlDir: control }).listPlugins({ sites: ['en'] });
    expect(report.sites[0].plugins!.find((p) => p.name === 'backwpup-pro')?.variant).toBe('pro-en');
  });

  it(
    'status() checks each site × plugin, absent ones included, never guessing',
    async () => {
      const sites = manager();
      const report = await sites.status(
        { sites: ['de', 'en', 'down'] },
        { slugs: ['backwpup-pro', 'hello'] },
        { expect: JsExpectedState.Inactive, variant: 'pro-en' },
      );
      expect(report.verdict).toBe('not_met');
      expect(report.ok).toBe(false);
      expect(report.rows.map((r) => [r.site, r.plugin, r.status, r.check, r.code])).toStrictEqual([
        ['de', 'backwpup-pro', 'inactive', 'not_met', 'expectation_not_met'],
        ['de', 'hello', 'absent', 'not_met', 'expectation_not_met'],
        ['en', 'backwpup-pro', 'inactive', 'met', null],
        ['en', 'hello', 'absent', 'not_met', 'expectation_not_met'],
        ['down', 'backwpup-pro', null, 'undetermined', 'ssh_unreachable'],
        ['down', 'hello', null, 'undetermined', 'ssh_unreachable'],
      ]);
      expect(report.rows[0]).toMatchObject({
        version: '5.7.6',
        variant: 'pro-de',
        variantKnown: true,
        file: 'backwpup-pro/backwpup.php',
        message: "expected variant 'pro-en', found 'pro-de'",
      });
      expect(report.sites.map((s) => [s.site, s.ok, s.attempts])).toStrictEqual([
        ['de', true, 1],
        ['en', true, 1],
        ['down', false, 3],
      ]);
    },
    RETRY_TEST_TIMEOUT_MS,
  );

  it(
    'status() only tells for a plain query, and an unknown variant is undetermined',
    async () => {
      const sites = manager();
      // A plain query only tells: no check for told rows; an unknown variant is undetermined.
      const plain = await sites.status({ sites: ['unknown'] }, { project: 'backwpup' });
      expect(plain.verdict).toBe('met');
      expect(plain.rows.map((r) => [r.plugin, r.status, r.variant, r.check])).toStrictEqual([
        ['backwpup', 'active', 'free', null],
        ['backwpup-pro', 'inactive', 'pro-?', null],
      ]);
      const unknown = await sites.status({ sites: ['unknown'] }, { slugs: ['backwpup-pro'] }, { variant: 'pro-en' });
      expect(unknown.verdict).toBe('undetermined');
      expect(unknown.rows[0]).toMatchObject({ check: 'undetermined', code: 'undetermined' });
    },
    RETRY_TEST_TIMEOUT_MS,
  );

  it(
    'isActive() answers true or false',
    async () => {
      const sites = manager();
      expect(await sites.isActive('lab', 'akismet')).toBe(true);
      expect(await sites.isActive('lab', 'hello')).toBe(false);
      expect(await sites.isActive('lab', 'akismet', { network: true })).toBe(false);
    },
    RETRY_TEST_TIMEOUT_MS,
  );

  it(
    'isInstalled() answers true or false',
    async () => {
      const sites = manager();
      expect(await sites.isInstalled('lab', 'hello')).toBe(true);
      expect(await sites.isInstalled('lab', 'nope')).toBe(false);
    },
    RETRY_TEST_TIMEOUT_MS,
  );

  it(
    'isActive() rejects Undetermined when it cannot tell',
    async () => {
      const sites = manager();
      const down = await rejection(sites.isActive('down', 'akismet'));
      expect(down.code).toBe('Undetermined');
      expect(down.message).toMatch(/^cannot tell: site 'down' could not be checked \(ssh_unreachable\)/);
      expect(down.message).toMatch(/diagnose: manager\.probe\(\{ sites: \['down'\] \}\)/);
    },
    RETRY_TEST_TIMEOUT_MS,
  );

  it('rejects bad input with InvalidArg before reaching any site or writing a log', async () => {
    const logDir = lab.path('logs-refused');
    const sites = manager(logDir);
    const before = (await readFile(lab.path('site/.fake-wp/log'), 'utf8').catch(() => '')).length;
    const refused: [string, Promise<unknown>, RegExp][] = [
      ['no target', sites.probe({}), /name/],
      ['unknown site', sites.probe({ sites: ['ghost'] }), /ghost/],
      ['unknown key', sites.probe({ site: ['lab'] } as never), /unknown/],
      ['missing targets', sites.probe(undefined as never), /`targets` is required/],
      ['bad filter slug', sites.listPlugins({ sites: ['lab'] }, { slugs: ['My Plugin'] }), /filter\.slugs\[0\]/],
      ['unknown project', sites.listPlugins({ sites: ['lab'] }, { project: 'nope' }), /unknown apvm project 'nope'/],
      ['unknown status', sites.listPlugins({ sites: ['lab'] }, { status: 'on' as never }), /filter\.status/],
      ['two selections', sites.status({ sites: ['lab'] }, { slugs: ['a'], project: 'backwpup' }), /exactly one/],
      [
        'absent with a version',
        sites.status({ sites: ['lab'] }, { slugs: ['a'] }, { expect: JsExpectedState.Absent, version: '1' }),
        /absent/,
      ],
      ['unknown variant', sites.status({ sites: ['lab'] }, { slugs: ['a'] }, { variant: 'pro-xx' }), /pro-xx/],
      ['bad expect', sites.status({ sites: ['lab'] }, { slugs: ['a'] }, { expect: 'on' as never }), /expect/],
      ['unknown answer site', sites.isActive('ghost', 'akismet'), /ghost/],
      ['bad answer slug', sites.isInstalled('lab', 'Bad Slug'), /slug/],
      ['non-string site', sites.isActive(7 as never, 'akismet'), /site/],
      [
        'non-function probe onEvent',
        sites.probe({ sites: ['lab'] }, 5 as never),
        /^probe\(\): `onEvent` must be a function, got a number$/,
      ],
      [
        'non-function listPlugins onEvent',
        sites.listPlugins({ sites: ['lab'] }, null, {} as never),
        /^listPlugins\(\): `onEvent` must be a function, got an object$/,
      ],
      [
        'non-function status onEvent',
        sites.status({ sites: ['lab'] }, { slugs: ['akismet'] }, null, 'x' as never),
        /^status\(\): `onEvent` must be a function, got a string$/,
      ],
      ['bad isActive option', sites.isActive('lab', 'akismet', { net: true } as never), /unknown/],
    ];
    for (const [name, promise, message] of refused) {
      const error = await rejection(promise);
      expect(error.code, name).toBe('InvalidArg');
      expect(error.message, name).toMatch(message);
    }
    expect(existsSync(logDir) ? readdirSync(logDir) : []).toStrictEqual([]);
    const after = (await readFile(lab.path('site/.fake-wp/log'), 'utf8').catch(() => '')).length;
    expect(after).toBe(before);
  });

  it('create() reads its options strictly', () => {
    const refused: [string, unknown, RegExp][] = [
      ['jobs 0', { inventory, jobs: 0 }, /`options\.jobs` must be a whole number from 1 to 32, got 0/],
      ['jobs 33', { inventory, jobs: 33 }, /from 1 to 32, got 33/],
      ['fractional jobs', { inventory, jobs: 1.5 }, /from 1 to 32, got 1\.5$/],
      ['negative jobs', { inventory, jobs: -1 }, /from 1 to 32, got -1$/],
      ['NaN jobs', { inventory, jobs: Number.NaN }, /from 1 to 32, got NaN$/],
      ['infinite jobs', { inventory, jobs: Number.POSITIVE_INFINITY }, /from 1 to 32, got Infinity$/],
      ['huge jobs', { inventory, jobs: 2 ** 32 }, /from 1 to 32, got 4294967296$/],
      ['string jobs', { inventory, jobs: '4' }, /`options\.jobs` must be a number, got a string/],
      ['unknown key', { inventory, job: 2 }, /unknown/],
      ['inventory number', { inventory: 5 }, /must be a SiteInventory or a path string, got a number/],
      ['inventory object', { inventory: {} }, /must be a SiteInventory or a path string/],
      ['empty log dir', { inventory, logDir: '' }, /`options\.logDir` must not be empty/],
      ['not an object', 'x', /object/],
    ];
    for (const [name, options, message] of refused) {
      const error = thrown(() => SiteManager.create(options as never));
      expect(error.code, name).toBe('InvalidArg');
      expect(error.message, name).toMatch(message);
    }
    const broken = lab.path('broken.json');
    execFileSync('sh', ['-c', `printf '{' > '${broken}'`]);
    expect(thrown(() => SiteManager.create({ inventory: broken })).code).toBe('InventoryInvalid');
    expect(SiteManager.create({ inventory, jobs: 32 })).toBeInstanceOf(SiteManager);
  });

  it('create() without `inventory` reads APVM_INVENTORY (Rust reads the real environment)', async () => {
    const saved = process.env.APVM_INVENTORY;
    const broken = lab.path('broken-env.json');
    await writeFile(broken, '{');
    try {
      process.env.APVM_INVENTORY = broken;
      expect(thrown(() => SiteManager.create({ controlDir: control })).code).toBe('InventoryInvalid');
      process.env.APVM_INVENTORY = inventory;
      const report = await SiteManager.create({ controlDir: control }).probe({ sites: ['lab'] });
      expect(report.sites.map((s) => [s.site, s.ok])).toStrictEqual([['lab', true]]);
    } finally {
      if (saved === undefined) delete process.env.APVM_INVENTORY;
      else process.env.APVM_INVENTORY = saved;
    }
  });

  it('a throwing or rejecting onEvent neither breaks the run nor leaves an exception pending', () => {
    // Strict Node-API exception policy: an exception left pending crashes the child.
    const child = runStrictNode(`
      const { SiteManager } = require(ADDON);
      const { inventory, control } = ${JSON.stringify({ inventory, control })};
      const escaped = [];
      process.on('uncaughtException', (e) => escaped.push(String(e)));
      process.on('unhandledRejection', (e) => escaped.push(String(e)));
      (async () => {
        const sites = SiteManager.create({ inventory, controlDir: control });
        let calls = 0;
        const throwing = () => { calls += 1; throw new Error('boom'); };
        const rejecting = async () => { calls += 1; throw new Error('async boom'); };
        const probe = await sites.probe({ sites: ['lab'] }, throwing);
        const list = await sites.listPlugins({ sites: ['lab'] }, null, rejecting);
        const status = await sites.status({ sites: ['lab'] }, { slugs: ['akismet'] }, { expect: 'active' }, throwing);
        await new Promise((resolve) => setTimeout(resolve, 100));
        console.log(JSON.stringify({ probe: probe.ok, list: list.ok, status: status.verdict, called: calls > 3, escaped }));
      })().catch((e) => { console.error(e); process.exitCode = 2; });
    `);
    expect(exitOf(child)).toStrictEqual(CLEAN_EXIT);
    expect(JSON.parse(String(child.stdout))).toStrictEqual({
      probe: true,
      list: true,
      status: 'met',
      called: true,
      escaped: [],
    });
  });

  describe('a stalled probe’s ssh', () => {
    let stallInventory = '';
    let pidFile = '';

    beforeAll(async () => {
      // An ssh that records the PID of each connection (not `-G`/`-O`), then
      // becomes fake-ssh (exec: same PID); `slow` stalls in a child `sleep`.
      pidFile = lab.path('ssh.pids');
      const recorder = lab.path('ssh-recorder');
      const fake = realpathSync(join(FAKES, 'fake-ssh'));
      await writeFile(
        recorder,
        `#!/bin/sh\ncase " $* " in *" -G "*|*" -O "*) ;; *) echo $$ >> '${pidFile}' ;; esac\nexec '${fake}' "$@"\n`,
        { mode: 0o755 },
      );
      // `de` and `en`: group `qa`'s.
      const sites = [lab.site('de', 'de'), lab.site('en', 'en'), lab.site('slow', 'site', 'slow')];
      stallInventory = await lab.inventory(sites, 'inventory-stall.json', recorder);
    });

    /**
     * Child-script prelude: `PROCESS_PRELUDE`, `SiteManager`, `inventory`,
     * `control`, `fail`, and `stalled()` — the PIDs of the stalled ssh and
     * of the `sleep` it waits in, once both run.
     */
    function stallPrelude(): string {
      return `
        ${PROCESS_PRELUDE}
        const { SiteManager } = require(ADDON);
        const { inventory, control, pidFile } = ${JSON.stringify({ inventory: stallInventory, control, pidFile })};
        fs.writeFileSync(pidFile, '');
        const stalled = async () => {
          const ssh = await readPid(pidFile);
          for (let i = 0; i < 250; i += 1) {
            let found = '';
            try {
              found = execFileSync('pgrep', ['-P', String(ssh), 'sleep'], { encoding: 'utf8' }).trim();
            } catch {}
            if (found) return { ssh, sleep: Number(found.split('\\n')[0]) };
            await sleep(20);
          }
          throw new Error('ssh ' + ssh + ' never stalled');
        };
        const fail = (err) => { console.error(err); process.exitCode = 2; };
      `;
    }

    it('is killed, with its children, when the process calls process.exit()', async () => {
      const child = runStrictNode(`
        ${stallPrelude()}
        (async () => {
          SiteManager.create({ inventory, controlDir: control }).probe({ sites: ['slow'] }).catch(() => {});
          const pids = await stalled();
          const before = { ssh: running(pids.ssh), sleep: running(pids.sleep) };
          // Synchronous: process.exit() can drop buffered console output.
          fs.writeSync(1, JSON.stringify({ pids, before }));
          process.exit(0);
        })().catch(fail);
      `);
      expect(exitOf(child)).toStrictEqual(CLEAN_EXIT);
      const { pids, before } = JSON.parse(String(child.stdout)) as {
        pids: Record<'ssh' | 'sleep', number>;
        before: Record<'ssh' | 'sleep', boolean>;
      };
      const stopped = await stopAll(pids);
      expect(before).toStrictEqual({ ssh: true, sleep: true });
      expect(stopped).toStrictEqual({ ssh: true, sleep: true });
    });

    it('is killed, with its children, when its worker is terminated', () => {
      const child = runStrictNode(`
        ${stallPrelude()}
        const { Worker } = require('node:worker_threads');
        (async () => {
          const worker = new Worker(
            "const { workerData: w } = require('node:worker_threads');" +
              "require(w.addon).SiteManager.create({ inventory: w.inventory, controlDir: w.control })" +
              ".probe({ sites: ['slow'] }).catch(() => {});",
            { eval: true, workerData: { addon: ADDON, inventory, control } },
          );
          const pids = await stalled();
          const before = { ssh: running(pids.ssh), sleep: running(pids.sleep) };
          await worker.terminate();
          const stopped = { ssh: await stopsSoon(pids.ssh), sleep: await stopsSoon(pids.sleep) };
          killSurvivors(pids, stopped);
          console.log(JSON.stringify({ before, stopped }));
        })().catch(fail);
      `);
      expect(exitOf(child)).toStrictEqual(CLEAN_EXIT);
      expect(JSON.parse(String(child.stdout))).toStrictEqual({
        before: { ssh: true, sleep: true },
        stopped: { ssh: true, sleep: true },
      });
    });
  });
});
