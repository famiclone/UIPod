#!/usr/bin/env bash
# Build UIPod as an SDL application for the TrimUI Brick / NextUI (tg5040).
# Cross-compiles inside the UIPod toolchain image. Output lands in build-uipod/.
#
#   ./build.sh            # incremental build
#   ./build.sh clean      # wipe build dir and reconfigure from scratch
set -euo pipefail
export PATH="/opt/homebrew/bin:/usr/local/bin:$PATH"

ROOT="$(cd "$(dirname "$0")" && pwd)"
IMG="uipod-toolchain:latest"
BASE="ghcr.io/loveretro/tg5040-toolchain:latest"
BUILD_DIR="build-uipod"
TARGET_ID=210          # retro-handheld (TrimUI Brick SDL app), see tools/configure
JOBS="$(nproc 2>/dev/null || sysctl -n hw.ncpu || echo 4)"
UIPOD_VERSION="${UIPOD_VERSION:-$(tr -d '[:space:]' < "$ROOT/VERSION" 2>/dev/null || echo "v0.1.0")}"

# Build the derived toolchain image once (or rebuild if Rust/cargo/host-gcc was added).
if ! docker image inspect "$IMG" >/dev/null 2>&1 || \
   ! docker run --rm "$IMG" bash -lc "export PATH=/opt/cargo/bin:\$PATH; command -v cargo >/dev/null 2>&1 && [ -x /usr/bin/gcc ]" >/dev/null 2>&1; then
  echo ">> Building toolchain image $IMG ..."
  docker build -t "$IMG" -f "$ROOT/Dockerfile.uipod" "$ROOT"
fi

CLEAN=0
[ "${1:-}" = "clean" ] && CLEAN=1

