#!/usr/bin/env bash
# Assemble dist/UIPod.pak directly from build-uipod/, fonts/AutoEQ assets,
# and the static pak files (pak/ -- launch.sh, licenses, config.cfg and .sys).
# Run ./build.sh first.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"
BUILD_DIR="$ROOT/build-uipod"
PAK="$ROOT/dist/UIPod.pak"
UIPOD_VERSION="${UIPOD_VERSION:-$(tr -d '[:space:]' < "$ROOT/VERSION" 2>/dev/null || echo "v0.1.0")}"
SAFE_VER="$(printf '%s' "$UIPOD_VERSION" | sed 's/[^A-Za-z0-9._+-]/-/g')"
BRICK_ZIP="$ROOT/dist/UIPod-${SAFE_VER}-brick.zip"

[ -f "$BUILD_DIR/uipod" ] || { echo "Missing build-uipod/uipod — run ./build.sh first."; exit 1; }

echo ">> Staging runtime directly from build-uipod/"
rm -rf "$ROOT/dist"
mkdir -p "$PAK/uipod/codecs" "$PAK/uipod/eqs" "$PAK/uipod/fonts" "$PAK/uipod/autoeq" "$PAK/uipod/video" "$PAK/uipod/plugins"

cp "$BUILD_DIR/uipod" "$PAK/uipod/uipod"
: > "$PAK/uipod/.nomedia"

if [ -f "$BUILD_DIR/rockbox-info.txt" ]; then
    cp "$BUILD_DIR/rockbox-info.txt" "$PAK/uipod/rockbox-info.txt"
fi

for codec_so in "$BUILD_DIR/lib/rbcodec/codecs/"*.codec; do
    [ -f "$codec_so" ] || continue
    cp "$codec_so" "$PAK/uipod/codecs/"
done
chmod 0755 "$PAK/uipod/codecs/"*.codec 2>/dev/null || true

if [ -d "$ROOT/lib/rbcodec/dsp/eqs" ]; then
    cp -a "$ROOT/lib/rbcodec/dsp/eqs/"*.cfg "$PAK/uipod/eqs/" 2>/dev/null || true
fi

echo ">> Injecting runtime Noto CJK fallback fonts & font licenses (see assets/fonts)"
cp -a "$ROOT/assets/fonts/NotoSansCJK-Regular.ttf" "$PAK/uipod/fonts/"
cp -a "$ROOT/assets/fonts/NotoSerifCJK-Regular.ttf" "$PAK/uipod/fonts/"
cp "$ROOT/assets/fonts/COPYING" "$PAK/uipod/fonts/COPYING-fonts.txt"

echo ">> Injecting AutoEQ headphone database & EQ presets folder (see assets/autoeq)"
cp -a "$ROOT/assets/autoeq/." "$PAK/uipod/autoeq/"

echo ">> Overlaying the static pak files (pak/: launch.sh, licenses, config, .sys)"
cp -a "$ROOT/pak/." "$PAK/"
python3 - "$ROOT/pak.json" "$PAK/pak.json" "$UIPOD_VERSION" <<'PY'
import json, sys
src, dst, ver = sys.argv[1], sys.argv[2], sys.argv[3]
with open(src, "r", encoding="utf-8") as f:
    data = json.load(f)
data["version"] = ver
with open(dst, "w", encoding="utf-8") as f:
    json.dump(data, f, indent=2, ensure_ascii=False)
    f.write("\n")
PY

echo ">> Injecting umtprd (USB file transfer, GPL-3.0; source in lib/umtprd)"
cp "$BUILD_DIR/umtprd/umtprd" "$PAK/uipod/umtprd"
cp "$ROOT/lib/umtprd/LICENSE" "$PAK/licenses/umtprd_gplv3.txt"
chmod +x "$PAK/launch.sh" "$PAK/uipod/uipod" "$PAK/uipod/umtprd"

echo ">> Injecting stock video player plugins (AC-3, DivX, sound to UIPod; source in lib/tplayer_plugins)"
cp "$BUILD_DIR"/tplayer_plugins/*.so "$PAK/uipod/video/"

echo ">> Injecting native UIPod plugins (.uipod; source in plugins/)"
cp "$BUILD_DIR"/plugins/*.uipod "$PAK/uipod/plugins/"

# Ensure no macOS Finder metadata files leak into release archives.
find "$PAK" -name '.DS_Store' -delete 2>/dev/null || true

echo ">> Packaging release assets ($UIPOD_VERSION)"
rm -f "$ROOT/dist/UIPod.pak.zip" "$BRICK_ZIP"
if command -v zip >/dev/null 2>&1; then
    ( cd "$PAK" && zip -qr "$ROOT/dist/UIPod.pak.zip" . )
    ( cd "$ROOT/dist" && zip -qr "$BRICK_ZIP" UIPod.pak )
else
    ( cd "$PAK" && python3 -c "import shutil,sys; shutil.make_archive(sys.argv[1],'zip','.')" \
          "$ROOT/dist/UIPod.pak" )
    python3 - "$ROOT/dist" "$BRICK_ZIP" <<'PY'
import os, sys, zipfile
dist_dir, out_zip = sys.argv[1], sys.argv[2]
pak_dir = os.path.join(dist_dir, "UIPod.pak")
with zipfile.ZipFile(out_zip, "w", zipfile.ZIP_DEFLATED) as zf:
    for r, _, files in os.walk(pak_dir):
        for fn in files:
            full = os.path.join(r, fn)
            zf.write(full, os.path.relpath(full, dist_dir))
PY
fi

echo ">> Done: $PAK ($UIPOD_VERSION)"
du -sh "$PAK"
du -h "$ROOT/dist/UIPod.pak.zip" "$BRICK_ZIP"
