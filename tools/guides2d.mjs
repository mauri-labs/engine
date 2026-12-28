#!/usr/bin/env bun
import {resolve} from 'node:path'
import {pathToFileURL} from 'node:url'
import {LIBRARY_MODULES} from './web-library.mjs'

/** Topic order for the practical guide. Each id must appear once. */
const TOPICS = Object.freeze([
  {
    title: 'Кадр, цикл и отрисовка',
    ids: [
      '2d/tap', '2d/commands', '2d/canvas', '2d/loop', '2d/frame',
      '2d/paint', '2d/gl-frame', '2d/gpu-frame', '2d/webgl2', '2d/webgpu',
    ],
  },
  {
    title: 'Ввод и камера',
    ids: ['2d/input', '2d/camera'],
  },
  {
    title: 'Сцены и режимы',
    ids: [
      '2d/scene', '2d/director', '2d/scene-state', '2d/scene-doc',
      '2d/instance', '2d/board',
    ],
  },
  {
    title: 'Ресурсы и потоковая подгрузка',
    ids: ['2d/resources', '2d/asset-cache', '2d/regions'],
  },
  {
    title: 'Мир, тайлы и навигация',
    ids: [
      '2d/tilemap', '2d/path', '2d/formation', '2d/navmesh',
      '2d/terrain', '2d/worldgen',
    ],
  },
  {
    title: 'Движение, контакты и физика',
    ids: ['2d/motion', '2d/contacts', '2d/character', '2d/rapier'],
  },
  {
    title: 'Анимация и скелет',
    ids: ['2d/animation-graph', '2d/rig', '2d/rig-limits'],
  },
  {
    title: 'Графика и эффекты',
    ids: [
      '2d/shapes', '2d/panels', '2d/surfaces', '2d/particles',
      '2d/particle-step', '2d/lights', '2d/normal-light',
      '2d/material', '2d/lit-pass',
    ],
  },
  {
    title: 'Звук',
    ids: ['2d/sound', '2d/mixer', '2d/acoustics'],
  },
  {
    title: 'Системы и расширения',
    ids: ['2d/systems', '2d/parallel-systems', '2d/extensions'],
  },
  {
    title: 'Фоновые вычисления',
    ids: ['2d/work-queue', '2d/wasm-field', '2d/compute', '2d/gpu-timer', '2d/gpu-clock'],
  },
  {
    title: 'Отладка и локализация',
    ids: ['2d/timeline', '2d/trace', '2d/locale'],
  },
])

/**
 * Human-authored purpose + one accurate call/snippet per LIBRARY_MODULES 2d/* entry.
 * Placeholders like `canvas` / `atlas` are assumed declared in the host.
 */
