// The stage of the container tests: a stand-in for WP Rocket and a fake engine
// (tests/support/fake-engine) whose steps run on this machine, in a folder that
// stands for `/work`. Offline, and no real engine: the fakes are first on the
// `PATH` of a child process. Unix only (shell scripts).

import { type ChildProcess, spawn } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { expect } from 'vitest';
import { CLEAN_EXIT, exitOf, PROCESS_PRELUDE, runStrictNode } from './processes.js';
import { which } from './sites-lab.js';

/** The repository's root. */
const ROOT = fileURLToPath(new URL('..', import.meta.url));

/**
 * How the fake engine answers so that builds work: images are those that were
 * committed, and in a container that becomes an image nothing happens. As
 * `EXEC` and its neighbours in crates/core/src/build/container/tests.rs.
 */
const ANSWERS = {
  'image-ls': `case "$*" in *dangling*|*until=*) exit 0 ;; esac
    cat "$state/images" 2>/dev/null || :`,
  'image-inspect': 'exit 1',
  pull: ':',
  commit: 'for name; do :; done; echo "$name" >>"$state/images"',
  // `starts` (seconds) makes a container for a build slow to start.
  run: `echo $$ >"$CALL/pid"
    case "$*" in *keeper*) ;; *) hold up; exit 0 ;; esac
    sleep "$(cat "$state/starts" 2>/dev/null || echo 0)"
    # Nobody may be listening any more: a container does not end by that
    trap '' PIPE
    echo ready 2>/dev/null || :
    cat >/dev/null
    : >"$CALL/ended"`,
  exec: `for last; do :; done
    case "$*" in
      *" apvm-image-"*)
        if [ "$2" = -i ]; then cat >/dev/null; elif [ "$last" != env ]; then echo php; echo 'apvm: 4 bytes' >&2; else echo PATH=/bin; fi
        echo 'apvm: done' >&2
        exit 0 ;;
      *mountinfo*) cat "$state/mounts"; printf 'apvm: done'; exit 113 ;;
    esac
    work=$state/work
    here() { printf '%s' "$1" | sed "s#/work#$work#g"; }
    until [ "$1" = sh ]; do
      if [ "$1" = -e ]; then export "$(here "$2")"; shift; fi
      shift
    done
    left=$#
    while [ "$left" -gt 0 ]; do
      set -- "$@" "$(here "$1")"
      shift
      left=$((left - 1))
    done
    cd /
    case "$*" in *" sh find "*)
      code=0
      "$@" >"$CALL/found" || code=$?
      found=$(tr '\\000' '\\n' <"$CALL/found" | sed "s#$work#/work#")
      printf '%s' "$found" | tr '\\n' '\\000'
      exit "$code" ;;
    esac
    exec "$@"`,
};

/** How it answers with a store: the scripts that `FakeEngine::store` uses too. */
const STORE = Object.fromEntries(
  ['image-ls', 'image-inspect', 'image-history', 'image-rm', 'ps', 'volume', 'rm'].map((call) => [
    call,
    readFileSync(join(ROOT, 'tests/support/fake-engine-store', call), 'utf8'),
  ]),
);

/**
 * Child-script prelude, after `dir`, the folder of everything, was defined.
 * Defines, besides `PROCESS_PRELUDE`'s: `at` (a path in `dir`), `rocket` (a
 * build's options), `Apvm`, `git` (in the plugin's repository), `caught` (what
 * a promise rejects with), `gone` (whether every container so far is), `stall`
 * and `stalled` (Composer waits; it does), `steps` (where each Composer ran),
 * `until` and `engine(name)`. This installs a fake one, with
 * `answer(call, script)`, `calls()`, `builds()` (of each build container so far
 * the `folder` of its record and its `pid`, 0 if not known yet), `containers()`
 * (those pids), `letGo()` (whether each one's stdin ended), `store(images,
 * containers, volumes)` (from now on it has these, as rows like those of
 * `FakeEngine::store`, and builds nothing) and `stored(kind)` (the rows left).
 */
