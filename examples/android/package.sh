#!/usr/bin/env bash
# Build a locally signed debug APK for an arm64-v8a libplayer.so.
set -euo pipefail
umask 077
unset CDPATH

fail() {
  echo "package.sh: $*" >&2
  exit 1
}

dg_auto_publish() {
  local value="${DG_AUTO_PUBLISH:-}"
  local lower="${dg_auto_publish:-0}"
  [[ "$value" == 0 && "$lower" == 0 ]] || fail "DG_AUTO_PUBLISH must be 0 for local debug packaging"
  export DG_AUTO_PUBLISH=0
}
dg_auto_publish

if [[ $# -ne 3 ]]; then
  echo "Usage: bash package.sh NEW_OUTPUT_DIR PATH_TO_libplayer.so APP_ID" >&2
  exit 2
fi

out=$1
lib=$2
app_id=$3

[[ -n "$out" ]] || fail "NEW_OUTPUT_DIR is empty"
[[ ! -e "$out" && ! -L "$out" ]] || fail "output directory already exists: $out"
[[ -f "$lib" && -r "$lib" ]] || fail "native library not found: $lib"
[[ "$app_id" =~ ^[A-Za-z][A-Za-z0-9_]*(\.[A-Za-z][A-Za-z0-9_]*)+$ ]] || fail "invalid APP_ID: $app_id"

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
manifest="$here/AndroidManifest.xml"
activity="$here/GameActivity.java"
[[ -f "$manifest" ]] || fail "missing $manifest"
[[ -f "$activity" ]] || fail "missing $activity"

[[ -n "${ANDROID_HOME:-}" ]] || fail "ANDROID_HOME is not set"
[[ -n "${JAVA_HOME:-}" ]] || fail "JAVA_HOME is not set"
[[ -d "$ANDROID_HOME" ]] || fail "ANDROID_HOME not found: $ANDROID_HOME"
[[ -d "$JAVA_HOME" ]] || fail "JAVA_HOME not found: $JAVA_HOME"
ANDROID_HOME=$(cd "$ANDROID_HOME" && pwd -P)
JAVA_HOME=$(cd "$JAVA_HOME" && pwd -P)
export ANDROID_HOME JAVA_HOME
export PATH="$JAVA_HOME/bin:$PATH"

tools="$ANDROID_HOME/build-tools/34.0.0"
android_jar="$ANDROID_HOME/platforms/android-34/android.jar"
[[ -f "$android_jar" ]] || fail "missing $android_jar"
for tool in aapt2 d8 zipalign apksigner; do
  [[ -x "$tools/$tool" ]] || fail "missing $tools/$tool"
done
for tool in javac keytool java; do
  [[ -x "$JAVA_HOME/bin/$tool" ]] || fail "missing $JAVA_HOME/bin/$tool"
done
command -v zip >/dev/null 2>&1 || fail "zip is not available"

lib="$(cd "$(dirname "$lib")" && pwd -P)/$(basename "$lib")"

work=""
created=""
done_ok=0
cleanup() {
  if [[ -n "$work" ]]; then
    rm -rf "$work"
  fi
  if [[ -n "$created" && $done_ok -eq 0 ]]; then
    rm -rf "$created"
  fi
}
trap cleanup EXIT

mkdir "$out"
created=$(cd "$out" && pwd -P)
out=$created

tmp_root=${TMPDIR:-/tmp}
work=$(mktemp -d "${tmp_root%/}/mauri-apk.XXXXXX")
work=$(cd "$work" && pwd -P)

classes="$work/classes"
stage="$work/apk"
keys="$work/keys"
mkdir -p "$classes" "$stage/lib/arm64-v8a" "$keys"

unsigned="$work/unsigned.apk"
aligned="$work/aligned.apk"
signed="$work/signed.apk"

"$tools/aapt2" link \
  -o "$unsigned" \
  -I "$android_jar" \
  --manifest "$manifest" \
  --min-sdk-version 29 \
  --target-sdk-version 34 \
  --debug-mode \
  --rename-manifest-package "$app_id"

"$JAVA_HOME/bin/javac" \
  --release 11 \
  -encoding UTF-8 \
  -classpath "$android_jar" \
  -d "$classes" \
  "$activity"

class_files=()
while IFS= read -r -d '' file; do
  class_files+=("$file")
done < <(find "$classes" -type f -name '*.class' -print0)
[[ ${#class_files[@]} -gt 0 ]] || fail "javac produced no classes"
[[ -f "$classes/org/mauri/engine/GameActivity.class" ]] || fail "GameActivity.java must define org.mauri.engine.GameActivity"

"$tools/d8" \
  --debug \
  --min-api 29 \
  --lib "$android_jar" \
  --output "$stage" \
  "${class_files[@]}"
[[ -f "$stage/classes.dex" ]] || fail "d8 produced no classes.dex"

cp "$lib" "$stage/lib/arm64-v8a/libplayer.so"

(
  cd "$stage"
  zip -q -X -r "$unsigned" classes*.dex lib/arm64-v8a/libplayer.so
)

"$tools/zipalign" -f -p 4 "$unsigned" "$aligned"

keystore="$keys/debug.keystore"
alias_name=androiddebugkey
password=android
"$JAVA_HOME/bin/keytool" -genkeypair \
  -keystore "$keystore" \
  -storetype PKCS12 \
  -storepass "$password" \
  -keypass "$password" \
  -alias "$alias_name" \
  -keyalg RSA \
  -keysize 2048 \
  -validity 10000 \
  -dname "CN=Android Debug,O=Android,C=US"

"$tools/apksigner" sign \
  --ks "$keystore" \
  --ks-key-alias "$alias_name" \
  --ks-pass "pass:$password" \
  --key-pass "pass:$password" \
  --v4-signing-enabled false \
  --out "$signed" \
  "$aligned"

cp "$signed" "$out/app.apk"
"$tools/zipalign" -c -p 4 "$out/app.apk"
"$tools/apksigner" verify "$out/app.apk"
done_ok=1
echo "$out/app.apk"
