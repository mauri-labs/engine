// Split an RGBA image into guttered square tiles. Gutters clamp to the whole
// image, including partial last tiles, so atlas neighbors never leak in.
export function tileImage(rgba, width, height, size = 256, border = 2) {
  if (
    ![width, height, size, border].every(Number.isSafeInteger) ||
    width < 1 ||
    height < 1 ||
    size < 1 ||
    border < 0 ||
    rgba.length !== width * height * 4
  )
    throw RangeError('Invalid tile dimensions')
  const cols = Math.ceil(width / size)
  const rows = Math.ceil(height / size)
  const edge = size + 2 * border
  const tiles = []
  for (let ty = 0; ty < rows; ty++) {
    for (let tx = 0; tx < cols; tx++) {
      const tile = new Uint8Array(edge * edge * 4)
      for (let y = 0; y < edge; y++) {
        const srcY = clamp(ty * size - border + y, 0, height - 1)
        for (let x = 0; x < edge; x++) {
          const srcX = clamp(tx * size - border + x, 0, width - 1)
          const src = (srcY * width + srcX) * 4
          const dst = (y * edge + x) * 4
          tile[dst] = rgba[src]
          tile[dst + 1] = rgba[src + 1]
          tile[dst + 2] = rgba[src + 2]
          tile[dst + 3] = rgba[src + 3]
        }
      }
      tiles.push(tile)
    }
  }
  return tiles
}

function clamp(value, lo, hi) {
  return value < lo ? lo : value > hi ? hi : value
}
