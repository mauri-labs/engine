// Offline packaging only. Keep the standard GLB decoder and the original topology.
import {NodeIO,VertexLayout} from '@gltf-transform/core'
import {KHRMaterialsUnlit,KHRMaterialsClearcoat} from '@gltf-transform/extensions'
import sharp from 'sharp'

export async function compactStaticScene(bytes) {
  const io=new NodeIO().registerExtensions([KHRMaterialsUnlit,KHRMaterialsClearcoat])
    .setVertexLayout(VertexLayout.SEPARATE)
  const doc=await io.readBinary(bytes), root=doc.getRoot()
  if(root.listAnimations().length||root.listSkins().length) throw Error('Expected a static scene')
  for(const mesh of root.listMeshes()) for(const p of mesh.listPrimitives()){
    if(p.listTargets().length) throw Error('Unexpected morph targets')
    for(const attr of p.listSemantics()){
      const a=p.getAttribute(attr).getArray()
      const scale={POSITION:1024,NORMAL:256,COLOR_0:256,TEXCOORD_0:4096,TEXCOORD_1:4096}[attr]
      if(!scale||!(a instanceof Float32Array))continue
      for(let i=0;i<a.length;i++)a[i]=Math.round(a[i]*scale)/scale
    }
  }
  // Compress only opaque base colour, preserve alpha masks and data channels.
  const colours=new Set(root.listMaterials().map(m=>m.getBaseColorTexture()))
  for(const texture of colours){
    if(!texture || texture.getMimeType()!=='image/png')continue
    const input=texture.getImage()
    const image=sharp(input)
    if(!(await image.stats()).isOpaque)continue
    const encoded=await image.jpeg({quality:88,chromaSubsampling:'4:4:4'}).toBuffer()
    if(encoded.length<input.length)texture.setImage(encoded).setMimeType('image/jpeg')
  }
  return io.writeBinary(doc)
}
