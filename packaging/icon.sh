#!/bin/sh
# Makes AppIcon.icns and web/icon.png from icon.svg. Run it after a change of the SVG and commit the result.
set -eu
cd "$(dirname "$0")"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

set="$tmp/AppIcon.iconset"
mkdir "$set"
sips -s format png icon.svg --out "$tmp/icon.png" >/dev/null
for size in 16 32 128 256 512; do
	sips -z $size $size "$tmp/icon.png" --out "$set/icon_${size}x$size.png" >/dev/null
	sips -z $((size * 2)) $((size * 2)) "$tmp/icon.png" --out "$set/icon_${size}x$size@2x.png" >/dev/null
done
iconutil -c icns "$set" -o AppIcon.icns

# Phones show transparent parts as black, so this icon has a background, and space for the round corners.
sed -e 's|^<svg .*|&<rect width="1024" height="1024" fill="#2c2c2e"/>|' -e 's|scale(1.4)|scale(1)|' \
	-e 's|#8e8e93|#fff|' icon.svg > "$tmp/web.svg"
sips -s format png "$tmp/web.svg" --out "$tmp/web.png" >/dev/null
sips -s format bmp -z 512 512 "$tmp/web.png" --out "$tmp/web.bmp" >/dev/null
# sips always writes an alpha channel. This writes RGB.
python3 - "$tmp/web.bmp" ../web/icon.png <<'EOF'
import struct, sys, zlib
bmp = open(sys.argv[1], "rb").read()
start, width, height, bits = *struct.unpack_from("<I4xii2x", bmp, 10), bmp[28]
step = bits // 8
rows = []
for y in range(abs(height)):
    row = bmp[start + y * width * step:][:width * step]
    rows.append(b"\0" + b"".join(row[x + 2:x - 1 if x else None:-1] for x in range(0, len(row), step)))
if height > 0:
    rows.reverse()
chunk = lambda kind, data: struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
open(sys.argv[2], "wb").write(
    b"\x89PNG\r\n\x1a\n"
    + chunk(b"IHDR", struct.pack(">IIBBBBB", width, abs(height), 8, 2, 0, 0, 0))
    + chunk(b"IDAT", zlib.compress(b"".join(rows), 9))
    + chunk(b"IEND", b"")
)
EOF
