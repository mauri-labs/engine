#!/bin/bash
# Exercise the four offline bundles directly. A signing identity and Steam
# client are not required for this local test.
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p dist
for v in js rust phaser phaser43; do
  bash desktop.sh "$v"
  app="dist/Tide-$v.app"
  codesign --verify --deep --strict "$app"
  cmp "dist/$v/index.html" "$app/Contents/Resources/index.html"
  "$app/Contents/MacOS/Tide-$v" --smoke >"dist/$v-mac.json"
done
bun - <<'JS'
import assert from 'node:assert/strict'
import {readFileSync,writeFileSync,statSync,readdirSync} from 'node:fs'
const results={}
for(const v of ['js','rust','phaser','phaser43']){
  const {variant,...result}=JSON.parse(readFileSync('dist/'+v+'-mac.json'))
  assert.equal(variant,v)
  assert(result.ok)
  if(v!=='js')assert.deepEqual(result,results.js.result)
  const root='dist/Tide-'+v+'.app'
  const bytes=readdirSync(root,{recursive:true}).reduce((total,name)=>{
    const entry=statSync(root+'/'+name)
    return total+(entry.isFile()?entry.size:0)
  },0)
  results[v]={bytes,result}
}
writeFileSync('dist/mac.json',JSON.stringify(results,null,2))
console.log('WKWebView parity OK')
JS
