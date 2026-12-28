import {build} from 'esbuild'
import {resolve, dirname} from 'node:path'
import {fileURLToPath} from 'node:url'
import {copyFile} from 'node:fs/promises'
const tools = dirname(fileURLToPath(import.meta.url))
export async function buildGeometry(outdir) {
  const src = resolve(tools, '../web/geometry')
  await build({
    entryPoints: {geometry: src + '/runtime.mjs', 'geometry-worker': src + '/worker.mjs'},
    format: 'esm',
    target: 'es2022',
    platform: 'browser',
    bundle: true,
    minify: true,
    nodePaths: [tools + '/node_modules'],
    outdir,
  })
  await copyFile(
    resolve(tools, 'node_modules/meshoptimizer/LICENSE.md'),
    resolve(outdir, 'meshoptimizer-LICENSE.md'),
  )
}
if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  if (!process.argv[2]) throw Error('Expected output directory')
  await buildGeometry(resolve(process.argv[2]))
}
