// Decode PNG/JPEG to sRGB RGBA, emit a PNG preview and gzipped 256-pixel pages.
import {gzipSync} from 'node:zlib'
import sharp from 'sharp'
import {tileImage} from './tile-image.mjs'

const PAGE = 256
const GUTTER = 2
const MAX_PAGES = 256

function asBuffer(bytes) {
  if (Buffer.isBuffer(bytes)) return bytes
  if (bytes instanceof Uint8Array) return Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength)
  throw Error('Expected image bytes')
}

export async function texturePages(bytes, {previewSize = 1024} = {}) {
  if (!Number.isSafeInteger(previewSize) || previewSize < 1) throw Error('Invalid preview size')
  const input = asBuffer(bytes)
  if (!input.byteLength) throw Error('Expected nonempty image bytes')

  const {format} = await sharp(input, {failOn: 'error'}).metadata()
  if (format !== 'png' && format !== 'jpeg') throw Error('Expected PNG or JPEG')

  const {data, info} = await sharp(input, {failOn: 'error'})
    .ensureAlpha()
    .toColourspace('srgb')
    .raw()
    .toBuffer({resolveWithObject: true})
  const {width, height} = info
  if (!(width > 0 && height > 0) || info.channels !== 4) throw Error('Invalid image dimensions')
  if (Math.ceil(width / PAGE) * Math.ceil(height / PAGE) > MAX_PAGES)
    throw Error('Texture exceeds page limit')

  const rgba = new Uint8Array(data)
  const preview = new Uint8Array(
    await sharp(rgba, {raw: {width, height, channels: 4}})
      .resize(previewSize, previewSize, {fit: 'inside'})
      .png()
      .toBuffer(),
  )
  const tiles = tileImage(rgba, width, height, PAGE, GUTTER)
  const pages = tiles.map((tile) => gzipSync(tile))
  return {width, height, preview, pages}
}
