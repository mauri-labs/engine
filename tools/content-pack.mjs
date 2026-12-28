// Portable content packer: signed catalogs and content-addressed blocks.
import {createHash, createPrivateKey, createPublicKey, sign, verify} from 'node:crypto'
import {lstat, mkdir, open, readdir, readFile, realpath, writeFile} from 'node:fs/promises'
import {basename, dirname, isAbsolute, join, relative, resolve, sep} from 'node:path'
import {fileURLToPath} from 'node:url'
import {fileBlocks, validateCatalog} from '../web/package-catalog.mjs'

const CHUNK_BYTES = 1048576
const MAX_FILE_BYTES = 64 * 1024 * 1024
const MAX_CATALOG_BYTES = 512 * 1024 * 1024
const MAX_CATALOG_JSON = 64 * 1024 * 1024
const EXECUTABLE_EXT = new Set([
  'js', 'mjs', 'cjs', 'mts', 'cts', 'ts', 'tsx', 'jsx', 'wasm', 'html', 'htm',
  'exe', 'dll', 'so', 'dylib', 'sh', 'bat', 'cmd', 'php', 'py', 'rb', 'jar',
])

function fail(message) {
  throw new Error(message)
}

function sha256(bytes) {
  return createHash('sha256').update(bytes).digest('hex')
}

function inside(root, target) {
  const rel = relative(root, target)
  return rel === '' || (!isAbsolute(rel) && rel !== '..' && !rel.startsWith('..' + sep))
}

function extensionOf(path) {
  const slash = path.lastIndexOf('/')
  const name = slash === -1 ? path : path.slice(slash + 1)
  const dot = name.lastIndexOf('.')
  if (dot <= 0 || dot === name.length - 1) return ''
  return name.slice(dot + 1).toLowerCase()
}

function requireEd25519(key, type) {
  if (!key || typeof key !== 'object' || key.type !== type) fail('Expected Ed25519 ' + type + ' KeyObject')
  if (key.asymmetricKeyType !== 'ed25519') fail('Expected Ed25519 key')
  return key
}

const RECIPE_KEYS = ['format', 'id', 'version', 'requires', 'packages']
const PACK_KEYS = ['id', 'kind', 'quality', 'access', 'depends', 'files']

function exactKeys(value, keys, label) {
  if (value === null || typeof value !== 'object' || Array.isArray(value)) fail(label + ' must be an object')
  for (const key of Object.keys(value)) {
    if (!keys.includes(key)) fail(label + ' has unknown property ' + key)
  }
  for (const key of keys) {
    if (!Object.hasOwn(value, key)) fail(label + ' missing ' + key)
  }
}

function recipeFiles(recipe) {
  exactKeys(recipe, RECIPE_KEYS, 'Recipe')
  if (!Array.isArray(recipe.packages)) fail('packages must be an array')
  const paths = []
  const seen = new Set()
  for (let i = 0; i < recipe.packages.length; i++) {
    const pack = recipe.packages[i]
    exactKeys(pack, PACK_KEYS, 'packages[' + i + ']')
    if (!Array.isArray(pack.files)) fail('files must be an array')
    for (const path of pack.files) {
      if (typeof path !== 'string') fail('Recipe files must be relative strings')
      if (EXECUTABLE_EXT.has(extensionOf(path))) fail('Executable files are not allowed')
      if (seen.has(path)) fail('Duplicate path')
      seen.add(path)
      paths.push(path)
    }
  }
  return paths
}

function draftCatalog(recipe) {
  return {
    format: recipe.format,
    id: recipe.id,
    version: recipe.version,
    requires: Array.isArray(recipe.requires) ? recipe.requires.slice() : recipe.requires,
    packages: recipe.packages.map((pack) => ({
      id: pack.id,
      kind: pack.kind,
      quality: pack.quality,
      access: pack.access,
      depends: Array.isArray(pack.depends) ? pack.depends.slice() : pack.depends,
      files: pack.files.map((path) => ({path, bytes: 0, sha256: '0'.repeat(64)})),
    })),
  }
}

function featuresOf(recipe) {
  return Array.isArray(recipe.requires) ? recipe.requires : []
}

