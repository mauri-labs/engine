#!/bin/sh
set -eu
mkdir "$2"
cp -R ../unity/Packages ../unity/ProjectSettings "$2/"
mkdir -p "$2/Assets/Resources" "$2/Assets/Plugins/WebGL"
cp -R ../unity/Assets/Editor Grid.cs "$2/Assets/"
cp district.jslib "$2/Assets/Plugins/WebGL/"
bun -e "import * as data from './scene.mjs'; console.log(JSON.stringify(data))" > "$2/Assets/Resources/district.json"
"$1" -batchmode -quit -projectPath "$2" -buildTarget WebGL -executeMethod BuildGrid.Export -logFile -