const STAGE = `
  ${PROCESS_PRELUDE}
  const path = require('node:path');
  const at = (...parts) => path.join(dir, ...parts);
  for (const folder of ['repo', 'tools', 'tmp']) fs.mkdirSync(at(folder), { recursive: true });
  const tool = (name, script) => fs.writeFileSync(at('tools', name), '#!/bin/sh\\n' + script + '\\n', { mode: 0o755 });
  // The real one could hand out a token.
  tool('gh', 'exit 1');
  // Says where it runs. Waits half a minute at most, whatever becomes of its test.
  tool('composer', [
    'case "$*" in *--version*) echo "PHP version 8.4.1 (php)"; exit 0 ;; esac',
    'case $HOME in */work/home) echo container ;; *) echo system ;; esac >>"' + at('steps') + '"',
    'i=0; while [ -e "' + at('stall') + '" ] && [ $i -lt 600 ]; do',
    '  echo $$ >"' + at('step.part') + '"; mv "' + at('step.part') + '" "' + at('step.pid') + '"; sleep 0.05; i=$((i + 1))',
    'done',
  ].join('\\n'));
  fs.writeFileSync(at('repo/wp-rocket.php'), [
    '<?php', '/**', ' * Plugin Name: WP Rocket', ' * Version: 1.0', ' * Requires PHP: 7.4', ' */',
    "define( 'WP_ROCKET_VERSION', '1.0' );", '',
  ].join('\\n'));
  Object.assign(process.env, {
    PATH: at('tools') + ':' + process.env.PATH,
    TMPDIR: at('tmp'),
    APVM_CACHE_DIR: at('cache'),
    GIT_CONFIG_GLOBAL: '/dev/null',
    GIT_CONFIG_COUNT: '1',
    GIT_CONFIG_KEY_0: 'url.file://' + at('repo') + '.insteadOf',
    GIT_CONFIG_VALUE_0: 'https://github.com/wp-media/wp-rocket.git',
  });
  const git = (...args) => execFileSync('git', ['-c', 'user.name=T', '-c', 'user.email=t@localhost', ...args], { cwd: at('repo') });
  git('init', '-q', '-b', 'develop');
  git('add', '.');
  git('commit', '-q', '-m', 'WP Rocket');
  const steps = () => (fs.existsSync(at('steps')) ? fs.readFileSync(at('steps'), 'utf8').trim().split('\\n') : []);

  const engine = (name) => {
    const state = at('tools', name + '.d');
    fs.symlinkSync(FAKE_ENGINE, at('tools', name));
    fs.mkdirSync(path.join(state, 'answers'), { recursive: true });
    fs.writeFileSync(path.join(state, 'mounts'), fs.readFileSync(MOUNTS));
    const answer = (call, script) => fs.writeFileSync(path.join(state, 'answers', call), script);
    for (const call of Object.keys(ANSWERS)) answer(call, ANSWERS[call]);
    // Each call: its arguments, and the folder of its record.
    const records = () => {
      const all = [];
      for (let n = 1; fs.existsSync(path.join(state, 'calls', String(n), 'args')); n += 1) {
        const folder = path.join(state, 'calls', String(n));
        all.push({ folder, args: fs.readFileSync(path.join(folder, 'args'), 'utf8').split('\\0').slice(0, -1) });
      }
      return all;
    };
    const pidOf = (folder) => {
      const file = path.join(folder, 'pid');
      return fs.existsSync(file) ? Number(fs.readFileSync(file, 'utf8')) : 0;
    };
    const builds = () => records()
      .filter(({ args }) => args[0] === 'run' && args.join(' ').includes('keeper'))
      .map(({ folder }) => ({ folder, pid: pidOf(folder) }));
    const stored = (kind) => fs.readFileSync(path.join(state, kind), 'utf8').split('\\n').slice(0, -1);
    const store = (images, containers = [], volumes = []) => {
      for (const [kind, rows] of Object.entries({ images, containers, volumes })) {
        fs.writeFileSync(path.join(state, kind), rows.map((row) => row + '\\n').join(''));
      }
      for (const call of Object.keys(STORE)) answer(call, STORE[call]);
    };
    return {
      state,
      store,
      stored,
      answer,
      calls: () => records().map(({ args }) => args),
      builds,
      containers: () => builds().map(({ pid }) => pid),
      letGo: () => builds().every(({ folder }) => fs.existsSync(path.join(folder, 'ended'))),
    };
  };
  /** Whether \`engine\` started containers, and none is left soon. */
  const gone = async (engine) => {
    const containers = engine.containers();
    const ended = await Promise.all(containers.map(stopsSoon));
    return containers.length > 0 && ended.every(Boolean);
  };
  const until = async (happened) => {
    for (let i = 0; i < 1000; i += 1) {
      if (happened()) return;
      await sleep(20);
    }
    throw new Error('never happened: ' + happened);
  };
  const stall = () => fs.writeFileSync(at('stall'), '');
  /** The process of the step that waits, once it does. */
  const stalled = () => readPid(at('step.pid'));

  const { Apvm } = require(ADDON);
  const outputDir = at('out');
  const rocket = { project: 'wp-rocket', gitRef: 'branch:develop', version: '1.0', outputDir };
  const caught = (promise) => promise.then(() => 'resolved', ({ code, reason, engine, message }) => ({ code, reason, engine, message }));
`;