async function resolveRoot(root) {
  if (typeof root !== 'string' || root.length === 0) fail('Invalid root')
  const real = await realpath(root)
  const stat = await lstat(real)
  if (!stat.isDirectory()) fail('Root must be a directory')
  return real
}

async function canonicalPath(path) {
  if (typeof path !== 'string' || path.length === 0) fail('Invalid path')
  const resolved = resolve(path)
  const missing = []
  let current = resolved
  for (;;) {
    try {
      const real = await realpath(current)
      return missing.length ? join(real, ...missing.reverse()) : real
    } catch (error) {
      if (error.code !== 'ENOENT') throw error
      const parent = dirname(current)
      if (parent === current) fail('Invalid path')
      missing.push(basename(current))
      current = parent
    }
  }
}

async function readCapped(path, maxBytes, label) {
  const handle = await open(path, 'r')
  try {
    const stat = await handle.stat()
    if (!stat.isFile()) fail(label + ' must be a regular file')
    if (stat.size > maxBytes) fail(label + ' exceeds byte limit')
    const bytes = Buffer.alloc(stat.size)
    let offset = 0
    while (offset < bytes.byteLength) {
      const {bytesRead} = await handle.read(bytes, offset, Math.min(CHUNK_BYTES, bytes.byteLength - offset), offset)
      if (bytesRead === 0) fail(label + ' size changed while reading')
      offset += bytesRead
    }
    const extra = Buffer.alloc(1)
    const more = await handle.read(extra, 0, 1, bytes.byteLength)
    if (more.bytesRead !== 0) fail(label + ' exceeds byte limit')
    return bytes
  } finally {
    await handle.close()
  }
}

async function readRegular(path, label, maxBytes) {
  const stat = await lstat(path)
  if (stat.isSymbolicLink() || !stat.isFile()) fail(label + ' must be a regular file')
  if (maxBytes === undefined) return readFile(path)
  if (stat.size > maxBytes) fail(label + ' exceeds byte limit')
  return readCapped(path, maxBytes, label)
}

async function resolveSource(rootReal, relPath) {
  const target = resolve(rootReal, relPath)
  if (!inside(rootReal, target) || target === rootReal) fail('Path escapes root')
  const parts = relPath.split('/')
  let current = rootReal
  for (const part of parts) {
    current = join(current, part)
    let stat
    try {
      stat = await lstat(current)
    } catch (error) {
      if (error.code === 'ENOENT') fail('Missing source file ' + relPath)
      throw error
    }
    if (stat.isSymbolicLink()) fail('Symlinks are unsupported')
  }
  const real = await realpath(current)
  if (!inside(rootReal, real) || real === rootReal) fail('Path escapes root')
  const stat = await lstat(real)
  if (!stat.isFile()) fail('Source is not a file')
  if (stat.mode & 0o111) fail('Executable files are not allowed')
  if (stat.size > MAX_FILE_BYTES) fail('File exceeds byte limit')
  return real
}

async function readExact(handle, length, position, label) {
  if (!Number.isSafeInteger(length) || length < 0 || length > CHUNK_BYTES) {
    fail(label + ' exceeds byte limit')
  }
  const bytes = Buffer.alloc(length)
  let offset = 0
  while (offset < length) {
    const {bytesRead} = await handle.read(bytes, offset, length - offset, position + offset)
    if (bytesRead === 0) fail(label + ' size changed while reading')
    offset += bytesRead
  }
  return bytes
}

async function ingestSource(rootReal, relPath) {
  const real = await resolveSource(rootReal, relPath)
  const handle = await open(real, 'r')
  try {
    const stat = await handle.stat()
    if (!stat.isFile()) fail('Source file must be a regular file')
    if (stat.size > MAX_FILE_BYTES) fail('File exceeds byte limit')
    const size = stat.size
    const whole = createHash('sha256')
    const blocks = []
    const record = {path: relPath, bytes: size, sha256: ''}
    if (size <= CHUNK_BYTES) {
      const bytes = await readExact(handle, size, 0, 'Source file')
      whole.update(bytes)
      record.sha256 = whole.digest('hex')
      blocks.push({sha256: record.sha256, bytes})
    } else {
      const chunks = []
      for (let offset = 0; offset < size; offset += CHUNK_BYTES) {
        const length = Math.min(CHUNK_BYTES, size - offset)
        const bytes = await readExact(handle, length, offset, 'Source file')
        whole.update(bytes)
        const hash = sha256(bytes)
        chunks.push({bytes: length, sha256: hash})
        blocks.push({sha256: hash, bytes})
      }
      record.sha256 = whole.digest('hex')
      record.chunks = chunks
    }
    const extra = Buffer.alloc(1)
    const more = await handle.read(extra, 0, 1, size)
    if (more.bytesRead !== 0) fail('Source file exceeds byte limit')
    return {record, blocks}
  } finally {
    await handle.close()
  }
}