const GUIDES = Object.freeze({
  '2d/tap': {
    purpose: 'Первичный tap по пикселям буфера canvas; длинные drag игнорируются.',
    snippet: `import {createTap} from './2d/tap.mjs'
const tap = createTap(canvas, (x, y) => { /* клетка */ }, {deadZone: 8})
// tap.dispose()`,
  },
  '2d/commands': {
    purpose: 'Плотный буфер спрайтов: 9 float на спрайт (xywh, uv, opacity).',
    snippet: `import {createCommands} from './2d/commands.mjs'
const cmds = createCommands(256)
cmds.reset()
cmds.sprite(0, 0, 32, 32, 0, 0, 32, 32, 1)`,
  },
  '2d/canvas': {
    purpose: 'Canvas 2D backend: draw по буферу commands и dispose.',
    snippet: `import {createCanvas} from './2d/canvas.mjs'
const backend = createCanvas(canvas, atlas)
backend.draw(cmds)`,
  },
  '2d/loop': {
    purpose: 'Игровой цикл: event/invalidate или fixed step с интерполяцией.',
    snippet: `import {createLoop} from './2d/loop.mjs'
const loop = createLoop({
  mode: 'fixed', stepMs: 1000 / 60,
  update: (dt) => {}, draw: (alpha) => {},
})
loop.start()`,
  },
  '2d/frame': {
    purpose: 'Структурный кадр v1: спрайты, страницы атласа, фильтр и clip.',
    snippet: `import {createFrame} from './2d/frame.mjs'
const frame = createFrame(512)
frame.sprite(10, 20, 32, 32, {u: 0, v: 0, uw: 32, vh: 32, page: 0})`,
  },
  '2d/paint': {
    purpose: 'Отрисовка structural frame через Canvas 2D и страницы атласа.',
    snippet: `import {createPaint} from './2d/paint.mjs'
const paint = createPaint(canvas, [atlas])
paint.draw(frame)`,
  },
  '2d/gl-frame': {
    purpose: 'Тот же structural frame на WebGL2.',
    snippet: `import {createGLFrame} from './2d/gl-frame.mjs'
const glFrame = createGLFrame(canvas, [atlas])
glFrame.draw(frame)`,
  },
  '2d/gpu-frame': {
    purpose: 'Structural frame на WebGPU (async create, restore при потере устройства).',
    snippet: `import {createGPUFrame} from './2d/gpu-frame.mjs'
const gpuFrame = await createGPUFrame(canvas, [atlas])
gpuFrame.draw(frame)`,
  },
  '2d/webgl2': {
    purpose: 'Тонкий WebGL2 backend под буфер createCommands.',
    snippet: `import {createWebGL2} from './2d/webgl2.mjs'
const gl = createWebGL2(canvas, atlas)
gl.draw(cmds)`,
  },
  '2d/webgpu': {
    purpose: 'Тонкий WebGPU backend под буфер createCommands.',
    snippet: `import {createWebGPU} from './2d/webgpu.mjs'
const gpu = await createWebGPU(canvas, atlas)
gpu.draw(cmds)`,
  },
  '2d/input': {
    purpose: 'Viewport, действия, указатели и фокус в одной обвязке.',
    snippet: `import {createViewport, createInput} from './2d/input.mjs'
const viewport = createViewport({width: 320, height: 180})
const input = createInput(canvas, {
  viewport,
  bindings: {jump: {keyboard: ['Space'], gamepad: [0]}},
})
input.actions.poll(navigator.getGamepads?.())`,
  },
  '2d/camera': {
    purpose: 'Камера мира: pan/zoom, HUD, проекция клеток, hit-тест.',
    snippet: `import {createCamera} from './2d/camera.mjs'
const cam = createCamera({width: 320, height: 180, zoom: 1})
cam.setPosition(64, 48)
const world = cam.cssToWorld(clientX, clientY)`,
  },
  '2d/scene': {
    purpose: 'Дерево узлов, слои world/hud/modal, таймеры и hit.',
    snippet: `import {createScene} from './2d/scene.mjs'
const scene = createScene()
const node = scene.group({x: 16, y: 24, layer: 'world'})
scene.tick(performance.now())`,
  },
  '2d/director': {
    purpose: 'Стек сцен с async load, abort и pause оверлеев.',
    snippet: `import {createDirector} from './2d/director.mjs'
const director = createDirector({
  load: async (id, signal) => ({dispose() {}, pause() {}, resume() {}}),
})
await director.replace('menu')`,
  },
  '2d/scene-state': {
    purpose: 'Снимок и восстановление дерева сцены с опциональными codecs.',
    snippet: `import {captureScene, restoreScene} from './2d/scene-state.mjs'
const snap = captureScene(scene)
const again = restoreScene(snap, () => freshScene)`,
  },
  '2d/scene-doc': {
    purpose: 'Раскрытие prefab-документа сцены в плоский список узлов.',
    snippet: `import {expandScene} from './2d/scene-doc.mjs'
const nodes = expandScene({version: 1, nodes: [{id: 'hero', x: 0, y: 0}]})`,
  },
  '2d/instance': {
    purpose: 'Инстансы по path/тегам поверх scene.group с фабриками компонентов.',
    snippet: `import {createInstance} from './2d/instance.mjs'
const inst = createInstance(scene, [{path: 'hero', x: 8, y: 8}], {
  sprite: (node, opts) => {},
})
inst.find('hero')`,
  },
  '2d/board': {
    purpose: 'Детерминированная клеточная доска: apply хода и compose в commands.',
    snippet: `import {createBoard} from './2d/board.mjs'
const board = createBoard(1)
board.apply({type: 'select', index: 0})
board.compose(cmds, {x: 0, y: 0, cell: 32})`,
  },
  '2d/resources': {
    purpose: 'Кеш ресурсов со scope retain/release и лимитом байт.',
    snippet: `import {createAssetCache} from './2d/resources.mjs'
const cache = createAssetCache({
  load: async (key, signal) => fetch(key, {signal}).then((r) => r.blob()),
  bytes: (_k, v) => v.size,
})
const scope = cache.scope()
await scope.load('atlas.png')`,
  },
  '2d/asset-cache': {
    purpose: 'Кеш с revision, preload commit/rollback и handle.release.',
    snippet: `import {createAssetCache} from './2d/asset-cache.mjs'
const cache = createAssetCache({
  load: async (key, signal, revision) => fetch(key, {signal}).then((r) => r.arrayBuffer()),
})
const handle = await cache.retain('tile.png')
handle.release()`,
  },
  '2d/regions': {
    purpose: 'Окно чанков вокруг фокуса: load/release по координатам сетки.',
    snippet: `import {createRegions} from './2d/regions.mjs'
const regions = createRegions({
  load: (x, y, signal) => ({cx: x, cy: y}),
  limit: 16,
})
await regions.focus(2, 3, 1)`,
  },
  '2d/tilemap': {
    purpose: 'Слои тайлов, объекты, анимации; ортогональ/изометрия.',
    snippet: `import {createTilemap} from './2d/tilemap.mjs'
const map = createTilemap({
  width: 8, height: 8, tileWidth: 32, tileHeight: 32,
  layers: [{name: 'ground', type: 'tile', data: new Uint16Array(64)}],
})`,
  },
  '2d/path': {
    purpose: 'Сеточная навигация: path, field, range, los по стоимости клеток.',
    snippet: `import {createGrid} from './2d/path.mjs'
const grid = createGrid(8, 8)
const costs = new Uint8Array(64).fill(1)
const route = grid.path(0, 63, costs)`,
  },
  '2d/formation': {
    purpose: 'Пакетный план путей для нескольких агентов с revision и отменой.',
    snippet: `import {createFormation} from './2d/formation.mjs'
const form = createFormation(8, 8)
const plan = form.plan([{from: 0, to: 63}], new Uint8Array(64).fill(1))`,
  },
  '2d/navmesh': {
    purpose: 'Полигональные регионы и связи: route, locate, setEnabled.',
    snippet: `import {createNavMesh} from './2d/navmesh.mjs'
const nav = createNavMesh(
  [{id: 'a', points: [[0, 0], [10, 0], [10, 10], [0, 10]]}],
  [],
)
nav.route([1, 1], [9, 9])`,
  },
  '2d/terrain': {
    purpose: 'Редактируемая сетка id/mask с dirty-чанками; опционально hex.',
    snippet: `import {createTerrain} from './2d/terrain.mjs'
const terrain = createTerrain(16, 16, new Uint8Array(256), {chunkSize: 8})
terrain.set(3, 4, 2)`,
  },
  '2d/worldgen': {
    purpose: 'Процедурные высоты/стоимость/тайлы и чанки по seed.',
    snippet: `import {createWorldgen} from './2d/worldgen.mjs'
const gen = createWorldgen({seed: 7, size: 32})
const chunk = gen.chunk(0, 0)`,
  },
  '2d/motion': {
    purpose: 'Треки tween/clip/seq/par и player.advance по хост-часам.',
    snippet: `import {createPlayer, tween, easeInOutQuad} from './2d/motion.mjs'
const player = createPlayer(tween(300, (e) => { opacity = e }, easeInOutQuad))
player.advance(performance.now())`,
  },
  '2d/contacts': {
    purpose: 'AABB/круг, слои, ray/sweep и пространственный индекс.',
    snippet: `import {createContacts} from './2d/contacts.mjs'
const contacts = createContacts()
contacts.set({id: 'box', x: 0, y: 0, w: 16, h: 16})
contacts.overlaps('box')`,
  },
  '2d/character': {
    purpose: 'Контроллер AABB по поверхностям: склоны, oneWay, dropThrough.',
    snippet: `import {createCharacter} from './2d/character.mjs'
const body = createCharacter({x: 0, y: 0, width: 12, height: 24})
const hit = body.move(2, 4, [{id: 'floor', x: 0, y: 40, w: 200, h: 8}])`,
  },
  '2d/rapier': {
    purpose: 'Обёртка Rapier WASM: тела, step, contacts, joints.',
    snippet: `import {createPhysics} from './2d/rapier.mjs'
const world = await createPhysics(wasmBytes, {gravity: 9.81})
const id = world.add({kind: 'dynamic', x: 0, y: 0, width: 1, height: 1})
world.step(1 / 60)`,
  },
  '2d/animation-graph': {
    purpose: 'Клипы позы и переходы: advance с событиями.',
    snippet: `import {createAnimationGraph} from './2d/animation-graph.mjs'
const graph = createAnimationGraph({
  idle: {duration: 1000, keys: [{time: 0, values: {frame: 0}}]},
}, 'idle')
graph.advance(16.67)`,
  },
  '2d/rig': {
    purpose: '2D кости: joint, IK solve, skin вершин.',
    snippet: `import {createRig} from './2d/rig.mjs'
const rig = createRig([
  {id: 'root', x: 0, y: 0, angle: 0, length: 0},
  {id: 'arm', parent: 'root', x: 16, y: 0, angle: 0, length: 16},
])
rig.solve('root', 'arm', 24, 8)`,
  },
  '2d/rig-limits': {
    purpose: 'Ограничение углов позы и CPU-skin draw на canvas.',
    snippet: `import {constrainPose} from './2d/rig-limits.mjs'
const pose = constrainPose({arm: {angle: 2}}, {arm: [-0.5, 0.5]})`,
  },
  '2d/shapes': {
    purpose: 'Векторные примитивы и стабильный orderSprites.',
    snippet: `import {createShapes} from './2d/shapes.mjs'
const shapes = createShapes(canvas)
shapes.circle(20, 20, 12, {fill: '#345'})`,
  },
  '2d/panels': {
    purpose: 'Nine-slice в frame.sprite и перенос/отрисовка текста в box.',
    snippet: `import {drawText} from './2d/panels.mjs'
drawText(ctx, 'Старт', {x: 8, y: 8, w: 120, h: 40}, {align: 'center', valign: 'middle'})`,
  },
  '2d/surfaces': {
    purpose: 'Offscreen surface: pass эффектов и present в целевой ctx.',
    snippet: `import {createSurface} from './2d/surfaces.mjs'
const surface = createSurface({width: 128, height: 128})
surface.pass((c) => { c.fillRect(0, 0, 128, 128) })
surface.present(ctx)`,
  },
  '2d/particles': {
    purpose: 'CPU-пул частиц фиксированной ёмкости с gravity и draw в frame.',
    snippet: `import {createParticles} from './2d/particles.mjs'
const fx = createParticles(64, {gravityY: 40})
fx.emit({x: 16, y: 16, vx: 10, vy: -20, life: 0.4, size: 2})
fx.update(1 / 60)
fx.draw(frame)`,
  },
  '2d/particle-step': {
    purpose: 'Эталонный CPU-шаг [x,y,vx,vy] как WGSL fract-интеграция.',
    snippet: `import {stepParticles} from './2d/particle-step.mjs'
const data = new Float32Array([0.1, 0.2, 0.5, -0.25])
stepParticles(data, 1 / 60)`,
  },
  '2d/lights': {
    purpose: '2D visibility polygon и canvas-освещение по сегментам.',
    snippet: `import {createLights, visibility} from './2d/lights.mjs'
const poly = visibility(40, 40, 80, [[0, 0, 100, 0]])
const lights = createLights(canvas)
lights.draw(ctx, {
  lights: [{x: 40, y: 40, radius: 80}],
  segments: [[0, 0, 100, 0]],
})`,
  },
  '2d/normal-light': {
    purpose: 'CPU нормали из heightfield и точечный normal-light по RGBA.',
    snippet: `import {heightfieldToNormals, normalLight} from './2d/normal-light.mjs'
const normals = heightfieldToNormals(heights, w, h)
normalLight(color, normals, w, h, {x: 16, y: 16, radius: 32})`,
  },
  '2d/material': {
    purpose: 'WebGL2 material pass и framebuffer под пользовательский fragment.',
    snippet: `import {createMaterialPass} from './2d/material.mjs'
const pass = createMaterialPass(gl, fragmentSource)
pass.draw({input: texture, width: 128, height: 128})`,
  },
  '2d/lit-pass': {
    purpose: 'Упаковка lights и lit-pass для WebGPU/WebGL2.',
    snippet: `import {packLights, createLitPass} from './2d/lit-pass.mjs'
const packed = packLights({
  ambient: [0.1, 0.1, 0.1],
  lights: [{x: 0.5, y: 0.5, radius: 0.4, power: 1}],
})
const lit = await createLitPass(device, 'bgra8unorm')`,
  },
  '2d/sound': {
    purpose: 'WebAudio без автоплея: группы, mute, pause reasons, play/tone.',
    snippet: `import {createSound} from './2d/sound.mjs'
const sound = createSound({groups: {sfx: 1}, voiceLimit: 16})
await sound.unlock()
sound.tone(440, 120, {group: 'sfx'})`,
  },
  '2d/mixer': {
    purpose: 'Шины, фильтр/компрессор и голоса на готовом AudioContext.',
    snippet: `import {createMixer} from './2d/mixer.mjs'
const mixer = createMixer(audioContext)
mixer.bus('sfx')
mixer.play('sfx', audioBuffer)`,
  },
  '2d/acoustics': {
    purpose: 'Пространственный wet/dry send по зонам на host AudioContext.',
    snippet: `import {createAcoustics} from './2d/acoustics.mjs'
const fx = createAcoustics(audioContext, {zones: [{x: 0, y: 0, radius: 64, wet: 0.4}]})
source.connect(fx.input)
fx.listener(10, 4)`,
  },
  '2d/systems': {
    purpose: 'Фазовый schedule систем с after-зависимостями.',
    snippet: `import {createSchedule} from './2d/systems.mjs'
const schedule = createSchedule([
  {id: 'move', phase: 'simulation', run: (ctx, dt) => {}},
])
schedule.step(world, 1 / 60)`,
  },
  '2d/parallel-systems': {
    purpose: 'Параллельный schedule с лимитом и step по фазам.',
    snippet: `import {createParallelSchedule} from './2d/parallel-systems.mjs'
const parallel = createParallelSchedule([
  {id: 'ai', phase: 'simulation', run: async (ctx, dt, signal) => {}},
], {limit: 4})
await parallel.step(world, 1 / 60)`,
  },
  '2d/extensions': {
    purpose: 'Реестр плагинов: requires, topo install, rollback dispose.',
    snippet: `import {createExtensions} from './2d/extensions.mjs'
const ext = createExtensions(1)
ext.install([{id: 'hud', api: 1, setup: (host) => () => {}}], game)`,
  },
  '2d/work-queue': {
    purpose: 'Очередь worker-задач с revision invalidation и transfer.',
    snippet: `import {createWorkQueue} from './2d/work-queue.mjs'
const queue = createWorkQueue(worker, {limit: 2})
const out = await queue.submit(revision, buffer)`,
  },
  '2d/wasm-field': {
    purpose: 'Мост к WASM field: bind exports или instantiate из bytes.',
    snippet: `import {createWasmField} from './2d/wasm-field.mjs'
const field = await createWasmField(wasmBytes)
const costs = new Uint8Array(64).fill(1)
field.field(8, 8, 0, costs)`,
  },
  '2d/compute': {
    purpose: 'GPU-частицы WebGPU: step/read с восстановлением устройства.',
    snippet: `import {createParticlesGPU} from './2d/compute.mjs'
const gpu = await createParticlesGPU(canvas, new Float32Array(4 * 64))
gpu.step(1 / 60)
const snapshot = await gpu.read()`,
  },
  '2d/gpu-clock': {
    purpose: 'Аппаратное время прохода WebGPU. При недоступном timestamp-query чтение вернёт null.',
    snippet: `import {createGpuClock} from './2d/gpu-clock.mjs'
const clock = createGpuClock(device)
const pass = encoder.beginRenderPass({...descriptor, timestampWrites: clock.begin()})
pass.end()
clock.resolve(encoder)
device.queue.submit([encoder.finish()])
const milliseconds = await clock.read()
clock.dispose()`,
  },
  '2d/gpu-timer': {
    purpose: 'Замеры GPU time через EXT_disjoint_timer_query_webgl2.',
    snippet: `import {createGpuTimer} from './2d/gpu-timer.mjs'
const timer = createGpuTimer(gl)
timer.begin('sprites')
// …draw…
timer.end()
const samples = timer.poll()`,
  },
  '2d/timeline': {
    purpose: 'Трассировка complete/instant/counter событий по tick.',
    snippet: `import {createTimeline} from './2d/timeline.mjs'
const tl = createTimeline()
const leave = tl.enter('cpu', 'turn', tick)
leave()
tl.mark('cpu', 'tap', tick, {x: 1, y: 2})`,
  },
  '2d/trace': {
    purpose: 'Журнал хешей тиков и firstDivergence двух серий.',
    snippet: `import {createTrace, firstDivergence} from './2d/trace.mjs'
const trace = createTrace()
trace.begin(tick)
trace.measure('sim', () => {})
trace.end(hash)
const gap = firstDivergence(expected, actual)`,
  },
  '2d/locale': {
    purpose: 'Каталог строк с fallback локали, plural и {name} подстановкой.',
    snippet: `import {createLocale} from './2d/locale.mjs'
const i18n = createLocale({
  ru: {hi: 'Привет, {name}'},
  en: {hi: 'Hello, {name}'},
}, 'ru', 'en')
i18n.t('hi', {name: 'капитан'})`,
  },
})

