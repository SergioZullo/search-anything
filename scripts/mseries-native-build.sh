#!/bin/bash
# A second copy of the patched llama.cpp, built with GGML_NATIVE=ON, into .dev/mseries/llama-native only, to compare with
# the real Vendor/llama (GGML_NATIVE=OFF, scripts/build-llama.sh). Reads Vendor/llama.cpp; changes nothing in Vendor/.
# The probe is then built against it with: LLAMA_DIR=.dev/mseries/llama-native CARGO_TARGET_DIR=.dev/mseries/target-native
#   scripts/mseries-native-build.sh
set -euo pipefail
cd "$(dirname "$0")/.."
export DEVELOPER_DIR=${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}
CMAKE=${CMAKE:-$(command -v cmake || echo "$HOME/.cache/uv/archive-v0/RYgNe2zioXcLrH7xuWpiM/cmake/data/bin/cmake")}
NINJA_DIR=${NINJA_DIR:-$HOME/Library/Android/sdk/cmake/3.22.1/bin}
export PATH="$NINJA_DIR:$PATH"
SRC=Vendor/llama.cpp; B=.dev/mseries/llama-native-build; OUT=.dev/mseries/llama-native
"$CMAKE" -S "$SRC" -B "$B" -G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_OSX_DEPLOYMENT_TARGET=14.0 \
  -DBUILD_SHARED_LIBS=OFF -DGGML_METAL=ON -DGGML_METAL_EMBED_LIBRARY=ON -DGGML_NATIVE=ON -DLLAMA_BUILD_MTMD=ON \
  -DLLAMA_BUILD_COMMON=OFF -DLLAMA_BUILD_TOOLS=OFF -DLLAMA_BUILD_SERVER=OFF -DLLAMA_BUILD_EXAMPLES=OFF \
  -DLLAMA_BUILD_TESTS=OFF -DLLAMA_BUILD_APP=OFF -DLLAMA_BUILD_UI=OFF -DLLAMA_OPENSSL=OFF > "$B.configure.log" 2>&1
"$CMAKE" --build "$B" --config Release -j 2 --target llama mtmd > "$B.build.log" 2>&1
mkdir -p "$OUT/lib" "$OUT/include"
xcrun libtool -static -no_warning_for_no_symbols -o "$OUT/lib/libllamacpp.a" \
  $B/src/libllama.a $B/tools/mtmd/libmtmd.a $B/ggml/src/libggml.a $B/ggml/src/libggml-base.a \
  $B/ggml/src/libggml-cpu.a $B/ggml/src/ggml-metal/libggml-metal.a $B/ggml/src/ggml-blas/libggml-blas.a \
  $B/vendor/hash/libvendor-hash.a
cp Vendor/llama/include/* "$OUT/include/"
echo "built $OUT"