function catalogBytes(catalog) {
  return Buffer.from(JSON.stringify(catalog), 'utf8')
}

async function listFiles(dir, prefix = '') {
  const out = []
  const entries = await readdir(dir, {withFileTypes: true})
  for (const entry of entries) {
    const rel = prefix ? prefix + '/' + entry.name : entry.name
    if (entry.isSymbolicLink()) fail('Symlinks are unsupported')
    if (entry.isDirectory()) out.push(...(await listFiles(join(dir, entry.name), rel)))
    else if (entry.isFile()) out.push(rel)
    else fail('Unsupported package entry ' + rel)
  }
  return out
}

async function prepareDestination(destination) {
  if (typeof destination !== 'string' || destination.length === 0) fail('Invalid destination')
  const dest = resolve(destination)
  try {
    const stat = await lstat(dest)
    if (stat.isSymbolicLink()) fail('Destination must not be a symlink')
    if (!stat.isDirectory()) fail('Destination must be a directory')
    const names = await readdir(dest)
    if (names.length) fail('Destination already contains unrelated data')
  } catch (error) {
    if (error.code !== 'ENOENT') throw error
    await mkdir(dest, {recursive: true})
  }
  return dest
}

function expectedEntries(catalog) {
  const hashes = new Set()
  for (const pack of catalog.packages) {
    for (const file of pack.files) {
      for (const block of fileBlocks(file)) hashes.add(block.sha256)
    }
  }
  return ['catalog.json', 'catalog.sig', ...[...hashes].sort().map((hash) => 'blocks/' + hash)]
}

function totalsOf(catalog) {
  let files = 0
  let bytes = 0
  const blocks = new Set()
  for (const pack of catalog.packages) {
    for (const file of pack.files) {
      files += 1
      bytes += file.bytes
      for (const block of fileBlocks(file)) blocks.add(block.sha256)
    }
  }
  return {packages: catalog.packages.length, files, bytes, blocks: blocks.size}
}

function compareUtf8(left, right) {
  const a = Buffer.from(left, 'utf8')
  const b = Buffer.from(right, 'utf8')
  const n = Math.min(a.length, b.length)
  for (let i = 0; i < n; i++) {
    if (a[i] !== b[i]) return a[i] < b[i] ? -1 : 1
  }
  return a.length - b.length
}

function physicsFingerprintOf(catalog) {
  const files = []
  for (const pack of catalog.packages) {
    if (pack.kind !== 'physics') continue
    for (const file of pack.files) files.push(file)
  }
  if (files.length === 0) return null
  files.sort((left, right) => compareUtf8(left.path, right.path))
  const hash = createHash('sha256')
  for (const file of files) {
    const path = Buffer.from(file.path, 'utf8')
    const length = Buffer.alloc(4)
    length.writeUInt32BE(path.byteLength)
    hash.update(length)
    hash.update(path)
    hash.update(Buffer.from(file.sha256, 'ascii'))
  }
  return hash.digest('hex')
}

function packageMap(catalog) {
  return new Map(catalog.packages.map((pack) => [pack.id, pack]))
}

function fileKey(file) {
  const record = {bytes: file.bytes, path: file.path, sha256: file.sha256}
  if (Array.isArray(file.chunks)) {
    record.chunks = file.chunks.map((chunk) => ({bytes: chunk.bytes, sha256: chunk.sha256}))
  }
  return record
}

function packageKey(pack) {
  return JSON.stringify({
    access: pack.access,
    depends: pack.depends.slice().sort(),
    files: pack.files
      .map(fileKey)
      .sort((left, right) => (left.path < right.path ? -1 : left.path > right.path ? 1 : 0)),
    id: pack.id,
    kind: pack.kind,
    quality: pack.quality,
  })
}

