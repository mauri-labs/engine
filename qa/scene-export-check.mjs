/**
 * Scoped QA for staged web export directories (dist / export stage).
 *
 * Usage: bun qa/scene-export-check.mjs DIR
 * Tests:  bun test --isolate qa/scene-export-check.mjs
 *
 * Verifies inventory + concrete generated WASM/JS, that browser client
 * local imports resolve inside DIR, and rejects node:/absolute imports plus
 * .engine-cache or sources/ paths. Symlinks are unsupported.
 *
 * Graph walk helpers live in qa/browser-dependencies.test.mjs with top-level
 * test() registrations, so this file does not import them (would pull foreign
 * tests into `node --test`). Inventory + per-module import checks instead of
 * duplicating walkBrowserModuleGraph.
 */
import assert from 'node:assert/strict'
import test from 'node:test'
import {
  lstat,
  mkdtemp,
  mkdir,
  readdir,
  readFile,
  rm,
  writeFile,
} from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, isAbsolute, join, relative, resolve, sep } from 'node:path'
import { pathToFileURL } from 'node:url'

/** wasm-bindgen outputs expected in a cooked web stage. */
export const REQUIRED_GENERATED = Object.freeze([
  'game_viewer.js',
  'game_viewer_bg.wasm',
  'game.js',
  'game_bg.wasm',
])

const FORBIDDEN_SEGMENTS = new Set(['.engine-cache', 'sources'])

/**
 * @param {string} rel project-relative path using `/`
 * @returns {boolean}
 */
export function isForbiddenArtifactPath(rel) {
  if (typeof rel !== 'string' || !rel) return true
  const parts = rel.replaceAll('\\', '/').split('/')
  return parts.some((part) => FORBIDDEN_SEGMENTS.has(part))
}

/**
 * Lexical import/export-from/import('…') literals only (same shapes as the
 * browser-dependencies fallback). Not a full module graph walk.
 * @param {string} source
 * @returns {string[]}
 */
