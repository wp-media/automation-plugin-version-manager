import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest';
import { SiteManager } from '../index.js';
import type { JsRunReport } from '../index.js';
import { existsSync, readdirSync, readFileSync, realpathSync } from 'node:fs';
import { chmod, mkdir, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { removeBestEffort } from './cleanup.js';
import { CLEAN_EXIT, exitOf, PROCESS_PRELUDE, runStrictNode, stopAll } from './processes.js';
import {
  FAKES,
  LAB_CALL_WORST_MS,
  Lab,
  missingTool,
  recorder,
  rejection,
  RETRY_TEST_TIMEOUT_MS,
  settle,
  thrown,
} from './sites-lab.js';

// SiteManager.runWp() / classifyWp() (plan §6.12, §11, P9.3). classifyWp is
// pure; runWp runs hermetically over the lab (./sites-lab.ts): fake-ssh,
// fake-sudo, fake-wp and the real site lock script in the lab's own `tmp`.

/**
 * A test of one or two runs (eight fake-ssh calls each: the probe's five,
 * then lock, command and release), plus one call of headroom.
 */
const RUN_TEST_TIMEOUT_MS = 3 * LAB_CALL_WORST_MS;

/** How long the process.exit() child may run (it waits up to 45 s for the command to start). */
const STALL_CHILD_TIMEOUT_MS = 60_000;

/** `line` split on spaces, as the library's classifier tables are. */
function words(line: string): string[] {
  return line.split(' ');
}

describe('SiteManager.classifyWp', () => {
  it('reads commands as the library does: read-only, may-write or refused with why', () => {
    const readOnly = [
      'help plugin install',
      'plugin list --format=json',
      'plugin is-active akismet',
      'option get siteurl',
      'post meta get 1 _edit_lock',
      'cron event list',
      'language plugin list --all',
      'option get siteurl --url=https://sub.example.com --user=admin --debug --quiet',
      'search-replace http://a https://a --dry-run',
      'search-replace a b --no-dry-run --dry-run',
      // WP-CLI's top-level aliases: `sql` is `db`, `blog` is `site`.
      'sql size',
      'sql tables',
      'blog list',
      '--quiet sql size',
      'option get sql',
      'help shell',
    ];
    const mayWrite = [
      'eval echo 1;',
      'plugin delete akismet',
      'option update blogname x',
      'plugin listing',
      'x plugin list',
      '--info',
      'search-replace a b --dry-run --log',
      'search-replace a b --dry-run=0',
      'sql query SELECT',
      'blog create --slug=x',
      // Names match exactly: these are no globals.
      'eval echo 1; --req=/tmp/x.php',
      'eval echo 1; --REQUIRE=/tmp/x',
    ];
    for (const line of readOnly) {
      expect(SiteManager.classifyWp(words(line)), line).toStrictEqual({
        classification: 'read-only',
        needsConfirmation: false,
        refusal: null,
      });
    }
    for (const line of mayWrite) {
      expect(SiteManager.classifyWp(words(line)), line).toStrictEqual({
        classification: 'may-write',
        needsConfirmation: true,
        refusal: null,
      });
    }
  });

  it('refuses --exec and --require in any position, and other refused commands, with the library’s reasons', () => {
    const refusedArguments: [string[], number][] = [
      [['--exec=system(\'id\');', 'option', 'get', 'siteurl'], 0],
      [['option', 'get', 'siteurl', '--exec=system(\'id\');'], 3],
      [['eval', 'echo 1;', '--', '--require=/tmp/x.php'], 3],
      [['plugin', 'list', '--require'], 2],
      [['plugin', 'list', '--no-require'], 2],
      [['option', 'get', '--path=/var/www/other'], 2],
      [['@prod', 'option', 'get', 'siteurl'], 0],
      [['shell', '--require=/tmp/x.php'], 1], // arguments first
    ];
    for (const [args, index] of refusedArguments) {
      const { classification, needsConfirmation, refusal } = SiteManager.classifyWp(args);
      expect([classification, needsConfirmation, refusal?.index], args.join(' ')).toStrictEqual([
        'refused',
        false,
        index,
      ]);
      expect(refusal?.message, args.join(' ')).toMatch(new RegExp(`^argument ${index} `));
    }
    expect(SiteManager.classifyWp(['option', 'get', '--path=/var/www/other']).refusal?.message).toBe(
      "argument 2 '--path=/var/www/other' is a WP-CLI global parameter that apvm sets or refuses; only " +
        '--url=…, --user=…, --skip-plugins[=…], --skip-themes[=…], --debug[=…] and --quiet are allowed',
    );
    const refusedCommands: [string, string][] = [
      ['shell', "'wp shell' is interactive: apvm runs WP-CLI without a terminal"],
      ['db cli', "'wp db cli' is interactive"],
      ['sql cli', "'wp db cli' is interactive"],
      ['sql connect --database=x', "'wp db connect' is interactive"],
      ['post edit 1', "'wp post edit' opens an editor"],
      ['post create --edit', "'--edit' opens an editor"],
      ['server --port=8080', "'wp server' runs until it is stopped"],
      ['cli update --yes', "'wp cli update' changes WP-CLI itself, not the site"],
      ['package install x/y', "'wp package' changes WP-CLI itself"],
      ['plugin uninstall akismet --deactivate', "'wp plugin uninstall … --deactivate' skips the two-phase removal"],
    ];
    for (const [line, message] of refusedCommands) {
      const { classification, refusal } = SiteManager.classifyWp(words(line));
      expect([classification, refusal?.index], line).toStrictEqual(['refused', null]);
      expect(refusal?.message.startsWith(message), `${line}: ${refusal?.message}`).toBe(true);
    }
    expect(SiteManager.classifyWp([])).toStrictEqual({
      classification: 'refused',
      needsConfirmation: false,
      refusal: { message: 'no WP-CLI command was given', index: null },
    });
  });

  it('throws InvalidArg for arguments that are not a plain array of strings', () => {
    const refused: [unknown, RegExp][] = [
      [undefined, /^classifyWp\(\): `args` is required$/],
      ['plugin list', /^classifyWp\(\): `args` must be a plain array of strings, got a string$/],
      [7, /^classifyWp\(\): `args` must be a plain array of strings, got a number$/],
      [['plugin', 7], /^classifyWp\(\): `args\[1\]` must be a string, got a number$/],
      [Object.assign(['plugin'], { extra: 1 }), /`args` must be a plain array of strings, got one with the property `extra`/],
      [new Proxy(['plugin', 'list'], {}), /`args` must be a plain array of strings \(not a Proxy or an array-like object\), got an object$/],
      [{ 0: 'plugin', length: 1 }, /not a Proxy or an array-like object\), got an object$/],
      [['eval', 'a\uD800b'], /^classifyWp\(\): `args\[1\]` holds a lone UTF-16 surrogate/],
    ];
    for (const [args, message] of refused) {
      const error = thrown(() => SiteManager.classifyWp(args as string[]));
      expect(error.code, String(args)).toBe('InvalidArg');
      expect(error.message, String(args)).toMatch(message);
    }
  });

  it('throws InvalidArg, not the raw exception, when reading an argument throws, and leaves nothing pending', () => {
    const throwing = (get: () => unknown) => {
      const args = ['eval'];
      Object.defineProperty(args, 1, { get, enumerable: true });
      return args;
    };
    const hostile = { get message(): string { throw new Error('again'); } };
    const cases: [() => unknown, string][] = [
      [() => { throw new Error('boom'); }, 'boom'],
      [() => { throw 'plain text'; }, 'plain text'],
      [() => { throw 5; }, 'a value that is not an Error'],
      [() => { throw hostile; }, 'a value that is not an Error'],
    ];
    for (const [get, shown] of cases) {
      const error = thrown(() => SiteManager.classifyWp(throwing(get)));
      expect([error.code, error.message], shown).toStrictEqual([
        'InvalidArg',
        `an argument threw while it was read: ${shown}`,
      ]);
      // Nothing was left pending: the next call works.
      expect(SiteManager.classifyWp(['plugin', 'list']).classification).toBe('read-only');
    }
  });

  it('measures arguments in bytes: one of 131072 bytes, or 1 MiB together, is refused; NUL too', () => {
    expect(SiteManager.classifyWp(['eval', 'a'.repeat(131_071)]).classification).toBe('may-write');
    expect(SiteManager.classifyWp(['option', 'get', 'a'.repeat(131_071)]).classification).toBe('read-only');
    const long = SiteManager.classifyWp(['eval', 'a'.repeat(131_072)]);
    expect([long.classification, long.refusal?.index]).toStrictEqual(['refused', 1]);
    expect(long.refusal?.message).toMatch(/^argument 1 is 131072 bytes; at most 131071 fit/);
    // Two-byte characters count twice.
    expect(SiteManager.classifyWp(['eval', 'é'.repeat(65_536)]).refusal?.index).toBe(1);
    const together = SiteManager.classifyWp(['eval', ...Array(9).fill('a'.repeat(131_071))]);
    expect([together.classification, together.refusal?.index]).toStrictEqual(['refused', null]);
    expect(together.refusal?.message).toMatch(/^the arguments are \d+ bytes together/);
    const nul = SiteManager.classifyWp(['eval', 'echo 1;\0']);
    expect([nul.classification, nul.refusal?.index]).toStrictEqual(['refused', 1]);
    expect(nul.refusal?.message).toMatch(/NUL/);
  });
});

