#!/usr/bin/env bun
import {readFile} from 'node:fs/promises'
import {createRequire} from 'node:module'
import {join, resolve} from 'node:path'
import {fileURLToPath, pathToFileURL} from 'node:url'
import {guides2d} from '../tools/guides2d.mjs'

const repo = fileURLToPath(new URL('..', import.meta.url))
const ts = createRequire(join(repo, 'tools/package.json'))('typescript')
const issues = []
const exportCache = new Map()

function parseSnippets(md) {
  const out = []
  for (const part of md.split(/^### `/m).slice(1)) {
    const tick = part.indexOf('`')
    const id = part.slice(0, tick)
    const block = part.match(/```js\n([\s\S]*?)\n```/)
    if (!block) {
      issues.push(`${id}: missing js snippet`)
      continue
    }
    out.push({id, snippet: block[1]})
  }
  return out
}

function parseImports(snippet) {
  const found = []
  const re = /import\s*\{([^}]+)\}\s*from\s*['"](\.\/2d\/[^'"]+)['"]/g
  let m
  while ((m = re.exec(snippet))) {
    const names = m[1].split(',').flatMap((part) => {
      const token = part.trim()
      if (!token) return []
      const name = token.match(/^([A-Za-z_$][\w$]*)(?:\s+as\s+[A-Za-z_$][\w$]*)?$/)
      if (!name) {
        issues.push(`bad import binding "${token}" from ${m[2]}`)
        return []
      }
      return [name[1]]
    })
    found.push({spec: m[2], names})
  }
  return found
}

function syntaxCheck(id, snippet) {
  const {diagnostics} = ts.transpileModule(snippet, {
    compilerOptions: {
      target: ts.ScriptTarget.ES2022,
      module: ts.ModuleKind.ESNext,
    },
    reportDiagnostics: true,
    fileName: `${id.replaceAll('/', '-')}.mjs`,
  })
  for (const d of diagnostics || []) {
    if (d.category !== ts.DiagnosticCategory.Error) continue
    issues.push(`${id}: ${ts.flattenDiagnosticMessageText(d.messageText, '\n')}`)
  }
}

async function exportedNames(spec) {
  let keys = exportCache.get(spec)
  if (keys) return keys
  const file = resolve(repo, 'web', spec.replace(/^\.\//, ''))
  try {
    keys = new Set(Object.keys(await import(pathToFileURL(file).href)))
  } catch (error) {
    issues.push(`${spec}: import failed: ${error?.message || error}`)
    keys = new Set()
  }
  exportCache.set(spec, keys)
  return keys
}

const markdown = guides2d()
const docsPath = join(repo, 'docs/2d-modules.md')
const docs = await readFile(docsPath, 'utf8')
if (docs !== markdown) issues.push('docs/2d-modules.md does not equal guides2d()')

const snippets = parseSnippets(markdown)
for (const {id, snippet} of snippets) {
  syntaxCheck(id, snippet)
  const imports = parseImports(snippet)
  if (!imports.length) {
    issues.push(`${id}: no ./2d/*.mjs named import`)
    continue
  }
  const expected = `./${id}.mjs`
  for (const {spec, names} of imports) {
    if (spec !== expected) issues.push(`${id}: imports ${spec}, expected ${expected}`)
    const exported = await exportedNames(spec)
    for (const name of names) {
      if (!exported.has(name)) issues.push(`${id}: ${name} not exported by ${spec}`)
    }
  }
}

if (issues.length) {
  console.error(issues.join('\n'))
  process.exitCode = 1
} else {
  console.log('guides2d snippets OK', snippets.length)
}
