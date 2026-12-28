/**
 * Stage+build companion for qa/runtime-pair.mjs.
 * Usage: bun qa/runtime-pair-build.mjs [PREFIX]
 * Tests:  bun test --isolate qa/runtime-pair-build.mjs
 *
 * Optional PREFIX (safe basename). mkdtemp siblings
 * target/<prefix>-arcade-XXXX and target/<prefix>-puzzle-XXXX keep
 * ../../crates/core valid. Stages via runtime-export, builds with shared
 * CARGO_TARGET_DIR, scene-export-check, runtime-pair. Propagates nonzero
 * status; keeps stdout evidence. Original manifests intact.
 */
import assert from 'node:assert/strict'
import { spawnSync } from 'node:child_process'
import test from 'node:test'
import { mkdir, mkdtemp, readFile, rm } from 'node:fs/promises'
import { basename, join, resolve } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { stageRuntimeSource } from './runtime-export.mjs'
import { exists } from '../tools/files.mjs'

export const REPO = fileURLToPath(new URL('..', import.meta.url))
export const TARGET_DIR = join(REPO, 'target')
export const GAMES = Object.freeze(['arcade', 'puzzle'])

import {nativeBinary} from '../tools/fixtures/mauri.mjs'
const SCENE_CHECK = fileURLToPath(new URL('./scene-export-check.mjs', import.meta.url))
const RUNTIME_PAIR = fileURLToPath(new URL('./runtime-pair.mjs', import.meta.url))

export function pairPrefix(raw) {
  if (raw == null || raw === '') return 'pair'
  if (
    typeof raw !== 'string' ||
    raw.includes('\0') ||
    basename(raw) !== raw ||
    raw === '.' ||
    raw === '..' ||
    !/^[A-Za-z0-9._-]+$/.test(raw)
  ) {
    throw new Error('Usage: bun qa/runtime-pair-build.mjs [PREFIX] (safe basename)')
  }
  return raw
}

export function cargoTargetEnv(base = process.env) {
  return { ...base, CARGO_TARGET_DIR: TARGET_DIR }
}

/** Resolve engine-core path dep from staged Cargo.toml. */
export async function assertEngineCorePath(projectDir) {
  const cargo = await readFile(join(projectDir, 'Cargo.toml'), 'utf8')
  const match = cargo.match(/engine-core\s*=\s*\{[^}]*path\s*=\s*"([^"]+)"/)
  if (!match) throw new Error('Cargo.toml missing engine-core path')
  const resolved = resolve(projectDir, match[1])
  const expected = resolve(REPO, 'crates/core')
  if (resolved !== expected)
    throw new Error(`engine-core resolves to ${resolved}, expected ${expected}`)
  if (!(await exists(resolved)))
    throw new Error('engine-core path does not exist: ' + resolved)
  return resolved
}

export async function preparePairDirs(prefix) {
  const name = pairPrefix(prefix)
  await mkdir(TARGET_DIR, { recursive: true })
  const dirs = {}
  for (const game of GAMES) dirs[game] = await mkdtemp(join(TARGET_DIR, `${name}-${game}-`))
  return dirs
}

/** Run the chosen executable; throw on nonzero with status + stdout/stderr evidence. */
export function runCommand(args, opts = {}) {
  const spawn = opts.spawn || spawnSync
  const result = spawn(opts.binary ?? process.execPath, args, {
    cwd: REPO,
    encoding: 'utf8',
    env: opts.env || process.env,
    timeout: opts.timeout,
    maxBuffer: 16 * 1024 * 1024,
  })
  if (result.error) throw result.error
  if (result.status !== 0) {
    const error = new Error(`${args.join(' ')} exited ${result.status}`)
    error.status = result.status
    error.stdout = result.stdout
    error.stderr = result.stderr
    throw error
  }
  return result
}

export async function stagePairSources(dirs) {
  const games = {}
  for (const name of GAMES) {
    const dest = dirs[name]
    const staged = await stageRuntimeSource(join(REPO, 'examples', name), dest)
    games[name] = {
      project: dest,
      dist: join(dest, 'dist'),
      revision: staged.revision,
      engineCore: await assertEngineCorePath(dest),
    }
  }
  return games
}

