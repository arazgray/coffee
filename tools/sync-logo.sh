#!/bin/sh
set -eu
cd "$(dirname "$0")/.."

magick assets/coffee.png -trim +repage -resize 450x450 \
    -background none -gravity center -extent 512x512 -strip PNG32:assets/icon.png
magick assets/icon.png -resize 128x128 -strip PNG32:assets/icon-128.png
magick assets/icon.png -define icon:auto-resize=256,128,64,48,32,24,16 assets/icon.ico