function moduleIds() {
  return LIBRARY_MODULES.filter((name) => name.startsWith('2d/'))
}

function assertCoverage(ids) {
  const topics = new Set()
  for (const topic of TOPICS) {
    for (const id of topic.ids) {
      if (topics.has(id)) throw Error('Duplicate topic entry ' + id)
      topics.add(id)
    }
  }
  for (const id of ids) {
    if (!GUIDES[id]) throw Error('Missing guide for ' + id)
    if (!topics.has(id)) throw Error('Missing topic for ' + id)
  }
  for (const id of topics) {
    if (!ids.includes(id)) throw Error('Topic references unknown module ' + id)
  }
  for (const id of Object.keys(GUIDES)) {
    if (!ids.includes(id)) throw Error('Guide for unknown module ' + id)
  }
}

function renderModule(id) {
  const guide = GUIDES[id]
  return [
    `### \`${id}\``,
    '',
    guide.purpose,
    '',
    '```js',
    guide.snippet,
    '```',
    '',
  ]
}

/** Compact Russian practical Markdown for all LIBRARY_MODULES 2d/* entries. */
export function guides2d() {
  const ids = moduleIds()
  assertCoverage(ids)
  const out = [
    '# Практический гид по модулям `web/2d`',
    '',
    'Автономные браузерные модули из `LIBRARY_MODULES` (`tools/web-library.mjs`), фильтр `2d/`.',
    'В примерах объекты вроде `canvas` и `atlas` считаются объявленными хостом.',
    '',
  ]
  for (const topic of TOPICS) {
    out.push(`## ${topic.title}`, '')
    for (const id of topic.ids) out.push(...renderModule(id))
  }
  return out.join('\n').replace(/\n+$/, '\n')
}

async function main(argv) {
  if (argv.length) throw Error('Usage: bun tools/guides2d.mjs')
  process.stdout.write(guides2d())
}

if (process.argv[1] && pathToFileURL(resolve(process.argv[1])).href === import.meta.url) {
  main(process.argv.slice(2)).catch((error) => {
    process.stderr.write(String(error?.stack || error) + '\n')
    process.exitCode = 1
  })
}
