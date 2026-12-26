import { describe, it, expect, vi } from 'vitest';
import { Apvm, type JsBuildEvent } from '../index.js';
import { execFileSync } from 'node:child_process';
import { existsSync, realpathSync } from 'node:fs';
import { mkdtemp, readdir, stat } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { removeBestEffort } from './cleanup.js';
import { CLEAN_EXIT, exitOf, HANGING_GIT, runStrictNode } from './processes.js';

// =============================================================================
// Apvm.create() — Async factory
// =============================================================================

describe('Apvm.create()', () => {
  it('creates an instance with empty config (default cache dir)', async () => {
    const apvm = await Apvm.create({});
    expect(apvm).toBeInstanceOf(Apvm);
  });
  it('creates an instance without passing config (Should create default)', async () => {
    const apvm = await Apvm.create();
    expect(apvm).toBeInstanceOf(Apvm);
  });
  it('creates an instance with explicit cacheDir', async () => {
    const apvm = await Apvm.create({ cacheDir: '/tmp/apvm-test-cache' });
    expect(apvm).toBeInstanceOf(Apvm);
  });

  it('creates an instance with caching disabled', async () => {
    const apvm = await Apvm.create({ cacheEnabled: false });
    expect(apvm).toBeInstanceOf(Apvm);
  });

  it('creates an instance with cacheDir and githubToken', async () => {
    const apvm = await Apvm.create({
      cacheDir: '/tmp/apvm-test-cache',
      githubToken: 'ghp_test_fake_token_value',
    });
    expect(apvm).toBeInstanceOf(Apvm);
  });

  it('creates an instance with only githubToken (default cache dir)', async () => {
    const apvm = await Apvm.create({ githubToken: 'ghp_test_fake_token_value' });
    expect(apvm).toBeInstanceOf(Apvm);
  });

  it('takes an empty githubToken as no token', async () => {
    const apvm = await Apvm.create({ githubToken: '' });
    expect(apvm.hasToken()).toBe(false);
    expect(apvm.tokenSource()).toBeNull();
  });

  it('rejects a token that cannot be sent, without quoting it', async () => {
    for (const [githubToken, reason] of [
      ['ghp_SECRET\r', 'line break'],
      ['ghp_SECRET\u001b', 'control character'],
      ['ghp_SECRETé', 'non-ASCII character'],
      [' ', 'blank'],
    ]) {
      for (const make of [
        () => Apvm.create({ githubToken }),
        () => Apvm.createWithTokenResolution({ githubToken }),
      ]) {
        const error = await make().catch((e: unknown) => e);
        expect(error).toBeInstanceOf(Error);
        const { code, message } = error as Error & { code: string };
        expect(code).toBe('InvalidArg');
        expect(message).toContain('the GitHub token (source: githubToken option) cannot be used');
        expect(message).toContain(reason);
        expect(message).not.toContain('SECRET');
      }
    }
  });
});

// =============================================================================
// Apvm.createWithTokenResolution() — Async factory
// =============================================================================

// Resolving a token runs `gh auth token` when none is configured (as on CI).
// On a cold, busy Windows runner the suite's first call took 13–21 s in CI,
// close to the 30 s default — most likely that first `gh` start, the one step
// `create()` (under 1 s there) does not take: allow more.
describe('Apvm.createWithTokenResolution()', { timeout: 90_000 }, () => {
  it('creates an instance with empty config', async () => {
    const apvm = await Apvm.createWithTokenResolution({});
    expect(apvm).toBeInstanceOf(Apvm);
  });

  it('creates an instance with explicit cacheDir', async () => {
    const apvm = await Apvm.createWithTokenResolution({
      cacheDir: '/tmp/apvm-test-cache',
    });
    expect(apvm).toBeInstanceOf(Apvm);
  });

  it('creates an instance with explicit token (skips resolution)', async () => {
    const apvm = await Apvm.createWithTokenResolution({
      githubToken: 'ghp_test_fake_token_value',
    });
    expect(apvm).toBeInstanceOf(Apvm);
    expect(apvm.hasToken()).toBe(true);
    expect(apvm.tokenSource()).toBe('config file');
  });
});

// =============================================================================
// Token methods
// =============================================================================

describe('Token methods', () => {
  it('hasToken() returns false when no token provided', async () => {
    const apvm = await Apvm.create({});
    expect(apvm.hasToken()).toBe(false);
  });

  it('hasToken() returns true when token provided in config', async () => {
    const apvm = await Apvm.create({ githubToken: 'ghp_test_token' });
    expect(apvm.hasToken()).toBe(true);
  });

  it('tokenSource() returns null when no token', async () => {
    const apvm = await Apvm.create({});
    expect(apvm.tokenSource()).toBeNull();
  });

  it('tokenSource() returns "config file" when token set via config', async () => {
    const apvm = await Apvm.create({ githubToken: 'ghp_test_token' });
    expect(apvm.tokenSource()).toBe('config file');
  });
});

