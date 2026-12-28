// Shared content catalog: schema, hashes, limits and package resolution.
// Pure data only — no fetch, signature or executable modules.

const KINDS = new Set(['scene', 'physics', 'vehicle', 'audio', 'texture', 'rules', 'ui'])
const QUALITIES = new Set(['low', 'high', 'base'])
const ACCESS = new Set(['public', 'private'])
const DATA_EXT = new Set([
  'json', 'bin', 'glb', 'gltf', 'png', 'jpg', 'jpeg', 'webp', 'ktx', 'ktx2',
  'hdr', 'exr', 'wav', 'ogg', 'mp3', 'flac', 'aac', 'opus', 'txt', 'csv',
])
const EXECUTABLE_EXT = new Set([
  'js', 'mjs', 'cjs', 'mts', 'cts', 'ts', 'tsx', 'jsx', 'wasm', 'html', 'htm',
  'exe', 'dll', 'so', 'dylib', 'sh', 'bat', 'cmd', 'php', 'py', 'rb', 'jar',
])
const UNSAFE = new Set(['__proto__', 'constructor', 'prototype'])
const ID = /^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/
const VERSION = /^[A-Za-z0-9][A-Za-z0-9._+-]{0,63}$/
const FEATURE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/
const SHA256 = /^[A-Fa-f0-9]{64}$/
const PATH_SEG = /^[A-Za-z0-9._-]+$/

const MAX_PACKAGES = 256
const MAX_FILES_PER_PACKAGE = 256
const MAX_FILES_TOTAL = 4096
const MAX_DEPS = 64
const MAX_REQUIRES = 32
const MAX_FEATURES = 256
const MAX_PATH = 240
const CHUNK_BYTES = 1048576
const MAX_FILE_BYTES = 64 * 1024 * 1024
const MAX_CATALOG_BYTES = 512 * 1024 * 1024

function fail(message) {
  throw new Error(message)
}

function isPlainObject(value) {
  if (value === null || typeof value !== 'object' || Array.isArray(value)) return false
  const proto = Object.getPrototypeOf(value)
  return proto === Object.prototype || proto === null
}

function exactObject(value, keys, label) {
  if (!isPlainObject(value)) fail(label + ' must be an object')
  const seen = Object.keys(value)
  for (const key of seen) {
    if (UNSAFE.has(key)) fail(label + ' has unsafe key')
    if (!keys.includes(key)) fail(label + ' has unknown property ' + key)
  }
  for (const key of keys) {
    if (!Object.hasOwn(value, key)) fail(label + ' missing ' + key)
  }
  return value
}

function requireId(value, label) {
  if (typeof value !== 'string' || !ID.test(value) || UNSAFE.has(value)) fail('Invalid ' + label)
  return value
}

function requireVersion(value) {
  if (typeof value === 'string' && VERSION.test(value)) return value
  if (Number.isSafeInteger(value) && value >= 0) return value
  fail('Invalid version')
}

function uniqueStrings(list, label, max, pattern) {
  if (!Array.isArray(list)) fail(label + ' must be an array')
  if (list.length > max) fail(label + ' exceeds limit')
  const out = []
  const seen = new Set()
  for (let i = 0; i < list.length; i++) {
    const item = list[i]
    if (typeof item !== 'string' || !pattern.test(item) || UNSAFE.has(item)) fail('Invalid ' + label)
    if (seen.has(item)) fail('Duplicate ' + label)
    seen.add(item)
    out.push(item)
  }
  return out
}

function extensionOf(path) {
  const slash = path.lastIndexOf('/')
  const name = slash === -1 ? path : path.slice(slash + 1)
  const dot = name.lastIndexOf('.')
  if (dot <= 0 || dot === name.length - 1) return ''
  return name.slice(dot + 1).toLowerCase()
}

function requirePath(path) {
  if (typeof path !== 'string' || path.length === 0 || path.length > MAX_PATH) fail('Invalid path')
  if (path.startsWith('/') || path.includes('\\') || path.includes('\0')) fail('Unsafe path')
  const parts = path.split('/')
  if (parts.some((part) => !part || part === '.' || part === '..' || !PATH_SEG.test(part))) {
    fail('Unsafe path')
  }
  const ext = extensionOf(path)
  if (EXECUTABLE_EXT.has(ext) || !DATA_EXT.has(ext)) fail('Path is not a data file')
  return path
}

function requireBytes(value, cap) {
  if (!Number.isSafeInteger(value) || value < 0) fail('Invalid bytes')
  if (value > cap) fail('File exceeds byte limit')
  return value
}

