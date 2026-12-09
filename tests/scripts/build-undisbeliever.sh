#!/bin/bash
# Builds undisbeliever's snes-test-roms on Windows (Git Bash) for tests/undisbeliever.rs.
#
#   git clone --recursive https://github.com/undisbeliever/snes-test-roms tests/roms/undisbeliever
#   bash tests/scripts/build-undisbeliever.sh
#
# Needs: clang++ (llvm-mingw), python with Pillow. Their GNUmakefile wants "python3" and a
# Unix shell, which Windows make doesn't have, so this does the same steps by hand.
set -e
cd "$(dirname "$0")/../roms/undisbeliever"
work=$(mktemp -d)

# 1. The bass assembler. One fix first: in `define name` (no "= value"), bass reads p(0)
#    and p(1) of a list in the same call, and p(1) can grow the list and move p(0). GCC
#    happens to read p(1) first; clang reads p(0) first and gets junk. So read p(1) first.
cp -r bass-untech "$work/bass"
python - "$work/bass/bass/core/execute.cpp" <<'PY'
import sys
p = sys.argv[1]
s = open(p).read()
a = '''    auto p = s.trimLeft("define ", 1L).split("=", 1L).strip();
    setDefine(p(0), {}, p(1), level);'''
assert a in s, "bass changed; check the define fix still applies"
s = s.replace(a, '''    auto p = s.trimLeft("define ", 1L).split("=", 1L).strip();
    string value = p(1);
    setDefine(p(0), {}, value, level);''')
open(p, 'w').write(s)
PY
(cd "$work/bass/bass" && clang++ -std=c++17 -fno-operator-names -O2 -w -Wno-invalid-specialization -I.. bass.cpp -o bass-untech.exe \
    -lole32 -lws2_32 -lshlwapi -luuid && cp -r data/architectures .)
BASS="$work/bass/bass/bass-untech.exe"

# 2. Pictures -> SNES tiles (the GNUmakefile's resource rules).
for f in resources/*/*-{1bpp,2bpp,4bpp,8bpp,mode7}-tiles.png; do
  [ -e "$f" ] || continue
  fmt=$(echo "$f" | sed -E 's/.*-(1bpp|2bpp|4bpp|8bpp|mode7)-tiles\.png/\1/')
  g=gen/${f#resources/}; g=${g%.png}; mkdir -p "$(dirname "$g")"
  python tools/png2snes.py -f "$fmt" -t "$g.tiles" -p "$g.pal" "$f"
done
for i in "inidisp-fadein-fadeout/game 4bpp" "inidisp-fadein-fadeout/map 4bpp" \
         "test-patterns/scanline-bit-pattern 2bpp" "hdma-textbox-wipe/bg1 4bpp" \
         "hdma-textbox-wipe/bg2 4bpp" "hdma-textbox-wipe/bg3 2bpp" \
         "hdma-hoffset-examples/vertical-bar-2bpp 2bpp" \
         "hdma-hoffset-examples/two-vertical-bars-2bpp 2bpp" \
         "hdma-hoffset-examples/shear-titlescreen-2bpp 2bpp"; do
  set -- $i; mkdir -p "gen/$(dirname "$1")"
  python tools/image2snes.py -f "$2" -t "gen/$1.$2" -m "gen/$1.tilemap" -p "gen/$1.palette" \
      "resources/$1.png" "resources/$1-palette.png"
done
for f in resources/*/*.asm; do
  g=gen/${f#resources/}; g=${g%.asm}.bin; mkdir -p "$(dirname "$g")"
  "$BASS" -strict -o "$g" "$f"
done

# 3. The ROMs.
built=0
for f in src/*/*.asm src/*/*/*.asm; do
  o=bin/${f#src/}; o=${o%.asm}.sfc; mkdir -p "$(dirname "$o")"
  "$BASS" -strict -o "$o" -sym "${o%.sfc}.sym" "$f" > /dev/null
  python tools/write-sfc-checksum.py --lorom "$o"
  built=$((built + 1))
done
rm -rf "$work"
echo "built $built ROMs in tests/roms/undisbeliever/bin"