// =============================================================================
// Project listing
// =============================================================================

describe('listProjects()', () => {
  it('returns an array of project names', async () => {
    const apvm = await Apvm.create({});
    const projects = apvm.listProjects();
    expect(Array.isArray(projects)).toBe(true);
    expect(projects.length).toBeGreaterThan(0);
  });

  it('includes known projects', async () => {
    const apvm = await Apvm.create({});
    const projects = apvm.listProjects();
    expect(projects).toContain('wp-rocket');
    expect(projects).toContain('backwpup');
    expect(projects).toContain('imagify');
  });

  it('returns strings for all entries', async () => {
    const apvm = await Apvm.create({});
    const projects = apvm.listProjects();
    for (const project of projects) {
      expect(typeof project).toBe('string');
    }
  });
});

// =============================================================================
// Build process — basic functionality (not error handling)
// =============================================================================
describe('build() basic functionality', () => {
    it('builds wp-rocket from develop and writes artifacts to a unique temp output directory', async () => {
    let tempRoot = '';

    try {
      tempRoot = await mkdtemp(join(tmpdir(), 'apvm-build-it-'));
      const outputDir = join(tempRoot, 'output');
      const apvm = await Apvm.create({});

      const output = await apvm.buildFromBranch('wp-rocket', 'develop', outputDir);

      expect(output).toBeTruthy();
      expect(output.result).toBeTruthy();
      expect(output.result.artifacts.length).toBeGreaterThan(0);
      expect(output.description.length).toBeGreaterThan(0);
      expect(output.commit.length).toBeGreaterThan(0);
      expect(output.commitShort.length).toBeGreaterThan(0);

      // Cache metadata: fromCache depends on the machine's cache state, but
      // must be a boolean.
      expect(typeof output.fromCache).toBe('boolean');
      for (const artifact of output.result.artifacts) {
        expect(['built', 'cache', 'downloaded']).toContain(artifact.origin);
      }

      const outputDirResolved = resolve(outputDir);
      const artifactsInOutput = await readdir(outputDir);
      expect(artifactsInOutput.length).toBeGreaterThan(0);

      for (const artifact of output.result.artifacts) {
        expect(artifact.filename.length).toBeGreaterThan(0);
        const expectedOutputPath = join(outputDir, artifact.filename);
        const expectedOutputPathResolved = resolve(expectedOutputPath);
        expect(expectedOutputPathResolved.startsWith(outputDirResolved)).toBe(true);

        const fileStat = await stat(expectedOutputPath);
        expect(fileStat.isFile()).toBe(true);
        expect(fileStat.size).toBeGreaterThan(0);
      }
    } finally {
      if (tempRoot) {
        await removeBestEffort(tempRoot, 'apvm.test');
      }
    }
  }, 10 * 60_000);

  // Imagify is Unix-only: it delegates packaging to its official Bash script
  // (bin/build-zip.sh), which needs bash/rsync/zip. Skip on Windows, mirroring
  // the Rust `imagify_build_e2e` integration test (itself `#![cfg(unix)]`).
  // The Windows path is covered by the rejection test below.
  it.skipIf(process.platform === 'win32')('builds imagify from develop and writes a versioned imagify-<version>.zip artifact', async () => {
    let tempRoot = '';

    try {
      tempRoot = await mkdtemp(join(tmpdir(), 'apvm-build-imagify-'));
      const outputDir = join(tempRoot, 'output');
      const apvm = await Apvm.create({});

      const output = await apvm.buildFromBranch('imagify', 'develop', outputDir);

      expect(output).toBeTruthy();
      expect(output.result).toBeTruthy();
      // Imagify is single-variant: exactly one artifact.
      expect(output.result.artifacts.length).toBe(1);
      expect(output.description.length).toBeGreaterThan(0);
      expect(output.commit.length).toBeGreaterThan(0);
      expect(output.commitShort.length).toBeGreaterThan(0);

      // No version pinned, so it is auto-detected from imagify.php with no
      // source override.
      expect(typeof output.fromCache).toBe('boolean');

      const outputDirResolved = resolve(outputDir);
      const artifactsInOutput = await readdir(outputDir);
      expect(artifactsInOutput.length).toBe(1);

      const artifact = output.result.artifacts[0];
      expect(['built', 'cache', 'downloaded']).toContain(artifact.origin);

      // The delivered file must be named imagify-<version>.zip (versioned,
      // matching the WP Rocket convention) — never the script's default
      // imagify.zip.
      expect(artifact.filename).toMatch(/^imagify-.+\.zip$/);
      expect(artifact.filename).toBe(`imagify-${output.result.version}.zip`);

      const expectedOutputPath = join(outputDir, artifact.filename);
      const expectedOutputPathResolved = resolve(expectedOutputPath);
      expect(expectedOutputPathResolved.startsWith(outputDirResolved)).toBe(true);

      const fileStat = await stat(expectedOutputPath);
      expect(fileStat.isFile()).toBe(true);
      expect(fileStat.size).toBeGreaterThan(0);
    } finally {
      if (tempRoot) {
        await removeBestEffort(tempRoot, 'apvm.test');
      }
    }
  }, 10 * 60_000);

  // Windows counterpart of the skipped Imagify build above: the core gate must
  // reject an Imagify build up front — before any network/clone work — with a
  // clear, actionable message. No network needed, so this stays fast.
  it.runIf(process.platform === 'win32')(
    'rejects an imagify build on Windows with a clear, actionable message',
    async () => {
      const apvm = await Apvm.create({});
      const outputDir = join(tmpdir(), 'apvm-imagify-win-unsupported');
      await expect(apvm.buildFromBranch('imagify', 'develop', outputDir)).rejects.toThrow(
        /not supported on/i,
      );
    },
  );
});
// =============================================================================
// Build error handling
// =============================================================================