describe.skipIf(process.platform === 'win32' || missingTool !== undefined)('SiteManager.runWp', () => {
  let lab: Lab;
  let control = '';
  let tmp = '';
  let inventory = '';
  /** The same inventory, reached through an ssh that records every call into `sshCalls`. */
  let recordedInventory = '';
  let sshCalls = '';

  beforeAll(async () => {
    lab = await Lab.create('apvm-napi-run-');
    await lab.sshConfig('refused', '#fake-ssh: fail refused\n');
    control = lab.path('mux');
    tmp = lab.path('tmp');
    await mkdir(tmp);
    await chmod(tmp, 0o700);
    await lab.wordpress('shop');
    await lab.wordpress('nopick');
    // No user may act on plugins: no pick.
    await writeFile(lab.path('nopick/.fake-wp/users'), '1 bob 0\n');
    // The lock tests' own installs: a run left in flight elsewhere (a timed-out
    // test) never holds their locks.
    await lab.wordpress('busy');
    await lab.wordpress('waiting');
    const site = (id: string, root: string, server = 'lab', extra: object = {}) =>
      lab.site(id, root, server, { remote_tmp_dir: tmp, ...extra });
    const sites = [
      site('shop', 'shop'),
      // The same install under another name, one lock path: they serialize.
      site('alias', 'shop'),
      site('nopick', 'nopick'),
      site('slowcfg', 'nopick', 'lab', { command_timeout_secs: 3600 }),
      site('down', 'shop', 'down'),
      site('busy', 'busy'),
      site('waiting', 'waiting'),
    ];
    inventory = await lab.inventory(sites, 'inventory.json', realpathSync(join(FAKES, 'fake-ssh')), [], []);
    sshCalls = lab.path('ssh.calls');
    const recordingSsh = lab.path('recording-ssh');
    await writeFile(
      recordingSsh,
      `#!/bin/sh\necho "$*" >> '${sshCalls}'\nexec '${realpathSync(join(FAKES, 'fake-ssh'))}' "$@"\n`,
      { mode: 0o755 },
    );
    recordedInventory = await lab.inventory(sites, 'inventory-recorded.json', recordingSsh, [], []);
  });

  afterAll(async () => {
    if (lab) await removeBestEffort(lab.base, 'sites-run.test');
  });

  // A test must leave no site lock behind: one left means a run is still in
  // flight (its test timed out) or a test leaked the lock it made.
  afterEach(() => {
    if (!lab) return;
    const left = readdirSync(tmp).filter((name) => name.startsWith('apvm-lock-'));
    expect(left, `site locks left in ${tmp}: a run is still in flight or a test leaked its lock`).toStrictEqual([]);
  });

  /** A manager of the lab's inventory (or `file`), logging into `logDir` when given. */
  function manager(logDir?: string, file = inventory): SiteManager {
    return SiteManager.create({ inventory: file, controlDir: control, ...(logDir ? { logDir } : {}) });
  }

  /** fake-wp's log of site root `name` (every call so far). */
  function wpLog(name: string): string {
    const file = lab.path(`${name}/.fake-wp/log`);
    return existsSync(file) ? readFileSync(file, 'utf8') : '';
  }

  /** fake-wp's last call on site root `name`: its `arg:`, `user:`, … lines. */
  function lastCall(name: string): string {
    const calls = wpLog(name)
      .split('end\n')
      .filter((call) => call !== '');
    return calls.at(-1) ?? '';
  }

  /** Whether site root `name`'s lock is held. */
  function locked(name: string): boolean {
    return existsSync(lab.lockDir(name, tmp));
  }

  /** The report's one site. */
  function only(report: JsRunReport) {
    expect(report.sites).toHaveLength(1);
    return report.sites[0];
  }

  it(
    'runs a read-only command as the picked user under a released lock, with events and a run log',
    async () => {
      const logDir = lab.path('logs-read');
      const { events, onEvent } = recorder();
      const report = await manager(logDir).runWp({ sites: ['shop'] }, ['option', 'get', 'siteurl'], null, onEvent);
      await settle();
      expect(report).toMatchObject({
        operation: 'run',
        command: ['option', 'get', 'siteurl'],
        classification: 'read-only',
        ok: true,
        exit: 0,
        warnings: [],
      });
      const shop = only(report);
      expect(shop).toMatchObject({
        site: 'shop',
        exit: 0,
        ok: true,
        stdout: 'http://lab.test\n',
        truncated: false,
        wpUser: { id: 1, login: 'admin', source: 'picked' },
        error: null,
        warnings: [],
      });
      expect(typeof shop.elapsedMs).toBe('number');
      expect(lastCall('shop')).toBe(
        'arg: option\narg: get\narg: siteurl\nuser: 1\nallow-root: 0\n' +
          'env: WP_CLI_CONFIG_PATH=/dev/null WP_CLI_REQUIRE=unset\n',
      );
      expect(locked('shop')).toBe(false);
      expect(report.log).toMatch(/-run\.log$/);
      expect(readdirSync(logDir)).toHaveLength(1);
      const types = new Set(events.map((event) => event.type));
      for (const type of ['run_started', 'site_step', 'command', 'run_finished']) expect(types.has(type), type).toBe(true);
      expect(events.some((event) => event.type === 'site_step' && event.step === 'running')).toBe(true);
    },
    RUN_TEST_TIMEOUT_MS,
  );

  it(
    'passes tricky arguments verbatim (quotes, backslashes, newlines, unicode) and runs nothing on the way',
    async () => {
      const marker = lab.path('pwned');
      const tricky = [
        "it's",
        'say "hi"',
        'back\\slash \\n \\\\',
        'new\nline',
        'tab\there',
        'héllo wörld ✓ 日本語 👍 é',
        `$(touch ${marker})`,
        `\`touch ${marker}\``,
        '* ; | & > x ~ #',
        '',
        '--user=admin',
      ];
      const args = ['option', 'get', ...tricky];
      const report = await manager().runWp({ sites: ['shop'] }, args);
      expect(report.command).toStrictEqual(args);
      const shop = only(report);
      expect([shop.exit, shop.error]).toStrictEqual([0, null]);
      // The arguments' own `--user=admin` replaces the picked user.
      expect(shop.wpUser).toBeNull();
      const expected = args.map((arg) => `arg: ${arg}\n`).join('');
      expect(lastCall('shop')).toBe(
        `${expected}user: admin\nallow-root: 0\nenv: WP_CLI_CONFIG_PATH=/dev/null WP_CLI_REQUIRE=unset\n`,
      );
      expect(existsSync(marker)).toBe(false);
      expect(locked('shop')).toBe(false);
    },
    RUN_TEST_TIMEOUT_MS,
  );

  it(
    'passes WP-CLI’s exit code through, and a site it could not run on is exit 255 with its error',
    async () => {
      // fake-wp: "'nope' is not a registered wp command." (exit 1); unknown commands may write.
      const one = await manager().runWp({ sites: ['shop'] }, ['nope'], { allowWrites: true });
      expect([one.classification, one.exit, one.ok]).toStrictEqual(['may-write', 1, false]);
      const shop = only(one);
      expect([shop.exit, shop.ok, shop.error]).toStrictEqual([1, false, null]);
      expect(shop.stderr).toMatch(/'nope' is not a registered wp command/);
      const several = await manager().runWp({ sites: ['shop', 'down'] }, ['option', 'get', 'siteurl']);
      expect([several.exit, several.ok]).toStrictEqual([1, false]);
      expect(several.sites.map((site) => [site.site, site.exit, site.error?.code ?? null])).toStrictEqual([
        ['shop', 0, null],
        ['down', 255, 'ssh_unreachable'],
      ]);
      const down = several.sites[1];
      expect([down.stdout, down.stderr, down.elapsedMs, down.wpUser]).toStrictEqual([null, null, null, null]);
    },
    RETRY_TEST_TIMEOUT_MS + RUN_TEST_TIMEOUT_MS,
  );

  it(
    'warns when no WordPress user is resolved, and runs without --user',
    async () => {
      const nopick = await manager().runWp({ sites: ['nopick'] }, ['option', 'get', 'siteurl']);
      expect(only(nopick).wpUser).toBeNull();
      expect(only(nopick).warnings.map((w) => w.kind)).toStrictEqual(['wp_user_missing']);
      expect(lastCall('nopick')).toMatch(/\nuser: none\n/);
    },
    RUN_TEST_TIMEOUT_MS,
  );

  it(
    'warns when the site’s timeout is clamped to what a run may take',
    async () => {
      const clamped = await manager().runWp({ sites: ['slowcfg'] }, ['option', 'get', 'siteurl']);
      expect(only(clamped).warnings).toContainEqual({
        kind: 'timeout_clamped',
        message:
          "the site's command_timeout_secs (3600 s) is longer than a wp run may take; 1500 s was used, so " +
          'the command ends before its site lock goes stale',
      });
    },
    RUN_TEST_TIMEOUT_MS,
  );

  it(
    'does not clamp an explicit timeout',
    async () => {
      const explicit = await manager().runWp({ sites: ['slowcfg'] }, ['option', 'get', 'siteurl'], { timeoutSecs: 30 });
      expect(only(explicit).warnings.map((w) => w.kind)).toStrictEqual(['wp_user_missing']);
    },
    RUN_TEST_TIMEOUT_MS,
  );

  it(
    'warns once when sites are one install, and runs on each in turn',
    async () => {
      const install = await manager().runWp({ sites: ['shop', 'alias'] }, ['option', 'get', 'siteurl']);
      expect(install.sites.map((site) => [site.site, site.exit])).toStrictEqual([
        ['shop', 0],
        ['alias', 0],
      ]);
      // The selection's same-install warning is covered by the probes' one.
      expect(install.warnings.map((w) => w.kind)).toStrictEqual(['same_install']);
      expect(install.warnings[0].message).toMatch(/^shop, alias are one WordPress install \(/);
    },
    RUN_TEST_TIMEOUT_MS,
  );

  it(
    'fails a busy site with site_locked after lockWaitSecs',
    async () => {
      expect(locked('busy'), 'busy is already locked').toBe(false);
      const lock = lab.lockDir('busy', tmp);
      await mkdir(lock, { mode: 0o700 });
      try {
        const report = await manager().runWp({ sites: ['busy'] }, ['option', 'get', 'siteurl'], { lockWaitSecs: 0 });
        const busy = only(report);
        expect([busy.exit, busy.error?.code]).toStrictEqual([255, 'site_locked']);
        // The other holder's lock is untouched and the command never ran.
        expect(readdirSync(lock)).toStrictEqual([]);
        expect(wpLog('busy')).not.toMatch(/arg: siteurl\n/);
      } finally {
        await rm(lock, { recursive: true, force: true });
      }
    },
    RUN_TEST_TIMEOUT_MS,
  );

  it(
    'waits up to lockWaitSecs for a busy site lock, then runs once it is released',
    async () => {
      expect(locked('waiting'), 'waiting is already locked').toBe(false);
      const lock = lab.lockDir('waiting', tmp);
      await mkdir(lock, { mode: 0o700 });
      let released = false;
      // Release the lock once the run says it waits for it.
      const onEvent = (err: Error | null, event: { type: string; step?: string | null }) => {
        if (!err && !released && event.type === 'site_step' && event.step?.startsWith('waiting for the site lock')) {
          released = true;
          void rm(lock, { recursive: true, force: true });
        }
      };
      try {
        const report = await manager().runWp({ sites: ['waiting'] }, ['option', 'get', 'siteurl'], { lockWaitSecs: 30 }, onEvent);
        expect(released).toBe(true);
        const waiting = only(report);
        expect([waiting.exit, waiting.error, waiting.stdout]).toStrictEqual([0, null, 'http://lab.test\n']);
        expect(locked('waiting')).toBe(false);
      } finally {
        await rm(lock, { recursive: true, force: true });
      }
    },
    RUN_TEST_TIMEOUT_MS,
  );

  it('rejects a may-write command without allowWrites with ConfirmationRequired before anything runs', async () => {
    const logDir = lab.path('logs-confirm');
    const before = wpLog('shop');
    const sites = manager(logDir, recordedInventory);
    for (const args of [['plugin', 'delete', 'akismet'], ['eval', 'echo 1;'], ['nope']]) {
      for (const options of [undefined, null, {}, { allowWrites: false }]) {
        const error = await rejection(sites.runWp({ sites: ['shop'] }, args, options));
        expect(error.code, args.join(' ')).toBe('ConfirmationRequired');
        expect(error.message).toMatch(/^runWp\(\): `wp .*` may write to the site; pass `allowWrites: true` to run it$/);
      }
    }
    expect(existsSync(logDir) ? readdirSync(logDir) : []).toStrictEqual([]);
    expect(existsSync(sshCalls) ? readFileSync(sshCalls, 'utf8') : '').toBe('');
    expect(wpLog('shop')).toBe(before);
  });

  it('rejects, never throws, when reading an argument or option throws', async () => {
    const sites = manager(undefined, recordedInventory);
    const boom = () => {
      throw new Error('boom');
    };
    const args = ['option', 'get'];
    Object.defineProperty(args, 2, { get: boom, enumerable: true });
    const options = Object.defineProperty({}, 'allowWrites', { get: boom, enumerable: true });
    const targets = Object.defineProperty({}, 'sites', { get: boom, enumerable: true });
    const calls: [string, () => Promise<unknown>][] = [
      ['args', () => sites.runWp({ sites: ['shop'] }, args)],
      ['options', () => sites.runWp({ sites: ['shop'] }, ['plugin', 'list'], options as never)],
      ['targets', () => sites.runWp(targets as never, ['plugin', 'list'])],
      // The older methods share the fix.
      ['probe targets', () => sites.probe(targets as never)],
    ];
    for (const [name, call] of calls) {
      let promise: Promise<unknown> | undefined;
      expect(() => {
        promise = call();
      }, name).not.toThrow();
      const error = await rejection(promise!);
      expect([error.code, error.message], name).toStrictEqual(['InvalidArg', 'an argument threw while it was read: boom']);
    }
    expect(existsSync(sshCalls) ? readFileSync(sshCalls, 'utf8') : '').toBe('');
  });

  it('rejects refused commands and bad input with InvalidArg, with no log and no ssh call', async () => {
    const logDir = lab.path('logs-refused');
    const before = wpLog('shop');
    const sites = manager(logDir, recordedInventory);
    const target = { sites: ['shop'] };
    // Each call starts only when awaited: a rejection never waits unhandled.
    const refused: [string, () => Promise<unknown>, RegExp][] = [
      ['--exec', () => sites.runWp(target, ['option', 'get', '--exec=system("id");'], { allowWrites: true }), /args\[2\]/],
      ['--require', () => sites.runWp(target, ['--require=/tmp/x.php', 'plugin', 'list']), /args\[0\]/],
      ['shell', () => sites.runWp(target, ['shell'], { allowWrites: true }), /'wp shell' is interactive/],
      ['empty', () => sites.runWp(target, []), /no WP-CLI command was given/],
      ['no args', () => sites.runWp(target, undefined as never), /^runWp\(\): `args` is required$/],
      ['args not an array', () => sites.runWp(target, 'plugin list' as never), /`args` must be a plain array of strings, got a string$/],
      ['lone surrogate', () => sites.runWp(target, ['eval', '\uDC00']), /`args\[1\]` holds a lone UTF-16 surrogate/],
      ['timeout 0', () => sites.runWp(target, ['plugin', 'list'], { timeoutSecs: 0 }), /from 1 to 1500, got 0$/],
      ['timeout 1501', () => sites.runWp(target, ['plugin', 'list'], { timeoutSecs: 1501 }), /from 1 to 1500, got 1501$/],
      ['timeout 1.5', () => sites.runWp(target, ['plugin', 'list'], { timeoutSecs: 1.5 }), /got 1\.5$/],
      ['lockWait -1', () => sites.runWp(target, ['plugin', 'list'], { lockWaitSecs: -1 }), /`options\.lockWaitSecs` must be a whole number of seconds from 0 to 86400, got -1$/],
      ['lockWait 86401', () => sites.runWp(target, ['plugin', 'list'], { lockWaitSecs: 86_401 }), /`options\.lockWaitSecs` must be a whole number of seconds from 0 to 86400, got 86401$/],
      ['unknown option', () => sites.runWp(target, ['plugin', 'list'], { timeout: 5 } as never), /unknown/],
      ['allowWrites type', () => sites.runWp(target, ['plugin', 'list'], { allowWrites: 'yes' } as never), /allowWrites/],
      ['unknown site', () => sites.runWp({ sites: ['ghost'] }, ['plugin', 'list']), /ghost/],
      ['no target', () => sites.runWp({}, ['plugin', 'list']), /name/],
      ['onEvent', () => sites.runWp(target, ['plugin', 'list'], null, 5 as never), /^runWp\(\): `onEvent` must be a function/],
      // A refused command is refused before the confirmation is asked for.
      ['refused may-write', () => sites.runWp(target, ['eval', '--require=x']), /args\[1\]/],
      ['argument too long', () => sites.runWp(target, ['eval', 'a'.repeat(131_072)], { allowWrites: true }), /args\[1\].*131072 bytes/],
      ['NUL', () => sites.runWp(target, ['option', 'get', 'a\0b']), /args\[2\].*NUL/],
    ];
    for (const [name, call, message] of refused) {
      const error = await rejection(call());
      expect(error.code, name).toBe('InvalidArg');
      expect(error.message, name).toMatch(message);
    }
    expect(existsSync(logDir) ? readdirSync(logDir) : []).toStrictEqual([]);
    expect(existsSync(sshCalls) ? readFileSync(sshCalls, 'utf8') : '').toBe('');
    expect(wpLog('shop')).toBe(before);
    // Control: the recording ssh does see a call that runs.
    const ran = await sites.runWp(target, ['option', 'get', 'siteurl']);
    expect(only(ran).exit).toBe(0);
    expect(readFileSync(sshCalls, 'utf8')).not.toBe('');
    await rm(sshCalls, { force: true });
  }, RUN_TEST_TIMEOUT_MS);

  it(
    'process.exit() mid-run kills the remote command and leaves the site lock',
    async () => {
      // A server whose `wp` stalls in `eval stall` (recording its PID).
      const pidFile = lab.path('wp.pid');
      const stallingWp = lab.path('stalling-wp');
      const fakeWp = realpathSync(join(FAKES, 'fake-wp'));
      await writeFile(
        stallingWp,
        `#!/bin/sh\ncase " $* " in *" eval stall "*) echo $$ > '${pidFile}'; sleep 30 ;; esac\nexec '${fakeWp}' "$@"\n`,
        { mode: 0o755 },
      );
      await lab.bin('bin-stall', stallingWp);
      await lab.sshConfig('ssh_config_stall', '', 'bin-stall');
      await lab.wordpress('stalled');
      const stall = { id: 'stall', host: 'stall.test', ssh: { ssh_config_file: lab.path('ssh_config_stall') } };
      const stallInventory = await lab.inventory(
        [lab.site('stalled', 'stalled', 'stall', { remote_tmp_dir: tmp })],
        'inventory-stall.json',
        realpathSync(join(FAKES, 'fake-ssh')),
        [stall],
        [],
      );
      const child = runStrictNode(
        `
        ${PROCESS_PRELUDE}
        const { SiteManager } = require(ADDON);
        const { inventory, control, pidFile } = ${JSON.stringify({ inventory: stallInventory, control, pidFile })};
        (async () => {
          SiteManager.create({ inventory, controlDir: control })
            .runWp({ sites: ['stalled'] }, ['eval', 'stall'], { allowWrites: true }).catch(() => {});
          let wp = 0;
          for (let i = 0; i < 2250 && !wp; i += 1) {
            const text = fs.existsSync(pidFile) ? fs.readFileSync(pidFile, 'utf8') : '';
            if (text.endsWith('\\n')) wp = Number(text.trim());
            else await sleep(20);
          }
          if (!wp) throw new Error('the command never started');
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
      // The command may still have been running: its lock is left for its holder.
      expect(existsSync(join(lab.lockDir('stalled', tmp), 'holder'))).toBe(true);
      // Its holder is gone (stopped above): free it for the lock guard.
      await rm(lab.lockDir('stalled', tmp), { recursive: true, force: true });
    },
    RUN_TEST_TIMEOUT_MS + STALL_CHILD_TIMEOUT_MS,
  );

  it(
    'process.exit() while waiting for a busy lock (lockWaitSecs) exits cleanly and runs nothing',
    async () => {
      await lab.wordpress('waited');
      const lock = lab.lockDir('waited', tmp);
      await mkdir(lock, { mode: 0o700 });
      const waitInventory = await lab.inventory(
        [lab.site('waited', 'waited', 'lab', { remote_tmp_dir: tmp })],
        'inventory-wait.json',
        realpathSync(join(FAKES, 'fake-ssh')),
        [],
        [],
      );
      try {
        const child = runStrictNode(
          `
          const { SiteManager } = require(ADDON);
          const fs = require('node:fs');
          const { inventory, control } = ${JSON.stringify({ inventory: waitInventory, control })};
          SiteManager.create({ inventory, controlDir: control })
            .runWp({ sites: ['waited'] }, ['option', 'get', 'siteurl'], { lockWaitSecs: 600 }, (err, event) => {
              if (!err && event.type === 'site_step' && (event.step || '').startsWith('waiting for the site lock')) {
                fs.writeSync(1, 'waiting');
                process.exit(0);
              }
            })
            .then(() => { console.error('the run ended'); process.exitCode = 2; }, (e) => { console.error(e); process.exitCode = 2; });
        `,
          undefined,
          STALL_CHILD_TIMEOUT_MS,
        );
        expect(exitOf(child)).toStrictEqual(CLEAN_EXIT);
        expect(String(child.stdout)).toBe('waiting');
        // The other holder's lock is untouched and the command never ran.
        expect(readdirSync(lock)).toStrictEqual([]);
        expect(wpLog('waited')).not.toMatch(/arg: siteurl\n/);
      } finally {
        await rm(lock, { recursive: true, force: true });
      }
    },
    RUN_TEST_TIMEOUT_MS + STALL_CHILD_TIMEOUT_MS,
  );
});