export function extractImportSpecifiers(source) {
  if (typeof source !== 'string') return []
  const found = []
  const staticRe =
    /(?:^|[;\s{(])(?:import\s+(?:type\s+)?(?:[^'"\n]*?\sfrom\s+)?|export\s+(?:type\s+)?(?:\*\s+as\s+\w+\s+from\s+|[^'"\n]*?\sfrom\s+)|export\s+\*\s+from\s+)['"]([^'"]+)['"]/g
  const sideEffectRe = /(?:^|[;\s{(])import\s*['"]([^'"]+)['"]/g
  const dynamicRe = /import\s*\(\s*['"]([^'"]+)['"]\s*\)/g
  for (const re of [staticRe, sideEffectRe, dynamicRe]) {
    re.lastIndex = 0
    let m
    while ((m = re.exec(source))) found.push(m[1])
  }
  return [...new Set(found)]
}

/**
 * @param {string} path
 * @param {string} label
 */
async function requireRealDirectory(path, label) {
  if (typeof path !== 'string' || !path || path.includes('\0'))
    throw Error('Expected ' + label)
  const abs = resolve(path)
  let info
  try {
    info = await lstat(abs)
  } catch (error) {
    if (error && error.code === 'ENOENT') throw Error('Expected ' + label)
    throw error
  }
  if (info.isSymbolicLink())
    throw Error('Symlinks are unsupported: ' + label)
  if (!info.isDirectory()) throw Error('Expected ' + label + ' directory')
  return abs
}

/**
 * Sorted real file paths relative to root (`/` separators). Rejects symlinks.
 * @param {string} root
 * @returns {Promise<string[]>}
 */
export async function listSceneExportFiles(root) {
  root = await requireRealDirectory(root, 'export directory')
  const out = []

  async function walk(dir, rel) {
    for (const ent of await readdir(dir, { withFileTypes: true })) {
      const name = rel ? rel + '/' + ent.name : ent.name
      const abs = join(dir, ent.name)
      // Dirent from withFileTypes reflects the entry itself (not follow).
      if (ent.isSymbolicLink())
        throw Error('Symlinks are unsupported: ' + name)
      if (ent.isDirectory()) await walk(abs, name)
      else if (ent.isFile()) out.push(name.replaceAll('\\', '/'))
      else throw Error('Unsupported artifact entry: ' + name)
    }
  }

  await walk(root, '')
  return out.sort()
}

/**
 * @param {string} spec
 * @param {string} fromFile absolute path of the importing module
 * @param {string} root absolute export root
 * @returns {{ ok: true, path?: string } | { ok: false, reason: string }}
 */
export function classifyStagedSpecifier(spec, fromFile, root) {
  if (typeof spec !== 'string' || !spec)
    return { ok: false, reason: 'empty import specifier' }
  if (spec.startsWith('node:'))
    return {
      ok: false,
      reason:
        spec === 'node:sqlite'
          ? 'Node SQLite (node:sqlite)'
          : `node builtin (${spec})`,
    }
  if (spec.startsWith('/'))
    return { ok: false, reason: `absolute path import (${spec})` }
  if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(spec))
    return { ok: false, reason: `non-relative scheme (${spec})` }
  if (!(spec.startsWith('./') || spec.startsWith('../')))
    return { ok: false, reason: `bare or non-local import (${spec})` }

  const abs = resolve(dirname(fromFile), spec)
  const rootAbs = resolve(root)
  const rel = relative(rootAbs, abs)
  if (
    !rel ||
    rel.startsWith('..' + sep) ||
    rel === '..' ||
    isAbsolute(rel)
  )
    return { ok: false, reason: `import escapes export root (${spec})` }
  const norm = rel.split(sep).join('/')
  if (isForbiddenArtifactPath(norm))
    return { ok: false, reason: `forbidden path import (${spec})` }
  return { ok: true, path: abs, rel: norm }
}

/**
 * Inspect a staged web artifact root without throwing on content violations.
 * @param {string} dir
 */
export async function inspectSceneExport(dir) {
  const root = await requireRealDirectory(dir, 'export directory')
  const files = await listSceneExportFiles(root)
  /** @type {{ file: string, spec: string | null, reason: string }[]} */
  const violations = []

  for (const file of files) {
    if (isForbiddenArtifactPath(file)) {
      violations.push({
        file,
        spec: null,
        reason: 'forbidden path (.engine-cache or sources)',
      })
    }
  }

  const fileSet = new Set(files)
  const generated = {}
  for (const name of REQUIRED_GENERATED) {
    const present = fileSet.has(name)
    generated[name] = present
    if (!present) {
      violations.push({
        file: name,
        spec: null,
        reason: 'missing required generated artifact',
      })
    }
  }

  const clientModules = files.filter((f) => /\.m?js$/i.test(f))
  for (const rel of clientModules) {
    const abs = join(root, rel)
    let source
    try {
      source = await readFile(abs, 'utf8')
    } catch (error) {
      violations.push({
        file: rel,
        spec: null,
        reason: `unreadable module (${error?.message || error})`,
      })
      continue
    }
    for (const spec of extractImportSpecifiers(source)) {
      const verdict = classifyStagedSpecifier(spec, abs, root)
      if (!verdict.ok) {
        violations.push({ file: rel, spec, reason: verdict.reason })
        continue
      }
      const targetRel = verdict.rel
      let targetInfo
      try {
        targetInfo = await lstat(verdict.path)
      } catch (error) {
        if (error && error.code === 'ENOENT') {
          violations.push({
            file: rel,
            spec,
            reason: `unresolved local import (${spec})`,
          })
          continue
        }
        throw error
      }
      if (targetInfo.isSymbolicLink()) {
        violations.push({
          file: rel,
          spec,
          reason: `symlink import target (${spec})`,
        })
        continue
      }
      if (!targetInfo.isFile()) {
        violations.push({
          file: rel,
          spec,
          reason: `import target is not a file (${spec})`,
        })
        continue
      }
      if (!fileSet.has(targetRel)) {
        violations.push({
          file: rel,
          spec,
          reason: `import target missing from inventory (${spec})`,
        })
      }
    }
  }

  return {
    ok: violations.length === 0,
    root,
    files,
    generated,
    violations,
  }
}

/**
 * @param {string} dir
 * @returns {Promise<Awaited<ReturnType<typeof inspectSceneExport>>>}
 */
export async function checkSceneExport(dir) {
  const report = await inspectSceneExport(dir)
  if (!report.ok) {
    const lines = report.violations.map((v) => {
      return v.spec
        ? `${v.file} imports ${JSON.stringify(v.spec)} — ${v.reason}`
        : `${v.file} — ${v.reason}`
    })
    throw new Error(
      `Staged web export check failed:\n${lines.join('\n')}`,
    )
  }
  return report
}

async function main(dir) {
  if (!dir) throw Error('Usage: bun qa/scene-export-check.mjs DIR')
  const report = await inspectSceneExport(dir)
  process.stdout.write(JSON.stringify(report, null, 2) + '\n')
  if (!report.ok) process.exitCode = 1
}

const underTest =
  Boolean(process.env.NODE_TEST_CONTEXT) ||
  process.execArgv.includes('--test') ||
  process.execArgv.some((a) => a.startsWith('--test='))
const invokedDirectly =
  process.argv[1] &&
  pathToFileURL(resolve(process.argv[1])).href === import.meta.url

if (underTest) {
  async function tempRoot(t, prefix = 'scene-export-') {
    const dir = await mkdtemp(join(tmpdir(), prefix))
    t.after(() => rm(dir, { recursive: true, force: true }))
    return dir
  }

  /** Minimal positive stage: generated pair + relative client graph + asset. */
  async function goodStage(t) {
    const root = await tempRoot(t, 'scene-export-ok-')
    await mkdir(join(root, 'assets'), { recursive: true })
    await mkdir(join(root, 'msgpack'), { recursive: true })
    await writeFile(join(root, 'game_viewer_bg.wasm'), Buffer.from([0, 97, 115, 109, 1, 0, 0, 0]))
    await writeFile(join(root, 'game_bg.wasm'), Buffer.from([0, 97, 115, 109, 1, 0, 0, 0]))
    await writeFile(
      join(root, 'game_viewer.js'),
      `export default function init() {}\nexport class Viewer {}\n`,
    )
    await writeFile(
      join(root, 'game.js'),
      `export default function init() {}\nexport class Game {}\n`,
    )
    await writeFile(join(root, 'msgpack/decode.mjs'), `export function decode() {}\n`)
    await writeFile(
      join(root, 'helper.mjs'),
      `import { decode } from './msgpack/decode.mjs';\nexport const ok = decode;\n`,
    )
    await writeFile(
      join(root, 'player.js'),
      `import initViewer from './game_viewer.js';\nimport { ok } from './helper.mjs';\nexport { initViewer, ok };\n`,
    )
    // Legitimate deployed asset names must not trip source/.engine-cache rules.
    await writeFile(join(root, 'assets/source-mesh.bin'), Buffer.from('ASSET'))
    await writeFile(join(root, 'assets/cache-warm.glb'), Buffer.from('GLB'))
    await writeFile(
      join(root, 'scene.json'),
      JSON.stringify({ version: 1, entities: [] }) + '\n',
    )
    return root
  }

  test('isForbiddenArtifactPath only flags .engine-cache and sources segments', () => {
    assert.equal(isForbiddenArtifactPath('.engine-cache/x'), true)
    assert.equal(isForbiddenArtifactPath('sources/raw.glb'), true)
    assert.equal(isForbiddenArtifactPath('a/sources/b'), true)
    assert.equal(isForbiddenArtifactPath('assets/source-mesh.bin'), false)
    assert.equal(isForbiddenArtifactPath('cache-warm.glb'), false)
    assert.equal(isForbiddenArtifactPath('player.js'), false)
  })

  test('extractImportSpecifiers sees static, side-effect, and literal dynamic', () => {
    const specs = extractImportSpecifiers(`
      import { a } from './a.mjs';
      import './side.mjs';
      export { b } from "./b.mjs";
      const x = import('./dyn.mjs');
      import(gameAddress);
    `)
    assert.deepEqual(
      specs.sort(),
      ['./a.mjs', './b.mjs', './dyn.mjs', './side.mjs'].sort(),
    )
  })

  test('positive temp artifact root passes inventory and import checks', async (t) => {
    const root = await goodStage(t)
    const report = await checkSceneExport(root)
    assert.equal(report.ok, true)
    assert.equal(report.violations.length, 0)
    for (const name of REQUIRED_GENERATED) assert.equal(report.generated[name], true)
    assert.ok(report.files.includes('player.js'))
    assert.ok(report.files.includes('assets/source-mesh.bin'))
    assert.ok(report.files.includes('assets/cache-warm.glb'))
  })

  test('negative: missing generated WASM fails', async (t) => {
    const root = await goodStage(t)
    await rm(join(root, 'game_bg.wasm'))
    const report = await inspectSceneExport(root)
    assert.equal(report.ok, false)
    assert.ok(
      report.violations.some(
        (v) => v.file === 'game_bg.wasm' && /missing required/.test(v.reason),
      ),
    )
    await assert.rejects(() => checkSceneExport(root), /game_bg\.wasm/)
  })

  test('negative: node: and absolute imports fail', async (t) => {
    const root = await goodStage(t)
    await writeFile(
      join(root, 'player.js'),
      `import fs from 'node:fs';\nimport abs from '/tmp/x.mjs';\n`,
    )
    const report = await inspectSceneExport(root)
    assert.equal(report.ok, false)
    assert.ok(report.violations.some((v) => v.spec === 'node:fs'))
    assert.ok(report.violations.some((v) => v.spec === '/tmp/x.mjs'))
  })

  test('negative: .engine-cache and sources paths fail; unresolved relative fails', async (t) => {
    const root = await goodStage(t)
    await mkdir(join(root, '.engine-cache'), { recursive: true })
    await writeFile(join(root, '.engine-cache/leak.bin'), Buffer.from([1]))
    await mkdir(join(root, 'sources'), { recursive: true })
    await writeFile(join(root, 'sources/raw.glb'), Buffer.from([2]))
    await writeFile(join(root, 'broken.mjs'), `import './missing.mjs';\n`)
    const report = await inspectSceneExport(root)
    assert.equal(report.ok, false)
    assert.ok(
      report.violations.some((v) => v.file.startsWith('.engine-cache/')),
    )
    assert.ok(report.violations.some((v) => v.file.startsWith('sources/')))
    assert.ok(
      report.violations.some(
        (v) => v.spec === './missing.mjs' && /unresolved/.test(v.reason),
      ),
    )
  })

  test('negative: import escaping the export root fails', async (t) => {
    const root = await goodStage(t)
    await writeFile(
      join(root, 'escape.mjs'),
      `import '../outside.mjs';\n`,
    )
    const report = await inspectSceneExport(root)
    assert.equal(report.ok, false)
    assert.ok(
      report.violations.some(
        (v) => v.spec === '../outside.mjs' && /escapes export root/.test(v.reason),
      ),
    )
  })

  test('errors: missing dir and non-directory rejected', async (t) => {
    await assert.rejects(
      () => inspectSceneExport(join(tmpdir(), 'scene-export-missing-' + Date.now())),
      /Expected export directory/,
    )
    const root = await tempRoot(t, 'scene-export-file-')
    const file = join(root, 'not-dir')
    await writeFile(file, 'x')
    await assert.rejects(() => inspectSceneExport(file), /directory/)
  })
}

if (invokedDirectly && !underTest) {
  main(process.argv[2]).catch((error) => {
    console.error(error.message || error)
    process.exitCode = 1
  })
}
