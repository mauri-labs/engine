#!/bin/sh
# Run from this directory with absolute paths to executable, release template and empty build directory.
set -eu
mkdir "$3"
mkdir "$3/dist"
cp ../godot/project.godot ../godot/main.tscn grid.gd "$3/"
sed 's/include_filter=""/include_filter="district.json"/' ../godot/export_presets.cfg > "$3/export_presets.cfg"
if [ "${DOOR:-0}" = 1 ]; then
  bun door.mjs "$3/door.bin"
  sed 's/district.json"/district.json,door.bin"/' "$3/export_presets.cfg" > "$3/preset"
  mv "$3/preset" "$3/export_presets.cfg"
fi
printf 'custom_template/release="%s"\n' "$2" >> "$3/export_presets.cfg"
bun -e "import * as data from './scene.mjs'; console.log(JSON.stringify(data))" > "$3/district.json"
"$1" --headless --path "$3" --export-release Web "$3/dist/index.html"
