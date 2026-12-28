// Build the shared renderer and install the browser adapter in a game's web export.
import {copyFile, cp, mkdir} from 'node:fs/promises';
import {delimiter, join, resolve} from 'node:path';
import {fileURLToPath} from 'node:url';
import {homedir} from 'node:os';
import {run} from '../tools/files.mjs';
import {compactViewer} from './compact-wasm.mjs';
const sdk = fileURLToPath(new URL('../', import.meta.url));
const out = process.argv[2];
if(!out) throw Error('Pass an output directory');
const destination = resolve(out);
const env = {...process.env, PATH:[join(homedir(),'.cargo','bin'),process.env.PATH].join(delimiter)};
const cargo = env.CARGO || 'cargo';
const cwd = sdk;
const profile = env.ENGINE_VIEWER_PROFILE ?? 'web-viewer';
if (!['release','web-viewer'].includes(profile)) throw Error('ENGINE_VIEWER_PROFILE must be release or web-viewer');
await mkdir(destination,{recursive:true});
await run(cargo,['+stable','build','--locked','--profile',profile,'--target','wasm32-unknown-unknown','-p','engine-viewer','--lib','--no-default-features'],{cwd,env});
const metadata = JSON.parse(await run(cargo,['+stable','metadata','--no-deps','--format-version','1'],{cwd,env,quiet:true}));
const wasm = join(metadata.target_directory,'wasm32-unknown-unknown',profile,'game_viewer.wasm');
await run(env.WASM_BINDGEN || 'wasm-bindgen',['--target','web','--out-dir',destination,'--out-name','game_viewer',wasm],{cwd,env});
if(env.ENGINE_COMPACT_WASM==='1')console.error('Viewer WASM',await compactViewer(join(destination,'game_viewer_bg.wasm'),env));
for(const file of ['resource-stream.mjs','resource-stream.d.mts','outfit-plan.mjs','outfit-plan.d.mts','appearance-pool.mjs','appearance-pool.d.mts','district-cache.mjs','adaptive-profile.mjs','diagnostics.js','player.js','player-ui.js','player-audio.mjs','spatial-audio.mjs','ui-layout.mjs','save-slots.js','input-bindings.mjs']) await copyFile(join(sdk,'web',file),join(destination,file));
if(env.MAURI_GEOMETRY==='1')await (await import('../tools/build-geometry.mjs')).buildGeometry(destination);
if(env.MAURI_INDEXEDDB==='1')await copyFile(join(sdk,'web','indexeddb-slots.mjs'),join(destination,'indexeddb-slots.mjs'));
await mkdir(join(destination,'2d'),{recursive:true});
await copyFile(join(sdk,'web','2d','mixer.mjs'),join(destination,'2d','mixer.mjs'));

const codec = join(sdk, 'tools/node_modules/@msgpack/msgpack');
await cp(join(codec, 'dist.esm'), join(destination, 'msgpack'), {
  recursive: true, filter: path => !path.endsWith('.ts') && !path.endsWith('.map'),
});
await copyFile(join(codec, 'LICENSE'), join(destination, 'msgpack/LICENSE'));
