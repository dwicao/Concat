#!/usr/bin/env bash
# Builds the standalone concat-mcp server for Android and packs it with
# the shared libraries it needs into one zip:
#
#   scripts/mcp-bundle.sh aarch64-linux-android out/Concat-0.2.16-mcp-android-arm64.zip
#
# Layout inside the zip:
#   bin/concat-mcp   the MCP server executable (mode as its only argument)
#   lib/*.so         the non-system libraries it needs (libc++_shared & co)
#   VERSION          the Concat version the bundle was built from
#
# The Android build links FFmpeg and ONNX Runtime statically (see
# ffmpeg-mobile.sh and android-libs.sh), so on arm64 the only runtime
# library beside the binary is usually libc++_shared.so from the NDK.
# Whatever the binary actually needs (its DT_NEEDED list) is copied from
# the library folders the phone build already laid out; a needed library
# that is in none of them fails the script and names itself, rather than
# shipping a bundle that cannot start.
#
# Local packaging without a build (e.g. a binary built for this machine):
#   MCP_SKIP_BUILD=1 MCP_BINARY=/path/to/concat-mcp \
#   MCP_LIB_DIRS=/extra/lib:/more/lib scripts/mcp-bundle.sh <target> out.zip
set -euo pipefail

target=${1:?target triple: aarch64-linux-android}
out=${2:?output zip path}
case $target in
  aarch64-linux-android) abi=arm64-v8a ;;
  *) echo "mcp-bundle.sh: $target is not bundled (arm64 phones only)" >&2; exit 2 ;;
esac

here=$(cd "$(dirname "$0")" && pwd)
workspace=$(cd "$here/.." && pwd)
version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$workspace/Cargo.toml" | head -1)

# Libraries Android itself provides; carrying copies of them would fight
# the OS at load time.
SYSTEM_LIBS=" libc.so libm.so libdl.so liblog.so libz.so libandroid.so libEGL.so libGLESv1_CM.so libGLESv2.so libGLESv3.so libvulkan.so libmediandk.so libaaudio.so libOpenSLES.so libjnigraphics.so "

# Where a needed library may live, in order. The NDK sysroot copy of
# libc++_shared is the fallback build-rust.sh uses for the APK.
lib_dirs=()
if [ -n "${MCP_LIB_DIRS:-}" ]; then
  IFS=: read -ra lib_dirs <<< "$MCP_LIB_DIRS"
fi

if [ "${MCP_SKIP_BUILD:-}" = "1" ]; then
  binary=${MCP_BINARY:?MCP_SKIP_BUILD=1 needs MCP_BINARY}
  [ -f "$binary" ] || { echo "no such binary: $binary" >&2; exit 1; }
else
  eval "$("$workspace/scripts/mobile-env.sh" "$target")"
  lib_dirs+=("$CONCAT_ANDROID_LIBS" "$FFMPEG_DIR/lib")
  ndk_lib=$(ls -d "$ANDROID_NDK_HOME"/toolchains/llvm/prebuilt/*/sysroot/usr/lib/"$target" 2>/dev/null | head -1 || true)
  [ -n "$ndk_lib" ] && lib_dirs+=("$ndk_lib")
  (cd "$workspace" && cargo ndk -t "$abi" --platform 26 build --release -p concat-mcp)
  binary=${CARGO_TARGET_DIR:-$workspace/target}/$target/release/concat-mcp
fi
# ort's copy-dylibs puts the runtime beside the binary when it is linked
# dynamically (x86_64's emulator build; harmless to look on arm64 too).
lib_dirs+=("$(dirname "$binary")")
[ "${CARGO_TARGET_DIR:-}" != "" ] && lib_dirs+=("$CARGO_TARGET_DIR/$target/release")

readelf=${MCP_READELF:-}
if [ -z "$readelf" ] && [ -n "${ANDROID_NDK_HOME:-}" ]; then
  readelf=$(find "$ANDROID_NDK_HOME/toolchains/llvm/prebuilt" -path '*/bin/llvm-readelf' | head -1 || true)
fi
[ -n "$readelf" ] || readelf=$(command -v llvm-readelf || command -v readelf || true)
[ -n "$readelf" ] || { echo "no readelf to list the binary's libraries" >&2; exit 1; }

needed=$("$readelf" -d "$binary" | sed -n 's/.*Shared library: \[\(.*\)\]/\1/p')
echo "concat-mcp needs: $(echo $needed)"

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir -p "$stage/bin" "$stage/lib"
cp "$binary" "$stage/bin/concat-mcp"

missing=""
for lib in $needed; do
  case "$SYSTEM_LIBS" in *" $lib "*) continue ;; esac
  found=""
  for dir in "${lib_dirs[@]}"; do
    if [ -f "$dir/$lib" ]; then found="$dir/$lib"; break; fi
  done
  if [ -n "$found" ]; then
    cp -L "$found" "$stage/lib/$lib"
  else
    missing="$missing $lib"
  fi
done
if [ -n "$missing" ]; then
  echo "mcp-bundle.sh: no library found for:$missing (searched: ${lib_dirs[*]})" >&2
  exit 1
fi

# Stripped, as the APK's library is kept free of debug sections: the
# bundle is a download, and its symbols would only make it larger.
stripper=""
if [ -n "${ANDROID_NDK_HOME:-}" ]; then
  stripper=$(find "$ANDROID_NDK_HOME/toolchains/llvm/prebuilt" -path '*/bin/llvm-strip' | head -1 || true)
fi
[ -n "$stripper" ] || stripper=$(command -v llvm-strip || command -v strip || true)
if [ -n "$stripper" ]; then
  "$stripper" "$stage/bin/concat-mcp" "$stage"/lib/*.so 2>/dev/null || true
fi

printf '%s\n' "$version" > "$stage/VERSION"
out_abs=$(python3 -c 'import os,sys; print(os.path.abspath(sys.argv[1]))' "$out")
mkdir -p "$(dirname "$out_abs")"
(cd "$stage" && python3 -m zipfile -c "$out_abs" bin lib VERSION)
ls -l "$out_abs" "$stage/bin" "$stage/lib"
cat "$stage/VERSION"
