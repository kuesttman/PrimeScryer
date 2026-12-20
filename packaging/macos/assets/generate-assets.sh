#!/usr/bin/env bash
# Regenerate the committed PrimeScryer macOS assets from the repository SVGs.
# Requires ImageMagick, sips, iconutil and tiffutil on macOS.
#
# Naming trap: the suffix describes the menu bar appearance. A white glyph
# goes in menubar-dark{,@2x}.png, and a black glyph in menubar-light{,@2x}.png.
set -euo pipefail

usage() {
  cat >&2 <<'USAGE'
usage: generate-assets.sh [--output <dir>]

Writes scryer.icns and dmg-background.tiff to this script's directory by
default. Menu-bar glyphs are written to crates/scryer/resources/macos.
USAGE
  exit 2
}

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$script_dir/../../.." && pwd)"
output_dir="$script_dir"

while [ $# -gt 0 ]; do
  case "$1" in
    --output) [ $# -ge 2 ] || usage; output_dir="$2"; shift 2 ;;
    -h|--help) usage ;;
    *) echo "unknown argument: $1" >&2; usage ;;
  esac
done

[ -n "$output_dir" ] || usage
mkdir -p "$output_dir"
output_dir="$(cd "$output_dir" && pwd)"

for tool in magick sips iconutil tiffutil; do
  command -v "$tool" >/dev/null 2>&1 || {
    echo "$tool not found; brew install imagemagick" >&2
    exit 1
  }
done

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

web_brand="$repo_root/apps/scryer-web/public"
menubar_mark="$script_dir/primescryer-menubar.svg"
magick -background none -density 600 "$web_brand/scryer-logo.svg" "$work/tile.png"

square_ink() {
  local source="$1" size="$2" out="$3"
  magick "$source" -trim +repage \
    -background none -gravity center -extent "%[fx:max(w,h)]x%[fx:max(w,h)]" \
    -filter Lanczos -resize "${size}x${size}" \
    -strip -define png:exclude-chunk=date,time "$out"
}

# --- the macOS menu bar ------------------------------------------------------
#
# Named for the appearance each one serves, not for its own colour — see the
# naming trap at the top of this file. The tray picks between them itself, so
# these ship as finished artwork rather than as a template mask for AppKit to
# tint. The SVG is rasterized large first so the downscale, not the
# rasterizer, decides the 18px edges; only its alpha is kept, then filled solid.
magick -background none -density 600 "$menubar_mark" -resize 2048x2048 \
  -alpha extract "$work/menubar-alpha.png"
for tone in white black; do
  magick -size 2048x2048 "xc:$tone" "$work/menubar-alpha.png" \
    -alpha off -compose copy_opacity -composite "$work/menubar-$tone.png"
done
menubar_dir="$repo_root/crates/scryer/resources/macos"
mkdir -p "$menubar_dir"
for appearance in dark light; do
  tone=white
  if [ "$appearance" = light ]; then tone=black; fi
  for size in 18 36; do
    suffix=""
    if [ "$size" = 36 ]; then suffix="@2x"; fi
    square_ink "$work/menubar-$tone.png" "$((size - 2))" "$work/glyph.png"
    magick "$work/glyph.png" -background none -gravity center -extent "${size}x${size}" \
      "$menubar_dir/menubar-${appearance}${suffix}.png"
  done
done

# Center the tile in Apple's icon grid, with a transparent margin around it.
magick "$work/tile.png" -filter Lanczos -resize 824x824 \
  -background none -gravity center -extent 1024x1024 "$work/master-1024.png"

iconset="$work/scryer.iconset"
mkdir -p "$iconset"
for size in 16 32 128 256 512; do
  sips -z "$size" "$size" "$work/master-1024.png" \
    --out "$iconset/icon_${size}x${size}.png" >/dev/null
  retina=$((size * 2))
  sips -z "$retina" "$retina" "$work/master-1024.png" \
    --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil --convert icns "$iconset" --output "$output_dir/scryer.icns"

# --- dmg-background.tiff -----------------------------------------------------
#
# The arrow has to land between the two icon positions in dmg-settings.py
# (Scryer.app at 140,210 and Applications at 460,210 in 1x window points), so
# these coordinates and that file move together. The art is light-themed
# because Finder paints filename labels black over any custom background
# picture. Use the lockup drawn for light backgrounds.
draw_background() {
  local scale="$1" out="$2"
  local width=$((600 * scale)) height=$((400 * scale))
  local wordmark_width=$((146 * scale)) offset=$((40 * scale))
  local ax=$((240 * scale)) ay=$((210 * scale))
  local bx=$((330 * scale)) tipx=$((362 * scale))
  local shaft=$((5 * scale)) head=$((16 * scale))

  # The arrow is a single polygon drawn opaque on its own layer and faded once
  # on composite — a stroked shaft plus a filled head would double-composite
  # their translucent alphas where they overlap and leave a seam.
  magick -size "${width}x${height}" xc:none -fill '#2d3850' \
    -draw "polygon $ax,$((ay - shaft)) $bx,$((ay - shaft)) $bx,$((ay - head)) $tipx,$ay $bx,$((ay + head)) $bx,$((ay + shaft)) $ax,$((ay + shaft))" \
    -channel A -evaluate multiply 0.30 +channel "$work/arrow${scale}x.png"

  magick -background none -density 600 "$web_brand/primescryer-lockup-light.svg" \
    -filter Lanczos -resize "${wordmark_width}x" "$work/wordmark${scale}x.png"

  magick -size "${width}x${height}" gradient:'#ffffff-#eef4f3' \
    "$work/arrow${scale}x.png" -compose over -composite \
    "$work/wordmark${scale}x.png" -gravity north -geometry "+0+$offset" -composite \
    -strip "$out"
}

draw_background 1 "$work/bg1x.png"
draw_background 2 "$work/bg2x.png"

# A single TIFF carrying both representations is how Finder is told which one
# is the Retina image; two separate files would leave the 1x art upscaled.
tiffutil -cathidpicheck "$work/bg1x.png" "$work/bg2x.png" \
  -out "$output_dir/dmg-background.tiff"

echo "wrote $menubar_dir/menubar-{light,dark}{,@2x}.png"
echo "wrote $output_dir/scryer.icns"
echo "wrote $output_dir/dmg-background.tiff"