function samePackage(left, right) {
  return packageKey(left) === packageKey(right)
}

function diffSide(left, right, filter) {
  const added = []
  const removed = []
  const changed = []
  for (const [id, pack] of right) {
    if (filter && !filter(pack) && !(left.has(id) && filter(left.get(id)))) continue
    if (!left.has(id)) added.push(id)
    else if (!samePackage(left.get(id), pack)) changed.push({id})
  }
  for (const [id, pack] of left) {
    if (filter && !filter(pack) && !(right.has(id) && filter(right.get(id)))) continue
    if (!right.has(id)) removed.push(id)
  }
  added.sort()
  removed.sort()
  changed.sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0))
  return {added, removed, changed}
}

export async function buildPackage(recipe, root, destination, privateKey) {
  requireEd25519(privateKey, 'private')
  const paths = recipeFiles(recipe)
  const draft = validateCatalog(draftCatalog(recipe), {features: featuresOf(recipe)})
  const rootReal = await resolveRoot(root)
  const destCanon = await canonicalPath(destination)
  if (inside(rootReal, destCanon) || inside(destCanon, rootReal)) {
    fail('Destination overlaps source root')
  }
  const ingested = new Map()
  let totalBytes = 0
  for (const path of paths) {
    const item = await ingestSource(rootReal, path)
    totalBytes += item.record.bytes
    if (totalBytes > MAX_CATALOG_BYTES) fail('Catalog exceeds maxBytes')
    ingested.set(path, item)
  }
  const catalog = validateCatalog(
    {
      format: recipe.format,
      id: recipe.id,
      version: recipe.version,
      requires: Array.isArray(recipe.requires) ? recipe.requires.slice() : recipe.requires,
      packages: recipe.packages.map((pack) => ({
        id: pack.id,
        kind: pack.kind,
        quality: pack.quality,
        access: pack.access,
        depends: Array.isArray(pack.depends) ? pack.depends.slice() : pack.depends,
        files: pack.files.map((path) => ingested.get(path).record),
      })),
    },
    {features: featuresOf(recipe)},
  )
  void draft
  const body = catalogBytes(catalog)
  const signature = sign(null, body, privateKey)
  const dest = await prepareDestination(destination)
  await mkdir(join(dest, 'blocks'), {recursive: true})
  const written = new Set()
  for (const item of ingested.values()) {
    for (const block of item.blocks) {
      if (written.has(block.sha256)) continue
      written.add(block.sha256)
      await writeFile(join(dest, 'blocks', block.sha256), block.bytes)
    }
  }
  await writeFile(join(dest, 'catalog.json'), body)
  await writeFile(join(dest, 'catalog.sig'), signature)
  return catalog
}

async function loadVerified(destination, publicKey) {
  requireEd25519(publicKey, 'public')
  if (typeof destination !== 'string' || destination.length === 0) fail('Invalid package')
  const dest = resolve(destination)
  const stat = await lstat(dest)
  if (stat.isSymbolicLink() || !stat.isDirectory()) fail('Package must be a directory')
  const body = await readRegular(join(dest, 'catalog.json'), 'catalog.json', MAX_CATALOG_JSON)
  const signature = await readRegular(join(dest, 'catalog.sig'), 'catalog.sig', 64)
  if (signature.byteLength !== 64) fail('Invalid signature')
  if (!verify(null, body, publicKey, signature)) fail('Invalid signature')
  let parsed
  try {
    parsed = JSON.parse(body.toString('utf8'))
  } catch {
    fail('Invalid catalog JSON')
  }
  const catalog = validateCatalog(parsed, {features: Array.isArray(parsed.requires) ? parsed.requires : []})
  if (!body.equals(catalogBytes(catalog))) fail('Catalog is not deterministic JSON')
  const names = (await listFiles(dest)).sort()
  const expected = expectedEntries(catalog).sort()
  if (names.length !== expected.length || names.some((name, i) => name !== expected[i])) {
    fail('Package contents do not match catalog')
  }
  const seen = new Map()
  for (const pack of catalog.packages) {
    for (const file of pack.files) {
      const whole = createHash('sha256')
      let total = 0
      for (const ref of fileBlocks(file)) {
        let block = seen.get(ref.sha256)
        if (!block) {
          block = await readRegular(
            join(dest, 'blocks', ref.sha256),
            'block',
            Math.min(ref.bytes, CHUNK_BYTES),
          )
          seen.set(ref.sha256, block)
        }
        if (block.byteLength !== ref.bytes) fail('Block size mismatch')
        if (sha256(block) !== ref.sha256) fail('Block hash mismatch')
        whole.update(block)
        total += block.byteLength
      }
      if (total !== file.bytes) fail('Block size mismatch')
      if (whole.digest('hex') !== file.sha256) fail('Block hash mismatch')
    }
  }
  return {
    catalog,
    report: {
      ok: true,
      id: catalog.id,
      version: catalog.version,
      ...totalsOf(catalog),
      physicsFingerprint: physicsFingerprintOf(catalog),
    },
  }
}

