import {test} from 'node:test'
import assert from 'node:assert/strict'
import {Document, NodeIO} from '@gltf-transform/core'
import {compactStaticScene} from './compact-scene.mjs'
test('keeps topology, UV and position error bounds, never mutates input',async()=>{
  const doc=new Document(),buffer=doc.createBuffer()
  const attribute=(type,array)=>doc.createAccessor().setType(type).setBuffer(buffer).setArray(array)
  const xyz=new Float32Array([0,0,0,0.9953,0,0,0,0.3783,0])
  const uv=new Float32Array([0,0,1,0.901221,1,0])
  const indices=new Uint16Array([0,1,2])
  const p=doc.createPrimitive().setAttribute('POSITION',attribute('VEC3',xyz))
    .setAttribute('TEXCOORD_0',attribute('VEC2',uv)).setIndices(attribute('SCALAR',indices))
  doc.createScene().addChild(doc.createNode().setMesh(doc.createMesh().addPrimitive(p)))
  const io=new NodeIO()
  const src=await io.writeBinary(doc),save=src.slice()
  const result=await io.readBinary(await compactStaticScene(src))
  const prim=result.getRoot().listMeshes()[0].listPrimitives()[0]
  assert.deepEqual(prim.getIndices().getArray(),indices)
  assert.deepEqual(src,save)
  for (const [name,values,scale] of [['POSITION',xyz,1024],['TEXCOORD_0',uv,4096]]) {
    const a=prim.getAttribute(name).getArray()
    assert.equal(a.length,values.length)
    assert.ok(a.every((v,i)=>v===Math.round(values[i]*scale)/scale))
  }
})
