// The hermetic lab of the SiteManager tests (plan §12): the inventory points
// `defaults.ssh.binary` at the committed `fake-ssh`, which runs each remote
// command on this machine with `PATH` set to a lab `bin/` of real tools plus
// `fake-sudo` (as `sudo`) and `fake-wp` (as `wp`). Each "site" is a
// directory of this lab; `.fake-wp/` holds what WP-CLI reports. Unix only
// (the fakes are POSIX shell scripts).

import { createHash } from 'node:crypto';
import { existsSync, readFileSync, realpathSync, statSync } from 'node:fs';
import { chmod, chown, mkdir, mkdtemp, symlink, writeFile } from 'node:fs/promises';
import { userInfo } from 'node:os';
import { delimiter, dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import type { JsSiteEvent } from '../index.js';

/** The committed fake programs. */
export const FAKES = join(dirname(fileURLToPath(import.meta.url)), '..', 'tests', 'support', 'fake-remote');

/**
 * The real tools the "server" may run: the probe's, the site lock's script
 * (plan §6.13), the ownership check and repairs (plan §6.8) and staging
 * (plan §6.6; no checksum tool, so uploads are checked by size, a warning).
 */
export const TOOLS = [
  'sh', 'id', 'stat', 'readlink', 'printenv', 'env', 'test', 'df', 'grep', 'cat', 'sleep',
  'ls', 'mkdir', 'mv', 'rm', 'rmdir', 'mktemp', 'find', 'sed', 'head', 'date', 'touch',
  'chgrp', 'chmod', 'tee', 'wc', 'awk',
];

/**
 * The wall time budgeted for one lab-backed SiteManager call: a probe (five
 * fake-ssh calls) and its commands, up to ~8 fake-ssh calls of dozens of
 * execs each. Idle: ~0.1 s per fake-ssh call, ~1.5 s per SiteManager call.
 * Measured with an endpoint scanner checking every exec: up to 3.7 s per
 * fake-ssh call, ~7 s per probe, 9–11 s per run, over 8 s per `isActive()`.
 * 20 s is ~2× the worst measured call, and one call still fits vitest's 30 s
 * default. Test budgets are small multiples of it: a real hang still fails.
 */
export const LAB_CALL_WORST_MS = 20_000;

/**
 * A test of up to three lab calls, or of a read that retries an unreachable
 * site (1 s and 3 s of delays; a refused connection fails fast) beside them.
 */
export const RETRY_TEST_TIMEOUT_MS = 3 * LAB_CALL_WORST_MS;

/** Where `program` is on this machine's PATH. */
export function which(program: string): string | undefined {
  for (const dir of (process.env.PATH ?? '').split(delimiter)) {
    const candidate = join(dir, program);
    if (existsSync(candidate) && statSync(candidate).isFile()) return candidate;
  }
  return undefined;
}

/** The first tool this machine lacks (the lab cannot run then). */
export const missingTool = TOOLS.find((tool) => which(tool) === undefined);

/** The lab: a fake server's tools, WordPress roots and an inventory. */
export class Lab {
  constructor(readonly base: string) {}

  /** A new lab under /tmp (`0700`) with every tool, fake-sudo, fake-wp, a key and `ssh_config`. */
  static async create(prefix: string): Promise<Lab> {
    const base = realpathSync(await mkdtemp(`/tmp/${prefix}`));
    await chmod(base, 0o700);
    const lab = new Lab(base);
    await lab.bin('bin');
    await writeFile(lab.path('id_ed25519'), 'not a real key\n');
    await lab.sshConfig('ssh_config');
    return lab;
  }

  /** `name` in the lab. */
  path(name: string): string {
    return join(this.base, name);
  }

  /** A server's tool directory `name`: every tool, fake-sudo (any command allowed) and `wp` (default fake-wp). */
  async bin(name: string, wp = realpathSync(join(FAKES, 'fake-wp'))): Promise<void> {
    const bin = this.path(name);
    await mkdir(bin);
    for (const tool of TOOLS) await symlink(which(tool)!, join(bin, tool));
    await symlink(realpathSync(join(FAKES, 'fake-sudo')), join(bin, 'sudo'));
    await symlink(wp, join(bin, 'wp'));
    await writeFile(join(bin, 'sudo-policy'), `allow ${userInfo().username}:*\n`);
  }

  /** A WordPress root at `name`, owned by this user's group, reporting its own plugins directory. */
  async wordpress(name: string, plugins?: string, facts: object = {}): Promise<void> {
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
    const all = {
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
      ...facts,
    };
    await writeFile(join(root, '.fake-wp/facts.json'), JSON.stringify(all));
    if (plugins !== undefined) await writeFile(join(root, '.fake-wp/plugins'), plugins);
  }

  /**
   * A site at `name` whose plugins are fake-wp's `plugins` state (`SLUG
   * STATUS` lines): each a folder with its main file (`0755`/`0644`, this
   * user's group), BackWPup Pro with its pro-en license marker. `facts`
   * overrides the site facts (`disallow_file_mods`, …).
   */
  async lifecycleSite(name: string, plugins: string, facts: object = {}): Promise<void> {
    await this.wordpress(name, plugins, facts);
    for (const slug of plugins.split('\n').filter(Boolean).map((line) => line.split(' ')[0])) {
      const folder = this.path(`${name}/wp-content/plugins/${slug}`);
      await mkdir(folder);
      const main = join(folder, `${slug}.php`);
      await writeFile(main, '<?php\n');
      for (const [path, mode] of [
        [folder, 0o755],
        [main, 0o644],
      ] as const) {
        await chown(path, process.getuid!(), process.getgid!());
        await chmod(path, mode);
      }
    }
    if (plugins.includes('backwpup-pro ')) {
      const dir = this.path(`${name}/wp-content/plugins/backwpup-pro/inc/Pro/License`);
      await mkdir(dir, { recursive: true });
      await writeFile(join(dir, 'License.php'), "<?php $u = 'https://backwpup.com/';\n");
    }
  }

  /** fake-wp's `plugins` state of site `name` now. */
  wpPlugins(name: string): string {
    return readFileSync(this.path(`${name}/.fake-wp/plugins`), 'utf8');
  }

  /** The `wp` calls fake-wp saw on site `name`, each as its arguments joined by spaces. */
  wpCalls(name: string): string[] {
    let log = '';
    try {
      log = readFileSync(this.path(`${name}/.fake-wp/log`), 'utf8');
    } catch {
      return [];
    }
    return log
      .split('end\n')
      .filter((call) => call.trim() !== '')
      .map((call) =>
        call
          .split('\n')
          .filter((line) => line.startsWith('arg: '))
          .map((line) => line.slice('arg: '.length))
          .join(' '),
      );
  }

  /**
   * The site lock of site `name` in `tmp` (plan §6.13): `apvm-lock-` and
   * 16 hex digits of the SHA-256 of its plugins directory.
   */
  lockDir(name: string, tmp: string): string {
    const plugins = this.path(`${name}/wp-content/plugins`);
    const digest = createHash('sha256').update(plugins).digest('hex').slice(0, 16);
    return join(tmp, `apvm-lock-${digest}`);
  }

  /** An ssh_config `name` (0600) with fake-ssh's `path` directive (default the lab's `bin`) and `extra` directives. */
  async sshConfig(name: string, extra = '', bin = 'bin'): Promise<void> {
    await writeFile(this.path(name), `#fake-ssh: path ${this.path(bin)}\n${extra}`, { mode: 0o600 });
    await chmod(this.path(name), 0o600);
  }

  /**
   * The inventory file `name`: server `lab` (fake-ssh), server `down`
   * (refused), server `slow` (stalls 30 s before running anything),
   * `servers` added, `sites` and `groups` (default: `qa` of `de` and
   * `en`), all reached through `binary` (default: fake-ssh itself).
   */
  async inventory(
    sites: object[],
    name = 'inventory.json',
    binary = realpathSync(join(FAKES, 'fake-ssh')),
    servers: object[] = [],
    groups: object[] = [{ id: 'qa', sites: ['de', 'en'] }],
  ): Promise<string> {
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
        ...servers,
      ],
      sites,
      groups,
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
export function recorder(): { events: JsSiteEvent[]; onEvent: (err: Error | null, event: JsSiteEvent) => void } {
  const events: JsSiteEvent[] = [];
  return { events, onEvent: (err, event) => !err && events.push(event) };
}

/** Wait until the queued events reach the callback (they are delivered on later ticks). */
export async function settle(): Promise<void> {
  await new Promise((resolve) => setImmediate(resolve));
}

/**
 * Whether `name` is a run log of `operation`: `<UTC second>-<operation>.log`,
 * or `<UTC second>-<operation>-<n>.log` for the n-th run started in the same
 * second (so `-install.log` alone misses a same-second second run).
 */
export function isRunLogOf(name: string, operation: string): boolean {
  return new RegExp(`^\\d{4}-\\d{2}-\\d{2}T\\d{2}-\\d{2}-\\d{2}Z-${operation}(-[1-9]\\d*)?\\.log$`).test(name);
}

/** The rejection's `err.code` and message. */
export async function rejection(promise: Promise<unknown>): Promise<{ code?: string; message: string }> {
  try {
    await promise;
  } catch (e) {
    return e as { code?: string; message: string };
  }
  throw new Error('expected a rejection');
}

/** The thrown error's `err.code` and message. */
export function thrown(call: () => unknown): { code?: string; message: string } {
  try {
    call();
  } catch (e) {
    return e as { code?: string; message: string };
  }
  throw new Error('expected a throw');
}