# Run the container as the host user so files written under the bind-mounted
# /build are owned by you, not root (Docker bind mounts map container uid 0 ->
# host uid 0).  HOME=/tmp gives the non-root user a writable home for any tool
# that wants one.  This replaces the post-build sudo chown.
docker run --rm \
  --user "$(id -u):$(id -g)" -e HOME=/tmp -e VERSION="$UIPOD_VERSION" \
  -v "$ROOT":/build -w /build "$IMG" bash -lc "
  set -e
  if [ $CLEAN -eq 1 ]; then
    rm -rf $BUILD_DIR target/aarch64-unknown-linux-gnu
  fi
  mkdir -p $BUILD_DIR/.cargo-cache
  export PATH=/opt/cargo/bin:\$PATH
  export CARGO_HOME=/build/$BUILD_DIR/.cargo-cache
  echo '>> Building pure-Rust crates & native .uipod plugins ...'
  env -u CC -u CXX -u AR -u LD -u AS -u NM -u RANLIB -u STRIP \
      -u CFLAGS -u CXXFLAGS -u CPPFLAGS -u LDFLAGS \
      -u PKG_CONFIG_PATH -u PKG_CONFIG_LIBDIR -u PKG_CONFIG_SYSROOT_DIR \
      HOST_CC=/usr/bin/gcc HOST_AR=/usr/bin/ar \
      CC_aarch64_unknown_linux_gnu=\"\${CROSS_COMPILE}gcc\" \
      CXX_aarch64_unknown_linux_gnu=\"\${CROSS_COMPILE}g++\" \
      AR_aarch64_unknown_linux_gnu=\"\${CROSS_COMPILE}ar\" \
      CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=\"\${CROSS_COMPILE}gcc\" \
      cargo build --locked --release --workspace --target aarch64-unknown-linux-gnu -j $JOBS
  mkdir -p $BUILD_DIR/plugins
  rm -f $BUILD_DIR/plugins/*.uipod
  for pl_so in target/aarch64-unknown-linux-gnu/release/libbrick_breaker.so \
               target/aarch64-unknown-linux-gnu/release/libuipod_2048.so \
               target/aarch64-unknown-linux-gnu/release/libsnake.so \
               target/aarch64-unknown-linux-gnu/release/libtetris.so \
               target/aarch64-unknown-linux-gnu/release/libsound_racer.so \
               target/aarch64-unknown-linux-gnu/release/libpulsar_vanguard.so \
               target/aarch64-unknown-linux-gnu/release/libbeat_stack.so \
               target/aarch64-unknown-linux-gnu/release/libmusic_quiz.so \
               target/aarch64-unknown-linux-gnu/release/libstopwatch.so \
               target/aarch64-unknown-linux-gnu/release/libtext_viewer.so \
               target/aarch64-unknown-linux-gnu/release/liblcd_plasma.so \
               target/aarch64-unknown-linux-gnu/release/libdj_mixer.so \
               target/aarch64-unknown-linux-gnu/release/libsolitaire.so \
               target/aarch64-unknown-linux-gnu/release/libchess.so \
               target/aarch64-unknown-linux-gnu/release/libsudoku.so \
               target/aarch64-unknown-linux-gnu/release/libnonogram.so \
               target/aarch64-unknown-linux-gnu/release/libmahjong.so; do
    pl_base=\$(basename \"\$pl_so\" .so)
    pl_name=\"\${pl_base#lib}.uipod\"
    cp \"\$pl_so\" \"$BUILD_DIR/plugins/\$pl_name\"
    \${CROSS_COMPILE}strip --strip-unneeded \"$BUILD_DIR/plugins/\$pl_name\"
  done

  # /usr/local/bin (our sdl2-config wrapper, baked into the image) must win over
  # the sysroot's broken sdl2-config, so do NOT prepend \$SYSROOT/usr/bin here.
  if [ ! -f $BUILD_DIR/Makefile ] || \
     ! grep -q libuipod_ffi $BUILD_DIR/Makefile || \
     ! grep -q -- '-Wl,-u,main' $BUILD_DIR/Makefile || \
     ! grep -q -- '-lgcc_s' $BUILD_DIR/Makefile || \
     grep -q 'recorder:gui' $BUILD_DIR/Makefile || \
     grep -q 'apps/main.o' $BUILD_DIR/make.dep 2>/dev/null || \
     grep -q 'HAVE_SIGALTSTACK_THREADS' $BUILD_DIR/autoconf.h 2>/dev/null || \
     grep -q 'playback.o' $BUILD_DIR/make.dep 2>/dev/null || \
     ! grep -q 'RBDIR=/tmp/uipod' $BUILD_DIR/Makefile; then
    rm -rf $BUILD_DIR/apps $BUILD_DIR/firmware $BUILD_DIR/lang $BUILD_DIR/bitmaps $BUILD_DIR/lib/skin_parser $BUILD_DIR/Makefile $BUILD_DIR/autoconf.h $BUILD_DIR/make.dep
    cd $BUILD_DIR
    ../tools/configure --target=$TARGET_ID --type=N
  else
    cd $BUILD_DIR
  fi
  rm -f rbversion.h firmware/common/version.o
  if [ -f uipod ] && [ /build/target/aarch64-unknown-linux-gnu/release/libuipod_ffi.a -nt uipod ]; then
    rm -f uipod
  fi
  make -j$JOBS VERSION=\"\$VERSION\"
  # uMTP-Responder (USB file transfer), built out of tree from lib/umtprd.
  # cp -a keeps the sources' mtimes, so an unchanged tree doesn't rebuild.
  cd /build
  mkdir -p $BUILD_DIR/umtprd
  cp -a lib/umtprd/. $BUILD_DIR/umtprd/
  make -C $BUILD_DIR/umtprd -j$JOBS CC=\${CROSS_COMPILE}gcc umtprd
  # Plugins for TrimUI's stock video player, built from lib/tplayer_plugins.
  mkdir -p $BUILD_DIR/tplayer_plugins
  make -C lib/tplayer_plugins -j$JOBS CC=\${CROSS_COMPILE}gcc OUT=/build/$BUILD_DIR/tplayer_plugins
"

echo ">> Done. Binary: $BUILD_DIR/uipod (codecs: $BUILD_DIR/lib/rbcodec/codecs/*.codec)"