function requireSha(value) {
  if (typeof value !== 'string' || !SHA256.test(value)) fail('Invalid sha256')
  return value.toLowerCase()
}

function readOptions(options) {
  if (options === undefined) options = {}
  if (!isPlainObject(options)) fail('Options must be an object')
  for (const key of Object.keys(options)) {
    if (UNSAFE.has(key)) fail('Options has unsafe key')
    if (key !== 'features' && key !== 'maxBytes') fail('Unknown option ' + key)
  }
  const features = new Set()
  if (options.features !== undefined) {
    if (!Array.isArray(options.features)) fail('features must be an array')
    if (options.features.length > MAX_FEATURES) fail('features exceeds limit')
    for (const item of options.features) {
      if (typeof item !== 'string' || !FEATURE.test(item) || UNSAFE.has(item)) fail('Invalid features')
      features.add(item)
    }
  }
  let maxBytes = MAX_CATALOG_BYTES
  if (options.maxBytes !== undefined) {
    if (!Number.isSafeInteger(options.maxBytes) || options.maxBytes < 0) fail('Invalid maxBytes')
    maxBytes = Math.min(options.maxBytes, MAX_CATALOG_BYTES)
  }
  return {features, maxBytes}
}

function freezeCatalog(catalog) {
  for (const pack of catalog.packages) {
    for (const file of pack.files) {
      if (file.chunks) {
        for (const chunk of file.chunks) Object.freeze(chunk)
        Object.freeze(file.chunks)
      }
      Object.freeze(file)
    }
    Object.freeze(pack.files)
    Object.freeze(pack.depends)
    Object.freeze(pack)
  }
  Object.freeze(catalog.packages)
  Object.freeze(catalog.requires)
  return Object.freeze(catalog)
}

function requireFile(value, label) {
  if (!isPlainObject(value)) fail(label + ' must be an object')
  for (const key of Object.keys(value)) {
    if (UNSAFE.has(key)) fail(label + ' has unsafe key')
    if (key !== 'path' && key !== 'bytes' && key !== 'sha256' && key !== 'chunks') {
      fail(label + ' has unknown property ' + key)
    }
  }
  for (const key of ['path', 'bytes', 'sha256']) {
    if (!Object.hasOwn(value, key)) fail(label + ' missing ' + key)
  }
  return value
}

function requireChunks(entry, fileBytes, label) {
  if (fileBytes <= CHUNK_BYTES) {
    if (Object.hasOwn(entry, 'chunks')) fail(label + ' must not have chunks')
    return undefined
  }
  if (!Object.hasOwn(entry, 'chunks')) fail(label + ' missing chunks')
  const list = entry.chunks
  if (!Array.isArray(list)) fail(label + ' chunks must be an array')
  const count = Math.ceil(fileBytes / CHUNK_BYTES)
  if (list.length !== count) fail(label + ' has invalid chunks')
  const chunks = []
  let sum = 0
  for (let i = 0; i < list.length; i++) {
    const chunk = exactObject(list[i], ['bytes', 'sha256'], label + ' chunks[' + i + ']')
    const expected = i === list.length - 1 ? fileBytes - CHUNK_BYTES * i : CHUNK_BYTES
    const bytes = requireBytes(chunk.bytes, CHUNK_BYTES)
    if (bytes === 0 || bytes !== expected) fail(label + ' has invalid chunk size')
    sum += bytes
    chunks.push({bytes, sha256: requireSha(chunk.sha256)})
  }
  if (sum !== fileBytes) fail(label + ' chunk bytes do not match file')
  return chunks
}

export function fileBlocks(file) {
  return file.chunks ?? [file]
}

function assertAcyclic(packages) {
  const byId = new Map(packages.map((pack) => [pack.id, pack]))
  const visiting = new Set()
  const visited = new Set()
  function walk(id) {
    if (visited.has(id)) return
    if (visiting.has(id)) fail('Cyclic package dependencies')
    visiting.add(id)
    for (const dep of byId.get(id).depends) walk(dep)
    visiting.delete(id)
    visited.add(id)
  }
  for (const pack of packages) walk(pack.id)
}

