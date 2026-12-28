import { spawnSync } from 'node:child_process';
import { describe, expect, it } from 'vitest';

// The barrier of setup.ts, with whatever engine this machine has. Without one
// the first test has nothing to try, so the second pins the variables.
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