describe('build() error handling', () => {
  it('rejects with error for unknown project', async () => {
    const apvm = await Apvm.create({});
    await expect(
      apvm.build({
        project: 'nonexistent-plugin',
        gitRef: 'pr:1',
        outputDir: '/tmp/output',
      }),
    ).rejects.toThrow();
  });

  it('rejects with error for empty project name', async () => {
    const apvm = await Apvm.create({});
    await expect(
      apvm.build({
        project: '',
        gitRef: 'pr:1',
        outputDir: '/tmp/output',
      }),
    ).rejects.toThrow();
  });
});

// =============================================================================
// Convenience build methods — error handling
// =============================================================================

describe('Convenience build methods error handling', () => {
  it('buildFromPr() rejects for unknown project', async () => {
    const apvm = await Apvm.create({});
    await expect(
      apvm.buildFromPr('nonexistent-plugin', 1, '/tmp/output'),
    ).rejects.toThrow();
  });

  it('buildFromBranch() rejects for unknown project', async () => {
    const apvm = await Apvm.create({});
    await expect(
      apvm.buildFromBranch('nonexistent-plugin', 'main', '/tmp/output'),
    ).rejects.toThrow();
  });

  it('buildFromTag() rejects for unknown project', async () => {
    const apvm = await Apvm.create({});
    await expect(
      apvm.buildFromTag('nonexistent-plugin', 'v1.0.0', '/tmp/output'),
    ).rejects.toThrow();
  });

  it('buildFromCommit() rejects for unknown project', async () => {
    const apvm = await Apvm.create({});
    await expect(
      apvm.buildFromCommit('nonexistent-plugin', 'abc1234', '/tmp/output'),
    ).rejects.toThrow();
  });
});

// =============================================================================
// Build options validation — edge cases
// =============================================================================

describe('build() options validation', () => {
  it('rejects with error for empty outputDir', async () => {
    const apvm = await Apvm.create({});
    await expect(
      apvm.build({
        project: 'wp-rocket',
        gitRef: 'pr:1',
        outputDir: '',
      }),
    ).rejects.toThrow();
  });

  it('rejects with error for empty gitRef', async () => {
    const apvm = await Apvm.create({});
    await expect(
      apvm.build({
        project: 'wp-rocket',
        gitRef: '',
        outputDir: '/tmp/output',
      }),
    ).rejects.toThrow();
  });
});

// =============================================================================
// Convenience build methods — argument types
// =============================================================================

describe('Convenience build methods accept optional params', () => {
  it('buildFromPr() accepts version and variants', async () => {
    const apvm = await Apvm.create({});
    // Should fail because project doesn't exist, but shows the signature works
    await expect(
      apvm.buildFromPr('nonexistent-plugin', 1, '/tmp/output', '5.1.0', ['free']),
    ).rejects.toThrow();
  });

  it('buildFromBranch() accepts version and variants', async () => {
    const apvm = await Apvm.create({});
    await expect(
      apvm.buildFromBranch('nonexistent-plugin', 'main', '/tmp/output', '5.1.0', ['free']),
    ).rejects.toThrow();
  });

  it('buildFromTag() accepts version and variants', async () => {
    const apvm = await Apvm.create({});
    await expect(
      apvm.buildFromTag('nonexistent-plugin', 'v1.0.0', '/tmp/output', '5.1.0', ['free']),
    ).rejects.toThrow();
  });

  it('buildFromCommit() accepts version and variants', async () => {
    const apvm = await Apvm.create({});
    await expect(
      apvm.buildFromCommit('nonexistent-plugin', 'abc1234', '/tmp/output', '5.1.0', ['free']),
    ).rejects.toThrow();
  });
});

// =============================================================================
// Project listing — structure validation
// =============================================================================

describe('listProjects() structure', () => {
  it('returns at least 2 known projects', async () => {
    const apvm = await Apvm.create({});
    const projects = apvm.listProjects();
    expect(projects.length).toBeGreaterThanOrEqual(2);
  });

  it('project names are non-empty strings', async () => {
    const apvm = await Apvm.create({});
    const projects = apvm.listProjects();
    for (const p of projects) {
      expect(p.length).toBeGreaterThan(0);
      expect(p.trim()).toBe(p);
    }
  });
});