export function validateCatalog(catalog, options) {
  const {features, maxBytes} = readOptions(options)
  exactObject(catalog, ['format', 'id', 'version', 'requires', 'packages'], 'catalog')
  if (catalog.format !== 1) fail('Unsupported catalog format')
  const id = requireId(catalog.id, 'catalog id')
  const version = requireVersion(catalog.version)
  const requires = uniqueStrings(catalog.requires, 'requires', MAX_REQUIRES, FEATURE)
  for (const feature of requires) {
    if (!features.has(feature)) fail('Missing required feature ' + feature)
  }
  if (!Array.isArray(catalog.packages)) fail('packages must be an array')
  if (catalog.packages.length > MAX_PACKAGES) fail('Too many packages')

  const packages = []
  const ids = new Set()
  const paths = new Set()
  let totalBytes = 0
  let totalFiles = 0
  for (let i = 0; i < catalog.packages.length; i++) {
    const raw = exactObject(
      catalog.packages[i],
      ['id', 'kind', 'quality', 'access', 'depends', 'files'],
      'packages[' + i + ']',
    )
    const packId = requireId(raw.id, 'package id')
    if (ids.has(packId)) fail('Duplicate package id')
    ids.add(packId)
    if (!KINDS.has(raw.kind)) fail('Invalid package kind')
    if (!QUALITIES.has(raw.quality)) fail('Invalid package quality')
    if (!ACCESS.has(raw.access)) fail('Invalid package access')
    const depends = uniqueStrings(raw.depends, 'depends', MAX_DEPS, ID)
    if (!Array.isArray(raw.files)) fail('files must be an array')
    if (raw.files.length > MAX_FILES_PER_PACKAGE) fail('Too many files')
    const files = []
    for (let f = 0; f < raw.files.length; f++) {
      const entry = requireFile(raw.files[f], 'files[' + f + ']')
      const path = requirePath(entry.path)
      if (paths.has(path)) fail('Duplicate path')
      paths.add(path)
      const bytes = requireBytes(entry.bytes, MAX_FILE_BYTES)
      totalBytes += bytes
      if (totalBytes > maxBytes) fail('Catalog exceeds maxBytes')
      const record = {path, bytes, sha256: requireSha(entry.sha256)}
      const chunks = requireChunks(entry, bytes, 'files[' + f + ']')
      if (chunks) record.chunks = chunks
      files.push(record)
    }
    totalFiles += files.length
    if (totalFiles > MAX_FILES_TOTAL) fail('Too many files')
    packages.push({
      id: packId,
      kind: raw.kind,
      quality: raw.quality,
      access: raw.access,
      depends,
      files,
    })
  }

  const byId = new Map(packages.map((pack) => [pack.id, pack]))
  for (const pack of packages) {
    for (const dep of pack.depends) {
      if (dep === pack.id) fail('Package depends on itself')
      const target = byId.get(dep)
      if (!target) fail('Missing package dependency ' + dep)
      if (pack.access === 'public' && target.access !== 'public') {
        fail('Public package depends on private package')
      }
    }
  }
  assertAcyclic(packages)
  assertPublicIsolation(packages)

  return freezeCatalog({format: 1, id, version, requires, packages})
}

function assertPublicIsolation(packages) {
  const byId = new Map(packages.map((pack) => [pack.id, pack]))
  for (const pack of packages) {
    if (pack.access !== 'public') continue
    const stack = pack.depends.slice()
    const seen = new Set()
    while (stack.length) {
      const dep = stack.pop()
      if (seen.has(dep)) continue
      seen.add(dep)
      const target = byId.get(dep)
      if (!target) fail('Missing package dependency ' + dep)
      if (target.access !== 'public') fail('Public package depends on private package')
      for (const next of target.depends) stack.push(next)
    }
  }
}

function packageIndex(validated) {
  if (!isPlainObject(validated) || validated.format !== 1 || !Array.isArray(validated.packages)) {
    fail('Expected validated catalog')
  }
  const byId = new Map()
  for (const pack of validated.packages) {
    if (!isPlainObject(pack) || typeof pack.id !== 'string') fail('Expected validated catalog')
    byId.set(pack.id, pack)
  }
  return byId
}

export function resolvePackages(validated, ids) {
  const byId = packageIndex(validated)
  if (!Array.isArray(ids)) fail('ids must be an array')
  const ordered = []
  const seen = new Set()
  const visiting = new Set()

  function visit(id) {
    if (typeof id !== 'string' || !byId.has(id)) fail('Unknown package ' + id)
    if (seen.has(id)) return
    if (visiting.has(id)) fail('Cyclic package dependencies')
    visiting.add(id)
    const pack = byId.get(id)
    const depends = Array.isArray(pack.depends) ? pack.depends : []
    for (const dep of depends) visit(dep)
    visiting.delete(id)
    seen.add(id)
    ordered.push(pack)
  }

  for (const id of ids) visit(id)
  return Object.freeze(ordered)
}
