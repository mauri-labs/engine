import {posix} from "node:path";
import {createHash} from "node:crypto";
import {readFile} from "node:fs/promises";
import {composeScene} from "./compose.mjs";
import {scenePath} from "./scenes.mjs";
import {atomicWrite,exists,projectPath} from "./files.mjs";

const hash = bytes => createHash("sha256").update(bytes).digest("hex");

// A compilation cache stores flattened JSON only. GLB bytes are independent
// inputs to the asset cooker and clip validation still runs on cache hits.
export async function sceneCompiler(root) {
  const compiler = await Promise.all(["compose.mjs","probe-bake.mjs","radiance-hdr.mjs","uv-atlas.mjs","spatial.mjs","scenes.mjs","scene-cache.mjs","bun.lock"]
    .map(async name=>hash(await readFile(new URL(name,import.meta.url)))));
  const schemas=["components.schema.json","resources.schema.json"];
  const hashes=new Map();
  async function revision(name) {
    if (!hashes.has(name)) {
      const file=await projectPath(root,name);
      hashes.set(name,await exists(file) ? hash(await readFile(file)) : null);
    }
    return hashes.get(name);
  }
  async function fingerprint(paths) {
    return hash(JSON.stringify([compiler,paths,await Promise.all([...schemas,...paths].map(revision))]));
  }
  return async entry=>{
    const path=await projectPath(root,".engine-cache/scenes/"+hash(entry)+".json");
    if (await exists(path)) {
      let cached;
      try { cached=JSON.parse(await readFile(path,"utf8")); }
      catch (error) { if (!(error instanceof SyntaxError)) throw error; }
      const deps=cached?.dependencies;
      if (Array.isArray(deps) && deps.includes(entry) &&
          deps.every(name=>name===entry || scenePath(name) ||
            (typeof name==="string" && /^sources\/.+\.hdr$/.test(name) && posix.normalize(name)===name) || /^assets\/.+\.glb$/.test(name)) &&
          typeof cached.output==="string" && hash(cached.output)===cached.digest &&
          await fingerprint(deps)===cached.inputs) {
        return {entry,reused:true,dependencies:deps,scene:JSON.parse(cached.output)};
      }
    }
    await Promise.all(schemas.map(revision));
    const paths=new Map();
    const scene=await composeScene(root,entry,undefined,new Map(),paths);
    const dependencies=[...paths.keys()].sort();
    for (const [name,bytes] of paths) {
      if (await revision(name)!==hash(bytes)) throw Error("Scene changed during compilation: "+name);
    }
    const output=JSON.stringify(scene);
    const inputs=await fingerprint(dependencies);
    await atomicWrite(path,JSON.stringify({dependencies,inputs,output,digest:hash(output)}));
    return {entry,reused:false,dependencies,scene};
  };
}
