import { execFileSync } from 'node:child_process';
import { mkdtempSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterAll } from 'vitest';
import { removeBestEffort } from './cleanup.js';

// Isolate APVM's artifact cache for the whole test run.
//
// Several tests construct `Apvm.create({})` with no `cacheDir`, which would
// otherwise default to the developer's real ~/.apvm/cache — reading from and
// warming it. Pointing APVM_CACHE_DIR at a throwaway directory redirects the
// cache for every Apvm instance created in this worker (the Rust core reads
// APVM_CACHE_DIR at Apvm.create() time, and setup files run in the same worker
// process as the tests). The tests never touch the real cache as a result.
const cacheDir = mkdtempSync(join(tmpdir(), 'apvm-test-cache-'));
process.env.APVM_CACHE_DIR = cacheDir;

// Likewise for the site inventory: `SiteInventory` without a path reads
// APVM_INVENTORY (from `process.env`, at each call) before falling back to
// the developer's real ~/.apvm/inventory.json.
const inventoryDir = mkdtempSync(join(tmpdir(), 'apvm-test-inventory-'));
process.env.APVM_INVENTORY = join(inventoryDir, 'inventory.json');

// And for the stored licenses: a call with `license` reads APVM_LICENSES
// (from `process.env`, at each call) before falling back to the developer's
// real ~/.apvm/licenses.json, which holds real keys.
const licensesDir = mkdtempSync(join(tmpdir(), 'apvm-test-licenses-'));
process.env.APVM_LICENSES = join(licensesDir, 'licenses.json');

// No test reaches a real Docker or Podman of this machine: both are told to use
// a socket that does not exist, and Podman settings that do not exist, without
// which it does nothing (before 4.0 it ignores CONTAINER_HOST). The same as
// `Sandbox` in crates/cli/tests/common/mod.rs. See barriers.test.ts.
process.env.DOCKER_HOST = 'unix:///nonexistent/apvm-tests.sock';
process.env.CONTAINER_HOST = 'unix:///nonexistent/apvm-tests.sock';
process.env.CONTAINERS_CONF = '/nonexistent/apvm-tests.conf';
delete process.env.DOCKER_CONTEXT;
delete process.env.CONTAINER_CONNECTION;

// No test uses the GitHub login of this machine's user. With a token in the
// environment, a fake one, `Apvm.createWithTokenResolution()` never asks `gh`
// for it; `Apvm.create()` reads neither. A test that takes the variables away
// puts a stand-in for `gh` first on its PATH. If it forgets, `gh` is asked for
// the login of a host that nobody has (it would find github.com's in the
// system's key store, whatever its settings), and there are no settings. The
// last two are as in `Sandbox`. See barriers.test.ts.
process.env.GITHUB_TOKEN = 'ghp_FAKE_OF_THE_TESTS';
process.env.GH_TOKEN = 'ghp_FAKE_OF_THE_TESTS';
process.env.GH_HOST = 'apvm-tests.invalid';
process.env.GH_CONFIG_DIR = '/nonexistent/apvm-tests-gh';

// Keep the git of the tests out of the caller's repository.
//
// Git exports GIT_DIR, GIT_INDEX_FILE, … to what it starts: under a hook of a
// linked worktree, a commit meant for a test's own repository would land in
// that worktree. Git names the variables that bind a process to a repository.
const bound = execFileSync('git', ['rev-parse', '--local-env-vars'], { encoding: 'utf8' });
for (const name of bound.trim().split(/\s+/)) delete process.env[name];

afterAll(async () => {
  // Best-effort removal of the throwaway cache dir.
  //
  // The Rust core opens a WAL-mode SQLite store (apvm.db + -wal/-shm) and holds
  // it open for the lifetime of each Apvm instance; napi frees those instances
  // on GC, which is non-deterministic, so their file handles may still be open
  // here. On Windows an open handle blocks deletion, surfacing as EPERM/EBUSY.
  //
  // `removeBestEffort` retries with back-off once the handles are released,
  // and warns instead of failing an otherwise green run when it still cannot
  // (or cannot in time — vitest fails a hook that overruns its timeout, even a
  // synchronous one): it's a temp dir the OS reclaims regardless. (POSIX
  // unlinks the files immediately, so this path effectively never triggers
  // off Windows.)
  await removeBestEffort(cacheDir, 'apvm test setup');
  await removeBestEffort(inventoryDir, 'apvm test setup');
  await removeBestEffort(licensesDir, 'apvm test setup');
});