export async function verifyPackage(destination, publicKey) {
  return (await loadVerified(destination, publicKey)).report
}

export async function diffPackages(left, right, publicKey) {
  const before = await loadVerified(left, publicKey)
  const after = await loadVerified(right, publicKey)
  const leftMap = packageMap(before.catalog)
  const rightMap = packageMap(after.catalog)
  const physics = (pack) => pack.kind === 'physics'
  const leftTotals = before.report
  const rightTotals = after.report
  return {
    packages: diffSide(leftMap, rightMap, null),
    physics: diffSide(leftMap, rightMap, physics),
    left: {
      id: leftTotals.id,
      version: leftTotals.version,
      packages: leftTotals.packages,
      files: leftTotals.files,
      bytes: leftTotals.bytes,
      blocks: leftTotals.blocks,
      physicsFingerprint: leftTotals.physicsFingerprint,
    },
    right: {
      id: rightTotals.id,
      version: rightTotals.version,
      packages: rightTotals.packages,
      files: rightTotals.files,
      bytes: rightTotals.bytes,
      blocks: rightTotals.blocks,
      physicsFingerprint: rightTotals.physicsFingerprint,
    },
  }
}

function parseArgv(argv) {
  const command = argv[0]
  const flags = {}
  const positional = []
  for (let i = 1; i < argv.length; i++) {
    const item = argv[i]
    if (item.startsWith('--')) {
      const value = argv[i + 1]
      if (value === undefined || value.startsWith('--')) fail('Missing value for ' + item)
      flags[item.slice(2)] = value
      i += 1
    } else positional.push(item)
  }
  return {command, flags, positional}
}

async function loadPrivate(path) {
  return createPrivateKey(await readFile(path))
}

async function loadPublic(path) {
  return createPublicKey(await readFile(path))
}

export async function runCli(argv) {
  const {command, flags, positional} = parseArgv(argv)
  if (command === 'create') {
    if (!flags.recipe || !flags.root || !flags.out || !flags.key) fail('create requires --recipe --root --out --key')
    const recipe = JSON.parse(await readFile(flags.recipe, 'utf8'))
    return buildPackage(recipe, flags.root, flags.out, await loadPrivate(flags.key))
  }
  if (command === 'verify') {
    if (!flags.package || !flags.key) fail('verify requires --package --key')
    return verifyPackage(flags.package, await loadPublic(flags.key))
  }
  if (command === 'diff') {
    if (positional.length !== 2 || !flags.key) fail('diff requires LEFT RIGHT --key')
    return diffPackages(positional[0], positional[1], await loadPublic(flags.key))
  }
  fail('Expected create, verify or diff')
}

const self = fileURLToPath(import.meta.url)

function startCli() {
  runCli(process.argv.slice(2)).then(
    (report) => {
      process.stdout.write(JSON.stringify(report) + '\n')
    },
    (error) => {
      process.stderr.write(String(error && error.message ? error.message : error) + '\n')
      process.exitCode = 1
    },
  )
}

if (process.argv[1]) {
  const launched = resolve(process.argv[1])
  if (launched === self) startCli()
  else {
    realpath(launched).then(
      async (realLaunched) => {
        try {
          if (realLaunched === (await realpath(self))) startCli()
        } catch {
          // Imported modules and missing argv paths are not CLI entries.
        }
      },
      () => {},
    )
  }
}
