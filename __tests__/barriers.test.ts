import { spawnSync } from 'node:child_process';
import { existsSync, mkdtempSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { delimiter, join } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { Apvm } from '../index.js';
import { removeBestEffort } from './cleanup.js';

// The barriers of setup.ts.

// With whatever engine this machine has. Without one the first test has nothing
// to try, so the second pins the variables.
describe('real container engines are out of reach', () => {
  it.each(['docker', 'podman'])('%s answers no test', (engine) => {
    const ps = spawnSync(engine, ['ps', '-q'], { encoding: 'utf8', timeout: 20_000 });
    if ((ps.error as NodeJS.ErrnoException | undefined)?.code === 'ENOENT') return;
    expect(ps.status, `${ps.stdout}${ps.stderr}`).not.toBe(0);
  });

  it('is led to nowhere by the environment', () => {
    const nowhere = 'unix:///nonexistent/apvm-tests.sock';
    expect(process.env).toMatchObject({
      DOCKER_HOST: nowhere,
      CONTAINER_HOST: nowhere,
      CONTAINERS_CONF: '/nonexistent/apvm-tests.conf',
    });
    expect(process.env).not.toHaveProperty('DOCKER_CONTEXT');
    expect(process.env).not.toHaveProperty('CONTAINER_CONNECTION');
  });
});

describe("the GitHub login of this machine's user is out of reach", () => {
  afterEach(() => vi.unstubAllEnvs());

  it.skipIf(process.platform === 'win32')('gh is not asked for a token', async () => {
    const bin = mkdtempSync(join(tmpdir(), 'apvm-barrier-'));
    const asked = join(bin, 'asked');
    writeFileSync(join(bin, 'gh'), `#!/bin/sh\n: >'${asked}'\necho gho_abc\n`, { mode: 0o755 });
    vi.stubEnv('PATH', bin + delimiter + process.env.PATH);
    const apvm = await Apvm.createWithTokenResolution({});
    const seen = { source: apvm.tokenSource(), asked: existsSync(asked) };
    await removeBestEffort(bin, 'barriers.test');
    expect(seen).toStrictEqual({ source: 'GITHUB_TOKEN env', asked: false });
  });

  it('gh would have no login to give', () => {
    expect(process.env).toMatchObject({
      GITHUB_TOKEN: 'ghp_FAKE_OF_THE_TESTS',
      GH_TOKEN: 'ghp_FAKE_OF_THE_TESTS',
      GH_HOST: 'apvm-tests.invalid',
      GH_CONFIG_DIR: '/nonexistent/apvm-tests-gh',
    });
  });
});