/** The tools a build needs that this machine lacks. */
const missing = ['git', 'rsync', 'zip', 'tar'].filter((tool) => which(tool) === undefined);

/** Whether the stage works here. */
export const hasStage = process.platform !== 'win32' && missing.length === 0;

/** How long a child may take: several builds of one file. */
const CHILD_TIMEOUT_MS = 90_000;

/** The timeout of a test that blocks on such a child. */
export const TEST_TIMEOUT_MS = CHILD_TIMEOUT_MS + 10_000;

/** `script` after the stage in `dir`, for a process of its own. */
function script(dir: string, body: string): string {
  const files = {
    FAKE_ENGINE: join(ROOT, 'tests/support/fake-engine'),
    MOUNTS: join(ROOT, 'crates/container/src/run/fixtures/podman-5.4-rootless.txt'),
  };
  return `
    const dir = ${JSON.stringify(dir)};
    const { FAKE_ENGINE, MOUNTS } = ${JSON.stringify(files)};
    const ANSWERS = ${JSON.stringify(ANSWERS)};
    const STORE = ${JSON.stringify(STORE)};
    ${STAGE}
    const ending = () => fs.writeFileSync(at('ends'), String(Date.now()));
    (async () => { ${body} })().then(ending, (err) => {
      fs.rmSync(at('stall'), { force: true });
      console.error(err);
      process.exit(2);
    });
  `;
}

/**
 * Run `body` on the stage in `dir`, in a strict Node process that must end
 * cleanly.
 *
 * @param dir - An empty folder, with links resolved.
 * @param body - Async code that prints one JSON value. One that ends the process
 *   itself calls `ending()` just before.
 * @returns That value, and how long the process went on after `body`.
 */
export function staged(dir: string, body: string): { printed: Record<string, unknown>; lingeredMs: number } {
  const child = runStrictNode(script(dir, body), undefined, CHILD_TIMEOUT_MS);
  const ended = Date.now();
  expect(exitOf(child)).toStrictEqual(CLEAN_EXIT);
  const ends = Number(readFileSync(join(dir, 'ends'), 'utf8'));
  return { printed: JSON.parse(String(child.stdout)) as Record<string, unknown>, lingeredMs: ended - ends };
}

/**
 * Start `body` on the stage in `dir`, in a process that the test ends itself.
 *
 * @param dir - As for `staged`.
 * @param body - Async code.
 */
export function started(dir: string, body: string): ChildProcess {
  const addon = createRequire(import.meta.url).resolve('../index.js');
  const code = `const ADDON = ${JSON.stringify(addon)};\n${script(dir, body)}`;
  return spawn(process.execPath, ['-e', code], { stdio: ['ignore', 'pipe', 'inherit'] });
}