// =============================================================================
// Token resolution — environment variables
// =============================================================================

describe('createWithTokenResolution() token sources', () => {
  it('rejects a GITHUB_TOKEN that cannot be sent, naming it', async () => {
    const original = process.env.GITHUB_TOKEN;
    try {
      process.env.GITHUB_TOKEN = 'ghp_SECRET\r';
      const error = await Apvm.createWithTokenResolution({}).catch((e: unknown) => e);
      expect(error).toBeInstanceOf(Error);
      const { code, message } = error as Error & { code: string };
      expect(code).toBe('InvalidArg');
      expect(message).toContain('the GitHub token (source: GITHUB_TOKEN env) cannot be used');
      expect(message).not.toContain('SECRET');
    } finally {
      if (original !== undefined) {
        process.env.GITHUB_TOKEN = original;
      } else {
        delete process.env.GITHUB_TOKEN;
      }
    }
  });

  it('picks up GITHUB_TOKEN env var', async () => {
    const original = process.env.GITHUB_TOKEN;
    try {
      process.env.GITHUB_TOKEN = 'ghp_env_test_token';
      // Pass no config token so env var resolution is reached
      const apvm = await Apvm.createWithTokenResolution({});
      expect(apvm.hasToken()).toBe(true);
      expect(apvm.tokenSource()).toBe('GITHUB_TOKEN env');
    } finally {
      if (original !== undefined) {
        process.env.GITHUB_TOKEN = original;
      } else {
        delete process.env.GITHUB_TOKEN;
      }
    }
  });

  it('explicit token overrides env var', async () => {
    const original = process.env.GITHUB_TOKEN;
    try {
      process.env.GITHUB_TOKEN = 'ghp_env_token';
      const apvm = await Apvm.createWithTokenResolution({
        githubToken: 'ghp_explicit_token',
      });
      expect(apvm.hasToken()).toBe(true);
      expect(apvm.tokenSource()).toBe('config file');
    } finally {
      if (original !== undefined) {
        process.env.GITHUB_TOKEN = original;
      } else {
        delete process.env.GITHUB_TOKEN;
      }
    }
  });
});

// =============================================================================
// Apvm.create() — config edge cases
// =============================================================================

describe('Apvm.create() config edge cases', () => {
  it('creates with undefined config', async () => {
    const apvm = await Apvm.create(undefined);
    expect(apvm).toBeInstanceOf(Apvm);
  });

  it('creates with null config', async () => {
    const apvm = await Apvm.create(null);
    expect(apvm).toBeInstanceOf(Apvm);
  });
});

// =============================================================================
// warmCache() — primes the cache, delivers no output
// =============================================================================

describe('warmCache() basic functionality', () => {
  it('warms wp-rocket from develop, then a build of the same ref is a full cache hit', async () => {
    let tempRoot = '';
    try {
      tempRoot = await mkdtemp(join(tmpdir(), 'apvm-warm-it-'));
      const apvm = await Apvm.create({});

      // Warm the cache. There is no outputDir — warming delivers nothing.
      const warm = await apvm.warmCache({ project: 'wp-rocket', gitRef: 'branch:develop' });
      expect(warm).toBeTruthy();
      expect(warm.result).toBeTruthy();
      expect(warm.result.artifacts.length).toBeGreaterThan(0);
      expect(warm.commit.length).toBeGreaterThan(0);

      for (const artifact of warm.result.artifacts) {
        // Provenance distinguishes reused vs. freshly built/downloaded — all
        // are cached once the warm resolves.
        expect(['built', 'cache', 'downloaded']).toContain(artifact.origin);
        // Every warmed artifact exists on disk (inside the cache).
        const fileStat = await stat(artifact.path);
        expect(fileStat.isFile()).toBe(true);
        expect(fileStat.size).toBeGreaterThan(0);
      }

      // A subsequent build of the same ref must be served entirely from the
      // cache — proof the warm populated it.
      const outputDir = join(tempRoot, 'output');
      const build = await apvm.buildFromBranch('wp-rocket', 'develop', outputDir);
      expect(build.fromCache).toBe(true);
      for (const artifact of build.result.artifacts) {
        expect(artifact.origin).toBe('cache');
      }

      // apvm.cache() maintains the very cache the instance built into.
      const cacheDir = apvm.cache().dir();
      for (const artifact of warm.result.artifacts) {
        expect(artifact.path.startsWith(cacheDir)).toBe(true);
      }
      const usage = await apvm.cache().info();
      expect(usage.exists).toBe(true);
      expect(usage.projects.map((p) => p.project)).toContain('wp-rocket');
    } finally {
      if (tempRoot) {
        await removeBestEffort(tempRoot, 'apvm.test');
      }
    }
  }, 10 * 60_000);
});

