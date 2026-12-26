import { expect, it } from 'vitest';
import { CLEAN_EXIT, exitOf, runStrictNode } from './processes.js';

// Identical builds at the same time run once, offline: git takes a scratch
// repository for Imagify's, whose packaging script waits until it is told to
// go on. In a process of its own, whose environment git and the script see.
// Needs `sh` and `git`, so Unix only. Core's tests cover every other case.

/** Defines `apvm`, `build(name, options?)`, `runs()` and `goOn()`, and the scratch `dir`. */
const STAGE = `
  const fs = require('node:fs');
  const os = require('node:os');
  const path = require('node:path');
  const { execFileSync } = require('node:child_process');
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'apvm-shared-build-'));
  const at = (...parts) => path.join(dir, ...parts);
  const write = (file, text) => fs.writeFileSync(at(file), text, { mode: 0o755 });

  fs.mkdirSync(at('repo/bin'), { recursive: true });
  fs.mkdirSync(at('tools'));
  for (const tool of ['composer', 'npm', 'curl', 'rsync', 'zip']) write('tools/' + tool, '#!/bin/sh\\nexit 1\\n');
  write('repo/imagify.php', '<?php\\n/**\\n * Plugin Name: Imagify\\n * Version: 1.2.3\\n */\\ndefine( "IMAGIFY_VERSION", "1.2.3" );\\n');
  write('repo/bin/build-zip.sh', [
    'echo run >> "' + at('runs') + '"',
    'i=0; while [ ! -e "' + at('go') + '" ] && [ $i -lt 300 ]; do sleep 0.05; i=$((i + 1)); done',
    'mkdir -p generatedpackages && echo "made by $$" > "generatedpackages/$1"',
  ].join('\\n'));
  Object.assign(process.env, {
    PATH: at('tools') + ':' + process.env.PATH,
    APVM_CACHE_DIR: at('cache'),
    GIT_CONFIG_GLOBAL: '/dev/null',
    GIT_CONFIG_COUNT: '1',
    GIT_CONFIG_KEY_0: 'url.file://' + at('repo') + '.insteadOf',
    GIT_CONFIG_VALUE_0: 'https://github.com/wp-media/imagify-plugin.git',
  });
  const git = (...args) => execFileSync('git', ['-c', 'user.name=T', '-c', 'user.email=t@example.test', ...args], { cwd: at('repo') });
  git('init', '-q', '-b', 'develop');
  git('add', '.');
  git('commit', '-q', '-m', 'Imagify');

  const runs = () => fs.readFileSync(at('runs'), 'utf8').split('\\n').length - 1;
  const goOn = () => fs.writeFileSync(at('go'), '');
  const { Apvm } = require(ADDON);
  const build = async (apvm, name, onProgress, options = {}) => {
    const request = { project: 'imagify', gitRef: 'branch:develop', version: '1.2.3', outputDir: at(name), ...options };
    const { artifacts } = (await apvm.build(request, (err, event) => { if (!err) onProgress(event); })).result;
    return { origin: artifacts[0].origin, content: fs.readFileSync(artifacts[0].path, 'utf8') };
  };
  const isPhase = (event, type, phase) => event.type === type && event.phase === phase;
`;

it.skipIf(process.platform === 'win32')('a second build waits for the first and takes its result; an abort ends the wait', () => {
  const child = runStrictNode(`
    ${STAGE}
    (async () => {
      const apvm = await Apvm.create({});
      const waits = [];
      const controller = new AbortController();
      let others;
      const first = build(apvm, 'first', (event) => {
        // The first holds its locks by now.
        if (!isPhase(event, 'phase_started', 'Clone')) return;
        const cancelled = build(apvm, 'cancelled', (now) => {
          if (isPhase(now, 'phase_started', 'WaitForBuild')) controller.abort();
        }, { signal: controller.signal }).catch((err) => err.code);
        const second = cancelled.then(() => build(apvm, 'second', (now) => {
          if (now.phase === 'WaitForBuild') waits.push([now.type, now.message]);
          if (isPhase(now, 'phase_started', 'WaitForBuild')) goOn();
        }));
        others = Promise.all([cancelled, second]);
      });
      const made = await first;
      const [cancelled, served] = await others;
      console.log(JSON.stringify({
        cancelled,
        origins: [made.origin, served.origin],
        same: made.content === served.content,
        runs: runs(),
        waits,
      }));
    })().finally(() => fs.rmSync(dir, { recursive: true, force: true }));
  `);
  expect(exitOf(child)).toStrictEqual(CLEAN_EXIT);
  expect(JSON.parse(String(child.stdout))).toStrictEqual({
    cancelled: 'BuildCancelled',
    origins: ['built', 'cache'],
    same: true,
    runs: 1,
    waits: [
      ['phase_started', expect.stringMatching(/^Waiting for another build of imagify v1\.2\.3 @ [0-9a-f]{7}$/)],
      ['phase_completed', null],
    ],
  });
});
