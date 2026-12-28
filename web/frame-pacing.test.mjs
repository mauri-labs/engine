import test from "node:test";
import assert from "node:assert/strict";
import { createFramePacer } from "./frame-pacing.mjs";

test("fractional deadlines maintain active and ambient rates on common displays", () => {
  for (const hz of [60, 90, 120, 144]) {
    for (const [options, fps] of [[{moving:true},60],[{loading:true},60],[{},30],[{tier:1},24],[{tier:0},20]]) {
      const p = createFramePacer();
      let count = 0;
      for (let i = 0; i < hz * 10; i++)
        if (p.due(Math.round(i * 1000 / hz), options)) count++;
      assert.equal(count, fps * 10, JSON.stringify({hz,options}));
      assert.equal(p.targetFps, fps);
      assert.equal(p.paced, fps < 60);
    }
  }
});

test("static scenes invalidate once, input and peers resume immediately, hidden suspends", () => {
  const page = new EventTarget(), events = new EventTarget();
  const p = createFramePacer({page, events, holdMs:100});
  const due = now => p.due(now, {animated:false});
  assert(due(0));
  assert(!due(1000));
  p.invalidate();
  assert(due(1001));
  events.dispatchEvent(new Event("pointermove"));
  assert(!due(1002));
  events.dispatchEvent(new Event("keydown"));
  assert(due(1003));
  assert.equal(p.mode,"active");
  assert(due(1020));
  assert(!due(1200));
  p.wake();
  assert(due(1201));
  page.hidden = true;
  page.dispatchEvent(new Event("visibilitychange"));
  assert(!due(1300));
  assert.equal(p.mode,"hidden");
  page.hidden = false;
  page.dispatchEvent(new Event("visibilitychange"));
  assert(due(1400));
  assert(!due(1401));
  p.dispose();
  assert(!p.due(2000));
});

test("input bypasses idle deadline and missed frames never cause catch-up bursts", () => {
  const events = new EventTarget();
  const p = createFramePacer({events});
  assert(p.due(0));
  assert(!p.due(8));
  events.dispatchEvent(new Event("wheel"));
  assert(p.due(16));
  assert(p.due(8000));
  assert(!p.due(8001));
  assert(p.due(8033));
});

test('submit a visible scene immediately and defer upgrades past a paint opportunity', async () => {
  const {presentFirstFrame} = await import('./frame-pacing.mjs')
  const scheduled = [], trace = [], page = new EventTarget()
  page.hidden = false
  const stop = presentFirstFrame(() => { trace.push('draw'); return true }, () => trace.push('upgrade'),
    {page, raf: f => scheduled.push(f)})
  assert.deepEqual(trace, ['draw'])
  scheduled.shift()()
  assert.deepEqual(trace, ['draw'])
  scheduled.shift()()
  assert.deepEqual(trace, ['draw', 'upgrade'])
  stop()
  page.dispatchEvent(new Event('visibilitychange'))
  assert.equal(scheduled.length, 0)
})

test('hidden launch waits for visibility, revocation cancels presentation', async () => {
  const {presentFirstFrame} = await import('./frame-pacing.mjs')
  const page = new EventTarget(), scheduled = []
  page.hidden = true
  const start = draw => presentFirstFrame(draw, assert.fail,{page,raf: f => scheduled.push(f)})
  start(assert.fail)()
  let count=0
  start(()=>{count++; return false})
  page.dispatchEvent(new Event('visibilitychange'))
  assert.equal(count,0)
  assert.equal(scheduled.length,0)
  page.hidden=false
  page.dispatchEvent(new Event('visibilitychange'))
  page.dispatchEvent(new Event('visibilitychange'))
  assert.equal(count,1)
  assert.equal(scheduled.length,0)
  const stop=start(()=>true)
  stop()
  scheduled.shift()()
  assert.equal(scheduled.length,0)
})