export async function runRuntimePairBuild(prefix, opts = {}) {
  const spawn = opts.spawn || spawnSync
  const dirs = await preparePairDirs(prefix)
  const games = await stagePairSources(dirs)
  const env = cargoTargetEnv(opts.env)
  const builds = {}
  const exports = {}
  for (const name of GAMES) {
    builds[name] = runCommand(['build', games[name].project], {
      binary: nativeBinary(),
      spawn,
      env,
      timeout: 15 * 60 * 1000,
    })
    exports[name] = runCommand([SCENE_CHECK, games[name].dist], {
      spawn,
      timeout: 60 * 1000,
    })
  }
  const pair = runCommand([RUNTIME_PAIR, games.arcade.dist, games.puzzle.dist], {
    spawn,
    timeout: 5 * 60 * 1000,
  })
  return {
    ok: true,
    dirs,
    cargoTargetDir: TARGET_DIR,
    games,
    builds: { arcade: builds.arcade.stdout, puzzle: builds.puzzle.stdout },
    exports: { arcade: exports.arcade.stdout, puzzle: exports.puzzle.stdout },
    pair: pair.stdout,
  }
}

const underTest =
  Boolean(process.env.NODE_TEST_CONTEXT) ||
  process.execArgv.includes('--test') ||
  process.execArgv.some((a) => a.startsWith('--test='))
const invokedDirectly =
  process.argv[1] && pathToFileURL(resolve(process.argv[1])).href === import.meta.url

if (underTest) {
  test('pairPrefix rejects unsafe basenames', () => {
    assert.equal(pairPrefix(), 'pair')
    assert.equal(pairPrefix('qa-run'), 'qa-run')
    assert.throws(() => pairPrefix('../x'), /safe basename/)
    assert.throws(() => pairPrefix('a/b'), /safe basename/)
  })

  test('sibling dirs keep engine-core relative path valid', async (t) => {
    const dirs = await preparePairDirs('rpbuild')
    t.after(async () => {
      await rm(dirs.arcade, { recursive: true, force: true })
      await rm(dirs.puzzle, { recursive: true, force: true })
    })
    assert.match(basename(dirs.arcade), /^rpbuild-arcade-/)
    assert.equal(resolve(dirs.arcade, '..'), TARGET_DIR)
    const games = await stagePairSources(dirs)
    assert.equal(games.arcade.engineCore, resolve(REPO, 'crates/core'))
    assert.equal(games.puzzle.engineCore, resolve(REPO, 'crates/core'))
    assert.match(
      await readFile(join(dirs.arcade, 'Cargo.toml'), 'utf8'),
      /path = "\.\.\/\.\.\/crates\/core"/,
    )
  })

  test('runCommand propagates nonzero status with evidence', () => {
    assert.equal(
      runCommand(['x'], {
        spawn: () => ({ status: 0, stdout: 'hi', stderr: '', error: undefined }),
      }).stdout,
      'hi',
    )
    assert.throws(
      () =>
        runCommand(['x'], {
          spawn: () => ({ status: 7, stdout: 'out', stderr: 'err', error: undefined }),
        }),
      (e) => e.status === 7 && e.stdout === 'out' && /exited 7/.test(e.message),
    )
  })

  test('runRuntimePairBuild wires build→check→pair', async (t) => {
    const calls = []
    const spawn = (_c, args) => {
      calls.push(args)
      return { status: 0, stdout: '{"ok":true}\n', stderr: '', error: undefined }
    }
    const report = await runRuntimePairBuild('rpwire', { spawn })
    t.after(async () => {
      await rm(report.dirs.arcade, { recursive: true, force: true })
      await rm(report.dirs.puzzle, { recursive: true, force: true })
    })
    assert.equal(report.ok, true)
    assert.equal(calls.length, 5)
    assert.equal(calls[0][0], 'build')
    assert.ok(String(calls[4][0]).endsWith('runtime-pair.mjs'))
    assert.equal(report.pair, '{"ok":true}\n')
  })
}

if (invokedDirectly && !underTest) {
  runRuntimePairBuild(process.argv[2])
    .then((report) => {
      process.stdout.write(JSON.stringify(report, null, 2) + '\n')
    })
    .catch((error) => {
      process.stdout.write(
        JSON.stringify(
          {
            ok: false,
            error: String(error?.message || error),
            status: error?.status ?? 1,
            stdout: error?.stdout,
            stderr: error?.stderr,
          },
          null,
          2,
        ) + '\n',
      )
      process.exitCode =
        typeof error?.status === 'number' && error.status !== 0 ? error.status : 1
    })
}
