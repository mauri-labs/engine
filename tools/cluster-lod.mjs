// Explicitly selected static, opaque root nodes only. Never merge collision,
// skinning, animation, decals or material seams across a proxy boundary.
import {MeshoptSimplifier as opt} from 'meshoptimizer'
import {buildHierarchy} from '../web/geometry/hierarchy.mjs'

export async function clusterLod(doc, nodes, {cellSize = 40, threshold = 190, ratio = 0.2} = {}) {
  if (!(ratio > 0 && ratio < 1)) throw Error('Invalid proxy ratio')
  await opt.ready
  const root = doc.getRoot(),
    scene = root.getDefaultScene() ?? root.listScenes()[0]
  const materials = root.listMaterials(),
    buffer = root.listBuffers()[0]
  const attr = (type, values) => doc.createAccessor().setBuffer(buffer).setType(type).setArray(values)
  const animated = new Set(root.listAnimations().flatMap((a) => a.listChannels().map((c) => c.getTargetNode())))
  const items = nodes.map((node, i) => {
    if (
      node.getSkin() ||
      animated.has(node) ||
      !scene.listChildren().includes(node) ||
      node.getExtras().mauriHlod
    )
      throw Error('HLOD requires static, ungrouped roots')
    const matrix = node.getWorldMatrix(),
      center = node.getWorldTranslation()
    let radius = 0
    const parts = node
      .getMesh()
      .listPrimitives()
      .map((p) => {
        if (
          p.getMode() !== 4 ||
          p.listTargets().length ||
          p.getMaterial()?.getAlphaMode() !== 'OPAQUE' ||
          p.listSemantics().some((s) => !['POSITION', 'NORMAL', 'TEXCOORD_0'].includes(s))
        )
          throw Error('Unsupported proxy source')
        const positions = p.getAttribute('POSITION').getArray()
        for (let k = 0; k < positions.length; k += 3) {
          const x = positions[k],
            y = positions[k + 1],
            z = positions[k + 2]
          radius = Math.max(
            radius,
            Math.hypot(
              matrix[0] * x + matrix[4] * y + matrix[8] * z,
              matrix[1] * x + matrix[5] * y + matrix[9] * z,
              matrix[2] * x + matrix[6] * y + matrix[10] * z,
            ),
          )
        }
        return {
          positions,
          matrix,
          material: String(materials.indexOf(p.getMaterial())),
          normals: p.getAttribute('NORMAL').getArray(),
          indices: Uint32Array.from(p.getIndices().getArray()),
          uv: p.getAttribute('TEXCOORD_0')?.getArray(),
        }
      })
    return {id: String(i), center, radius, parts}
  })
  const {groups} = buildHierarchy(items, {cellSize, threshold})
  let clusters = 0,
    members = 0,
    original = 0,
    reduced = 0
  for (const {ids, center, radius, parts} of groups) {
    if (ids.length < 2) continue
    const mesh = doc.createMesh('cluster')
    for (const {material, positions, normals, indices, uv} of parts) {
      const target = 3 * Math.max(1, Math.floor((indices.length * ratio) / 3))
      const [lod] = uv
        ? opt.simplifyWithAttributes(indices, positions, 3, uv, 2, [0.2, 0.2], null, target, 0.025, [
            'Permissive',
          ])
        : opt.simplify(indices, positions, 3, target, 0.025)
      const chosen = (lod.length ? lod : indices).slice()
      const [remap, count] = opt.compactMesh(chosen)
      const compact = (values, stride) => {
        const result = new Float32Array(count * stride)
        for (let i = 0; i < remap.length; i++)
          if (remap[i] < count) {
            for (let j = 0; j < stride; j++) result[stride * remap[i] + j] = values[stride * i + j]
          }
        return result
      }
      const p = doc
        .createPrimitive()
        .setMaterial(materials[+material])
        .setIndices(attr('SCALAR', chosen))
        .setAttribute('POSITION', attr('VEC3', compact(positions, 3)))
        .setAttribute('NORMAL', attr('VEC3', compact(normals, 3)))
      if (uv) p.setAttribute('TEXCOORD_0', attr('VEC2', compact(uv, 2)))
      mesh.addPrimitive(p)
      original += indices.length / 3
      reduced += chosen.length / 3
    }
    const mark = (node, proxy) =>
      node.setExtras({...node.getExtras(), mauriHlod: {center, radius, pixels: threshold, proxy}})
    for (const id of ids) mark(nodes[+id], false)
    scene.addChild(mark(doc.createNode('cluster').setTranslation(center).setMesh(mesh), true))
    clusters++
    members += ids.length
  }
  return {clusters, members, original, reduced}
}
