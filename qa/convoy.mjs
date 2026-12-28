import {execFileSync,spawn} from 'node:child_process'
import {readFile,mkdtemp,rm} from 'node:fs/promises'
import {tmpdir} from 'node:os'
import {join,resolve} from 'node:path'
import {randomUUID,randomBytes,createHmac} from 'node:crypto'
import {once} from 'node:events'
import {setTimeout as sleep} from 'node:timers/promises'
import assert from 'node:assert/strict'
import {encode} from '../../arena/sdk/browser/msgpack.js'
import {WireCodec,PROTOBUF} from '../../arena/sdk/browser/match-v1.js'
import {INITIAL,step} from '../web/gameplay/convoy.mjs'

const db=new URL(process.env.MAURI_MATCH_TEST_DATABASE_URL)
assert.equal(db.hostname,'127.0.0.1')
assert.equal(db.pathname,'/convoy')
const dir=await mkdtemp(join(tmpdir(),'convoy-'))
const admin=randomBytes(32).toString('hex'),key=randomBytes(32).toString('hex')
const id=randomUUID(),gameId='harbor-convoy'
const children=new Set(),sockets=new Set()
let release
async function wait(test,ms=10000){
  const until=Date.now()+ms
  while(Date.now()<until){const value=await test();if(value)return value;await sleep(40)}
  throw Error('Timeout: '+test.toString().slice(0,135))
}
async function start(label){
  const file=join(dir,label)
  const child=spawn(process.env.MAURI_FIXTURE_BINARY,['--exact','serve_lifecycle_fixture'],{
    cwd:'../arena',stdio:['ignore','inherit','inherit'],env:{...process.env,
      MAURI_LIFECYCLE_FIXTURE:dir,MAURI_ADMIN_TOKEN:admin,MAURI_TICKET_SECRET:key,
      MAURI_CLUB_URL:'http://127.0.0.1:1',MAURI_PORT_FILE:file,MAURI_LOBBY_GAMES:gameId}})
  children.add(child)
  const port=await wait(async()=>{
    if(child.exitCode!==null)throw Error('Fixture stopped')
    return readFile(file,'utf8').catch(()=>null)
  })
  const url='http://127.0.0.1:'+port
  await wait(()=>fetch(url+'/readyz').then(r=>r.ok).catch(()=>false))
  return {child,url}
}
function sql(expression){
  return execFileSync('psql',['-XAt','-v','ON_ERROR_STOP=1','-c','select '+expression+" from mauri_match.match_sessions where id='"+id+"'"],{encoding:'utf8'}).trim()
}
async function connect(host,role){
  const payload=Buffer.from(encode({aud:'match',matchId:id,release,gameId,role,exp:Math.floor(Date.now()/1000)+120})).toString('base64url')
  const ticket=payload+'.'+createHmac('sha256',key).update(payload).digest('base64url')
  const ws=new WebSocket(host.url.replace('http:','ws:')+'/ws/'+id,[PROTOBUF])
  sockets.add(ws)
  const codec=new WireCodec(),queue=[]
  ws.binaryType='arraybuffer'
  ws.onmessage=({data})=>{const m=codec.decode(data);if(m.type==='state')queue.push(m)}
  const send=m=>ws.send(codec.encode(m))
  await once(ws,'open',{signal:AbortSignal.timeout(5000)})
  assert.equal(ws.protocol,PROTOBUF)
  send({type:'auth',ticket,protocol:1})
  return {ws,send:(seq,tick,thrust)=>send({type:'input',seq,payload:{tick,thrust}}),
    async read(test){
      try{return await wait(()=>{const i=queue.findIndex(m=>test(m.view,m));return i<0?null:queue.splice(0,i+1)[i]})}
      catch(err){throw Error('Seat '+role+' '+test+' ws='+ws.readyState+' last '+JSON.stringify(queue.at(-1)),{cause:err})}
    }}
}
try{
  const first=await start('primary')
  const register=(...args)=>execFileSync(process.execPath,['../arena/cli/match.mjs',...args],{
    encoding:'utf8',env:{...process.env,MAURI_MATCH_URL:first.url,MAURI_ADMIN_TOKEN:admin}})
  release=JSON.parse(register('publish',resolve('qa/convoy'),'--no-build')).release
  register('activate',gameId,release)
  const response=await fetch(first.url+'/internal/matches/'+id,{method:'POST',headers:{
    'X-Admin-Token':admin,'Content-Type':'application/msgpack'},body:encode({gameId,seats:2})})
  assert.ok(response.ok,'Create match '+response.status)
  const joined=v=>v.online.every(Boolean)
  let a=await connect(first,0),b=await connect(first,1)
  assert.deepEqual((await a.read(joined)).view.state,INITIAL)
  await b.read(joined)
  a.send(1,0,1)
  await a.read(v=>v.ready)
  b.send(1,0,1)
  let predicted=step(INITIAL,1,1)
  for(const c of [a,b])assert.deepEqual((await c.read(v=>v.state[1]===1)).view.state,predicted)
  b.ws.close()
  await a.read(v=>!v.online[1])
  a.send(2,1,0)
  predicted=step(predicted,0,0)
  const solo=await a.read(v=>v.state[1]===2)
  assert.equal(solo.view.bots,1)
  assert.deepEqual(solo.view.state,predicted)
  b=await connect(first,1)
  assert.deepEqual((await b.read(joined)).view.state,predicted)
  console.log('Protobuf v1, simultaneous thrust, disconnected seat replaced by bot and reclaimed')
  let seq=2
  while(predicted[7]===0&&seq<9){
    seq++
    a.send(seq,predicted[1],1)
    b.send(seq-1,predicted[1],0)
    predicted=step(predicted,1,0)
    const frame=await a.read(v=>v.state[1]===predicted[1])
    assert.equal(frame.view.bots,1)
    assert.deepEqual(frame.view.state,predicted)
  }
  assert.equal(predicted[7],1)
  assert.ok(predicted[6]<6)
  await wait(()=>sql('acknowledged[1],checkpoint is not null')===seq+'|t')
  const owner=sql('owner')
  assert.ok(owner)
  const standby=await start('standby')
  const closed=once(first.child,'exit')
  first.child.kill('SIGKILL')
  await closed
  await wait(()=>sql("owner is distinct from '"+owner+"'::uuid and lease_until>clock_timestamp()")==='t',25000)
  a=await connect(standby,0)
  b=await connect(standby,1)
  const restored=await a.read(joined)
  assert.equal(restored.ack,seq)
  assert.deepEqual(restored.view.state,predicted)
  a.send(seq,predicted[1],-1)
  const duplicate=await a.read((_,m)=>m.ack===seq)
  assert.equal(duplicate.view.ready,false)
  a.send(seq+1,predicted[1],1)
  b.send(seq,predicted[1],1)
  predicted=step(predicted,1,1)
  for(const c of [a,b])assert.deepEqual((await c.read(v=>v.state[1]===predicted[1])).view.state,predicted)
  console.log('Checkpoint, district crossing, process failover, duplicate rejection and JS prediction OK',predicted)
}finally{
  for(const ws of sockets)ws.close()
  for(const child of children)if(child.exitCode===null&&!child.signalCode){const done=once(child,'exit');child.kill();await done}
  await rm(dir,{recursive:true,force:true})
}
