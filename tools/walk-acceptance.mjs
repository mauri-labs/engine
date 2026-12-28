// First run bun tools/stairwell-e2e.mjs --flight GAME.
import assert from 'node:assert/strict'
import {mkdir,writeFile,copyFile} from 'node:fs/promises'
import {join,resolve} from 'node:path'
import {buildingLayout} from './layout.mjs'
import {runRoute} from './route.mjs'

const root=resolve(process.argv[2]),out=resolve(process.argv[3])
await mkdir(out,{recursive:true})
function plan(y,end){
  const result=buildingLayout({
    start:'lower/start',radius:.18,height:1.4,maxRise:.22,minTread:.09,maxGrade:.8,
    floors:[
      {id:'lower',y:0,bounds:[-2,-2,1,2],points:[{id:'start',at:[-1,-.5]},{id:'bottom',at:[0,-.5]}]},
      {id:'upper',y,bounds:[6,-2,11,2],points:[{id:'top',at:[6.4,-.5]},{id:'finish',at:[end,-.5]}]}
    ],
    links:[{id:'flight',from:'lower/bottom',to:'upper/top',kind:'stairs',steps:18,width:4,clearance:2}]
  })
  assert.equal(result.ok,true)
  return result.paths.find(p=>p.id==='upper/finish').path
}
const step=path=>({ticks:400,capture:true,walk:{requireFloor:true,physics:true,actor:'player',pivotY:.7,radius:.055,vertical:.32,path}})
const path=plan(3,7.4)
for(const [name,steps,expected] of [
  ['return',[step(path),step([...path].reverse())],undefined],
  ['wall',[step(plan(3,10))],'stalled'],
  ['wrong-floor',[step(plan(2,7.4))],'height']
]){
  const report=await runRoute(root,steps,{renderer:'webgl2'})
  const {passed,tick,failure,walks,environment}=report
  console.log(name,passed,tick,failure)
  assert.equal(failure?.reason,expected)
  assert.equal(passed,!expected)
  if(passed)assert.equal(walks.reduce((n,w)=>n+w.floorChecks,0),tick+steps.length)
  if(name==='wall')assert.ok(failure.sweeps.hits.some(hit=>hit.b==='finish-wall'))
  assert.equal(report.revision.buildStatus,'matching')
  for(const frame of report.frames)await copyFile(join(root,frame.path),join(out,name+'-'+frame.index+'.png'))
  await writeFile(join(out,name+'.json'),JSON.stringify({steps,passed,tick,failure,walks,environment},null,2)+'\n')
}