describe('warmCache() error handling', () => {
  it('rejects with error for unknown project', async () => {
    const apvm = await Apvm.create({});
    await expect(
      apvm.warmCache({ project: 'nonexistent-plugin', gitRef: 'branch:develop' }),
    ).rejects.toThrow();
  });

  it('rejects with error for empty project name', async () => {
    const apvm = await Apvm.create({});
    await expect(apvm.warmCache({ project: '', gitRef: 'branch:develop' })).rejects.toThrow();
  });

  it('rejects with error for empty gitRef', async () => {
    const apvm = await Apvm.create({});
    await expect(apvm.warmCache({ project: 'wp-rocket', gitRef: '' })).rejects.toThrow();
  });

  it('accepts version and variants in options (signature check)', async () => {
    const apvm = await Apvm.create({});
    // Rejects because the project doesn't exist, but proves the option shape
    // (project, gitRef, version, variants — WarmOptions has no outputDir/noCache).
    await expect(
      apvm.warmCache({
        project: 'nonexistent-plugin',
        gitRef: 'pr:1',
        version: '5.1.0',
        variants: ['free'],
      }),
    ).rejects.toThrow();
  });
});

// =============================================================================
// Local repository builds (repoPath / includeUncommitted) — offline: every
// call is refused before any build step runs
// =============================================================================

