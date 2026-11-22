#!/usr/bin/env bash
# Regenerate every packaged icon size from the base icon.
# Usage: packaging/gen-icons.sh [source.png]
# Writes packaging/icons/<N>x<N>/btm.png for each size package.sh installs.
# The 512 px size is not generated: package.sh installs the source icon directly.
set -euo pipefail

cd "$(dirname "$0")/.."
src=${1:-crates/btm-ui/assets/icons/bowsers_task_manager.png}
sizes=(16 22 24 32 48 64 128 256)

[[ -f $src ]] || { echo "Source icon not found: $src" >&2; exit 1; }

if command -v magick >/dev/null; then
    resize() { magick "$src" -filter Lanczos -resize "${1}x${1}" -strip "PNG32:$2"; }
elif command -v convert >/dev/null; then
    resize() { convert "$src" -filter Lanczos -resize "${1}x${1}" -strip "PNG32:$2"; }
elif python3 -c 'import PIL' 2>/dev/null; then
    resize() {
        python3 - "$src" "$1" "$2" <<'PY'
import sys
from PIL import Image
src, size, out = sys.argv[1], int(sys.argv[2]), sys.argv[3]
Image.open(src).convert("RGBA").resize((size, size), Image.LANCZOS).save(out, optimize=True)
PY
    }
else
    echo 'Install ImageMagick (magick or convert) or Python Pillow first.' >&2
    exit 1
fi

for size in "${sizes[@]}"; do
    dir="packaging/icons/${size}x${size}"
    mkdir -p "$dir"
    resize "$size" "$dir/btm.png"
    echo "wrote $dir/btm.png"
done
