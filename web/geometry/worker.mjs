import {MeshoptSimplifier} from 'meshoptimizer'
import {buildLevels} from './levels.mjs'
import {decodePages} from './decode.mjs'
self.onmessage = async ({data: {id, job}}) => {
  try {
    let bytes
    if (job.pages) bytes = await decodePages(job.pages, job.sizes)
    else {
      await MeshoptSimplifier.ready
      bytes = buildLevels(MeshoptSimplifier, job.glb, job.budgets, job.policy)
    }
    self.postMessage({id, bytes}, [bytes.buffer])
  } catch (e) {
    self.postMessage({id, error: String(e)})
  }
}
