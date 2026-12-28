import { mkdtempSync, realpathSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { removeBestEffort } from './cleanup.js';
import { hasStage, staged, TEST_TIMEOUT_MS } from './container-lab.js';

// The CLI recommends a container for a build on this system; Node.js users read
// of it in the README. So here no event, result or error does, and no engine is
// asked, though there are two reasons: on the stage Composer runs with another
// PHP than the plugin's lowest one, and the code is somebody else's.

describe.skipIf(!hasStage)('a build on this system', { timeout: TEST_TIMEOUT_MS }, () => {
  let dir: string;

  beforeEach(() => {
    dir = realpathSync(mkdtempSync(join(tmpdir(), 'apvm-advice-')));
  });

  afterEach(() => removeBestEffort(dir, 'container advice test'));

  it('gives no advice and asks no engine, whoever wrote the code', () => {
    const { printed } = staged(
      dir,
      `
      const engines = [engine('docker'), engine('podman')];
      const apvm = await Apvm.create({});
      const events = [];
      const keep = (err, event) => events.push(event);
      const trusted = await apvm.build(rocket, keep);
      const clone = { ...rocket, gitRef: 'HEAD', repoPath: at('repo') };
      const refused = await caught(apvm.build(clone, keep));
      const approved = await apvm.build({ ...clone, trustFork: true }, keep);
      console.log(JSON.stringify({
        containers: [trusted.container, approved.container],
        refused: refused.message,
        warnings: events.filter(({ type }) => type === 'warning'),
        told: JSON.stringify(events),
        steps: steps(),
        calls: engines.flatMap(({ calls }) => calls()),
      }));
    `,
    );
    expect(printed.containers).toStrictEqual([null, null]);
    expect(printed.refused).toMatch(/not approved|trust/i);
    expect(printed.warnings).toStrictEqual([]);
    for (const text of [printed.refused, printed.told]) {
      expect(text).not.toMatch(/--container|Safer|system_build|SystemBuild/);
    }
    expect(printed.steps).toStrictEqual(['system', 'system']);
    expect(printed.calls).toStrictEqual([]);
  });
});