describe('build() from a local repository', () => {
  /** A rejection with napi's `code` and the core's extra properties. */
  type LocalError = Error & {
    code?: string;
    repoPath?: string;
    origin?: string | null;
    reason?: string;
    commit?: string;
    approved?: string;
    current?: string;
  };

  /** The rejection of `promise` (fails the test if it resolves). */
  async function rejection(promise: Promise<unknown>): Promise<LocalError> {
    try {
      await promise;
    } catch (err) {
      return err as LocalError;
    }
    throw new Error('expected the promise to reject');
  }

  /** Run git in `dir`, isolated from signing and hooks; its trimmed stdout. */
  function git(dir: string, ...args: string[]): string {
    const isolated = ['-c', 'commit.gpgsign=false', '-c', 'core.hooksPath=', '-c', 'user.name=apvm', '-c', 'user.email=apvm@example.invalid'];
    return execFileSync('git', ['-C', dir, ...isolated, ...args], { encoding: 'utf8' }).trim();
  }

  /** Whether `dir` is inside a git work tree (git exits non-zero outside one). */
  function insideWorkTree(dir: string): boolean {
    try {
      return git(dir, 'rev-parse', '--is-inside-work-tree') === 'true';
    } catch {
      return false;
    }
  }

  /** A temp git repository with one commit and no `origin`; its path and HEAD. */
  async function repoWithoutOrigin(): Promise<{ dir: string; sha: string }> {
    const dir = await mkdtemp(join(tmpdir(), 'apvm-local-repo-'));
    git(dir, 'init', '--quiet');
    git(dir, 'commit', '--quiet', '--allow-empty', '-m', 'init');
    return { dir, sha: git(dir, 'rev-parse', 'HEAD') };
  }

  /** The approval hint the message ends with. */
  const HINT =
    '. To build it, retry `build()` with `approvedForkCommit` set to `err.commit` (this commit only) ' +
    'or `trustFork: true` (any commit)';

  it('rejects a relative repoPath with InvalidArg', async () => {
    const apvm = await Apvm.create({ cacheEnabled: false });
    for (const repoPath of ['repo', './repo', '../repo', '']) {
      const err = await rejection(
        apvm.build({ project: 'wp-rocket', gitRef: 'HEAD', outputDir: join(tmpdir(), 'apvm-unused'), repoPath }),
      );
      expect(err.code, repoPath).toBe('InvalidArg');
      expect(err.message, repoPath).toBe(
        '`repoPath` must be an absolute path to a directory inside a local git repository',
      );
    }
  });

  it('rejects includeUncommitted without repoPath with InvalidArg', async () => {
    const apvm = await Apvm.create({ cacheEnabled: false });
    for (const repoPath of [undefined, null]) {
      const err = await rejection(
        apvm.build({
          project: 'wp-rocket',
          gitRef: 'HEAD',
          outputDir: join(tmpdir(), 'apvm-unused'),
          repoPath,
          includeUncommitted: true,
        }),
      );
      expect(err.code).toBe('InvalidArg');
      expect(err.message).toBe(
        '`includeUncommitted: true` requires `repoPath`: uncommitted changes come from a local repository',
      );
    }
  });

  it('rejects a directory outside any git repository with InvalidArg', async (context) => {
    const dir = await mkdtemp(join(tmpdir(), 'apvm-not-a-repo-'));
    try {
      // A temp dir inside some repository (e.g. a dotfiles repo at `/`)
      // would resolve to that repository: nothing to test then.
      if (insideWorkTree(dir)) {
        context.skip(`${tmpdir()} is inside a git work tree, so no directory there is outside one`);
      }
      const apvm = await Apvm.create({ cacheEnabled: false });
      const err = await rejection(
        apvm.build({ project: 'wp-rocket', gitRef: 'HEAD', outputDir: join(dir, 'out'), repoPath: dir }),
      );
      expect(err.code).toBe('InvalidArg');
      expect(err.message).toMatch(/^Local repository '.+' is not in a git repository/);
      expect(err.repoPath).toBeUndefined();
    } finally {
      await removeBestEffort(dir, 'apvm local repo test');
    }
  });

  it.each([false, true])(
    'rejects a repository without origin with LocalRepoNotTrusted before any build (includeUncommitted: %s)',
    async (includeUncommitted) => {
      const { dir, sha } = await repoWithoutOrigin();
      try {
        const apvm = await Apvm.create({ cacheEnabled: false });
        const outputDir = join(dir, 'out');
        const events: JsBuildEvent[] = [];
        const err = await rejection(
          apvm.build(
            { project: 'wp-rocket', gitRef: 'HEAD', outputDir, repoPath: dir, includeUncommitted },
            (_error, event) => events.push(event),
          ),
        );
        expect(err).toBeInstanceOf(Error);
        expect(err.code).toBe('LocalRepoNotTrusted');
        // git reports the root (long names, `/` on Windows): compare canonically.
        expect(realpathSync.native(err.repoPath as string)).toBe(realpathSync.native(dir));
        expect(err.origin).toBeNull();
        expect(err.reason).toBe('noOrigin');
        expect(err.commit).toBe(sha);
        expect(err.message).toMatch(/^Local repository '.+' has no 'origin' remote, and was not approved/);
        expect(err.message.endsWith(`Commit: ${sha}${HINT}`)).toBe(true);
        // Nothing delivered (deterministic: the core has returned).
        expect(existsSync(outputDir)).toBe(false);
        // Events reach JS through a threadsafe function, whose delivery is not
        // ordered with the rejection: wait for the one the core reports before
        // the trust check (deterministic), then assert it is the only one.
        // "No other event" can't be proven deterministically: every event was
        // queued before the rejection, in order, and one more event-loop turn
        // gives any that would follow it the chance to arrive.
        await vi.waitFor(() => expect(events.length).toBeGreaterThan(0), { timeout: 5_000 });
        await new Promise((done) => setImmediate(done));
        expect(events.map((event) => event.type)).toStrictEqual(['reference_resolved']);
      } finally {
        await removeBestEffort(dir, 'apvm local repo test');
      }
    },
  );

  it.each([
    ['untrusted (no origin)', null],
    ['trusted (the project\'s origin)', 'https://github.com/wp-media/wp-rocket'],
  ])('an approval of another commit rejects with LocalApprovalStale, %s', async (_label, origin) => {
    // E.g. HEAD moved between the rejection and the retry: the approval
    // binds one commit, so even a trusted repository is not built in its place.
    const { dir, sha } = await repoWithoutOrigin();
    if (origin) git(dir, 'remote', 'add', 'origin', origin);
    try {
      const apvm = await Apvm.create({ cacheEnabled: false });
      const outputDir = join(dir, 'out');
      const approved = 'a'.repeat(40);
      const events: JsBuildEvent[] = [];
      const err = await rejection(
        apvm.build(
          { project: 'wp-rocket', gitRef: 'HEAD', outputDir, repoPath: dir, approvedForkCommit: approved },
          (_error, event) => events.push(event),
        ),
      );
      expect(err).toBeInstanceOf(Error);
      expect(err.code).toBe('LocalApprovalStale');
      expect(realpathSync.native(err.repoPath as string)).toBe(realpathSync.native(dir));
      expect(err.approved).toBe(approved);
      expect(err.current).toBe(sha);
      expect(err.commit).toBeUndefined();
      expect(err.message).toMatch(
        new RegExp(`^Local repository '.+' changed since you approved it \\(aaaaaaa → ${sha.slice(0, 7)}\\); run the command again`),
      );
      expect(
        err.message.endsWith('. To build the new commit, review it and retry `build()` with `approvedForkCommit` set to `err.current`'),
      ).toBe(true);
      // Refused before anything is cloned or run.
      expect(events.some((event) => event.type.startsWith('phase_'))).toBe(false);
      expect(existsSync(outputDir)).toBe(false);
    } finally {
      await removeBestEffort(dir, 'apvm local repo test');
    }
  });

  it.each([
    ['approvedForkCommit: err.commit', (sha: string) => ({ approvedForkCommit: sha })],
    ['trustFork: true', () => ({ trustFork: true })],
  ])('an approval (%s) passes the trust check', async (_label, approval) => {
    // Approved, it is cloned and checked out, then refused as not a WP Rocket
    // checkout. No build script runs only because this empty repository fails
    // that identity check; a real wp-rocket checkout would go on to build.
    const { dir, sha } = await repoWithoutOrigin();
    try {
      const apvm = await Apvm.create({ cacheEnabled: false });
      const err = await rejection(
        apvm.build({ project: 'wp-rocket', gitRef: 'HEAD', outputDir: join(dir, 'out'), repoPath: dir, ...approval(sha) }),
      );
      expect(err.code).toBe('InvalidArg');
      expect(err.message).toMatch(/^Local repository '.+' is not a wp-rocket repository: .+ missing at the built commit/);
    } finally {
      await removeBestEffort(dir, 'apvm local repo test');
    }
  });
});

// =============================================================================
// Builds from another GitHub repository (fromRepo) — offline: every call is
// refused before anything is looked up
// =============================================================================

describe('build() from another GitHub repository', () => {
  /** The rejection of `promise` (fails the test if it resolves). */
  async function rejection(promise: Promise<unknown>): Promise<Error & { code?: string }> {
    try {
      await promise;
    } catch (err) {
      return err as Error & { code?: string };
    }
    throw new Error('expected the promise to reject');
  }

  const outputDir = join(tmpdir(), 'apvm-unused');

  it.each([
    ['', /^`fromRepo`: Invalid repository '': it is empty$/],
    ['o', /^`fromRepo`: Invalid repository 'o': it must be OWNER\/REPO, with exactly one '\/'$/],
    ['https://github.com/o/r', /^`fromRepo`: Invalid repository 'https:\/\/github\.com\/o\/r': URLs and hosts are not accepted/],
    ['git@github.com:o/r.git', /^`fromRepo`: Invalid repository 'git@github\.com:o\/r\.git'/],
    ['-o/r', /^`fromRepo`: Invalid repository '-o\/r': the owner must be/],
    ['o/..', /^`fromRepo`: Invalid repository 'o\/\.\.': the repository name cannot be/],
    ['o/r\u001b[31m', /^`fromRepo`: Invalid repository 'o\/r\\u\{1b\}\[31m'/],
  ])('rejects an invalid fromRepo %j with InvalidArg', async (fromRepo, message) => {
    const apvm = await Apvm.create({ cacheEnabled: false });
    const err = await rejection(apvm.build({ project: 'wp-rocket', gitRef: 'pr:1', outputDir, fromRepo }));
    expect(err.code).toBe('InvalidArg');
    expect(err.message).toMatch(message);
  });

  it('rejects fromRepo with repoPath with InvalidArg', async () => {
    const apvm = await Apvm.create({ cacheEnabled: false });
    const err = await rejection(
      apvm.build({ project: 'wp-rocket', gitRef: 'HEAD', outputDir, fromRepo: 'o/r', repoPath: join(tmpdir(), 'repo') }),
    );
    expect(err.code).toBe('InvalidArg');
    expect(err.message).toBe(
      '`fromRepo` and `repoPath` cannot be combined: a build takes one source, a local repository or another GitHub repository',
    );
  });

  it.each(['release:latest-stable', 'release:5.6.8', 'RELEASE:latest'])(
    'rejects fromRepo with the release gitRef %j with InvalidArg, before any lookup',
    async (gitRef) => {
      const apvm = await Apvm.create({ cacheEnabled: false });
      const err = await rejection(apvm.build({ project: 'wp-rocket', gitRef, outputDir, fromRepo: 'o/r' }));
      expect(err.code).toBe('InvalidArg');
      expect(err.message).toMatch(/^`fromRepo` can't build a `release:` `gitRef`: release assets are prebuilt/);
    },
  );

  it('treats a null fromRepo as absent', async () => {
    const apvm = await Apvm.create({ cacheEnabled: false });
    // No conflict with repoPath: the build starts and opens the (missing) repository.
    const repoPath = join(tmpdir(), `apvm-no-such-repo-${process.pid}`);
    const err = await rejection(apvm.build({ project: 'wp-rocket', gitRef: 'HEAD', outputDir, fromRepo: null, repoPath }));
    expect(err.code).toBe('InvalidArg');
    expect(err.message).toMatch(/^Local repository '.+'/);
  });

  it('rejects fromRepo in warmCache() with InvalidArg (never cached: nothing to warm)', async () => {
    const apvm = await Apvm.create({ cacheEnabled: false });
    const err = await rejection(
      apvm.warmCache({ project: 'wp-rocket', gitRef: 'branch:develop', fromRepo: 'o/r' } as never),
    );
    expect(err.code).toBe('InvalidArg');
    expect(err.message).toBe(
      '`fromRepo` is not a `warmCache()` option: builds from another GitHub repository are never cached, so there is nothing to warm',
    );
  });
});

// =============================================================================
// Time limits (timeoutMs / stepTimeoutMs)
// =============================================================================

describe('time limits of build() and warmCache()', () => {
  const options = { project: 'nope', gitRef: 'pr:1' };
  const outputDir = join(tmpdir(), 'apvm-unused');
  /** Both calls with these limits; `nope` is refused only once they are valid. */
  const calls = (apvm: Apvm, limits: object): Array<() => Promise<unknown>> => [
    () => apvm.build({ ...options, outputDir, ...limits }),
    () => apvm.warmCache({ ...options, ...limits }),
  ];

  it.each([
    [Number.NaN, 'NaN'],
    [Number.POSITIVE_INFINITY, 'Infinity'],
    [0, '0'],
    [-1, '-1'],
    [1.5, '1.5'],
    [86_400_001, '86400001'],
    // An integer type would wrap it to 1.
    [2 ** 32 + 1, '4294967297'],
  ])('rejects %d with InvalidArg', async (value, shown) => {
    const apvm = await Apvm.create({ cacheEnabled: false });
    for (const name of ['timeoutMs', 'stepTimeoutMs']) {
      for (const call of calls(apvm, { [name]: value })) {
        await expect(call()).rejects.toMatchObject({
          code: 'InvalidArg',
          message: `\`${name}\` must be a whole number of milliseconds from 1 to 86400000 (24 h), got ${shown}`,
        });
      }
    }
  });

  it('accepts the range, null and undefined', async () => {
    const apvm = await Apvm.create({ cacheEnabled: false });
    for (const limits of [
      { timeoutMs: 86_400_000, stepTimeoutMs: 86_400_000 },
      // A step limit above the build's.
      { timeoutMs: 60_000, stepTimeoutMs: 120_000 },
      { timeoutMs: null, stepTimeoutMs: null },
      { timeoutMs: undefined, stepTimeoutMs: undefined },
    ]) {
      for (const call of calls(apvm, limits)) {
        await expect(call()).rejects.toThrow('Project not found: nope');
      }
    }
  });

  it('throws synchronously on a wrong type, naming the option', async () => {
    const apvm = await Apvm.create({ cacheEnabled: false });
    for (const name of ['timeoutMs', 'stepTimeoutMs']) {
      for (const value of ['1000', 1000n, true, {}]) {
        for (const call of calls(apvm, { [name]: value })) {
          expect(call, `${name}: ${typeof value}`).toThrow(name);
        }
      }
    }
  });

  it('types them as numbers or null', async () => {
    const apvm = await Apvm.create({ cacheEnabled: false });
    // Checked by `npm run typecheck`; at runtime both throw, as above.
    // @ts-expect-error — a string is not a number of milliseconds.
    expect(() => apvm.build({ ...options, outputDir, timeoutMs: '1000' })).toThrow();
    // @ts-expect-error — nor for a warm.
    expect(() => apvm.warmCache({ ...options, stepTimeoutMs: '1000' })).toThrow();
  });

  it.skipIf(process.platform === 'win32')(
    'a build or warm that reaches a limit is stopped with BuildTimedOut',
    () => {
      const child = runStrictNode(`
        ${HANGING_GIT}
        const { Apvm } = require(ADDON);
        (async () => {
          const apvm = await Apvm.create({ cacheDir: path.join(dir, 'cache') });
          const { outputDir, ...warmOptions } = buildOptions;
          const caught = (promise) => promise.then(
            () => 'resolved',
            ({ code, message, timeoutMs, step }) => ({ code, message, timeoutMs, step }),
          );
          const errors = [
            await caught(apvm.build({ ...buildOptions, stepTimeoutMs: 700 })),
            await caught(apvm.build({ ...buildOptions, timeoutMs: 700, stepTimeoutMs: null })),
            await caught(apvm.warmCache({ ...warmOptions, stepTimeoutMs: 700 })),
            await caught(apvm.warmCache({ ...warmOptions, timeoutMs: 700 })),
          ];
          // On a loaded machine a git may be stopped before it wrote its PID.
          const pids = {};
          for (const file of [gitPidFile, helperPidFile]) {
            const lines = fs.existsSync(file) ? fs.readFileSync(file, 'utf8').split('\\n').slice(0, -1) : [];
            lines.forEach((line, index) => { pids[path.basename(file) + index] = Number(line.trim()); });
          }
          const stopped = {};
          for (const name of Object.keys(pids)) stopped[name] = await stopsSoon(pids[name]);
          killSurvivors(pids, stopped);
          removeDir();
          console.log(JSON.stringify({ errors, survivors: Object.keys(pids).filter((name) => !stopped[name]) }));
        })().catch(fail);
      `);
      expect(exitOf(child)).toStrictEqual(CLEAN_EXIT);
      const longer = (option: string): string =>
        `. To give it longer, raise the option \`${option}\` (milliseconds) of \`build()\` or \`warmCache()\``;
      const step = {
        code: 'BuildTimedOut',
        message:
          "The build was stopped: step 'resolve the reference' did not finish within 700 ms" + longer('stepTimeoutMs'),
        timeoutMs: 700,
        step: 'resolve the reference',
      };
      const whole = {
        code: 'BuildTimedOut',
        message: 'The build was stopped: it did not finish within 700 ms' + longer('timeoutMs'),
        timeoutMs: 700,
        step: null,
      };
      expect(JSON.parse(String(child.stdout))).toStrictEqual({
        errors: [step, whole, step, whole],
        survivors: [],
      });
    },
  );
});
