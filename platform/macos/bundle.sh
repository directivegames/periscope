#!/usr/bin/env bash
# Builds target/macos/periscope.app: the viewer (the app's program), the
# host next to it, and the icon, signed ad hoc (or with $SIGN_IDENTITY).
#
#   platform/macos/bundle.sh [--universal]
#
# --universal  builds for Apple silicon and Intel (needs both Rust targets:
#              rustup target add aarch64-apple-darwin x86_64-apple-darwin);
#              otherwise only for this Mac's architecture.
#
# Environment:
#   BUNDLE_ID      bundle identifier (default io.github.directivegames.periscope)
#   SIGN_IDENTITY  codesign identity (default "-": ad hoc, this Mac only).
#                  Releases use the project's self-signed certificate, so
#                  macOS keeps Screen Recording and Accessibility across
#                  updates. A "Developer ID Application: ..." identity also
#                  gets the hardened runtime and a timestamp, for
#                  notarization.
#
# Needs Rust and the Xcode command line tools (codesign, iconutil, lipo,
# plutil).
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
BUNDLE_ID="${BUNDLE_ID:-io.github.directivegames.periscope}"
SIGN_IDENTITY="${SIGN_IDENTITY:--}"
# ScreenCaptureKit, which the host uses, came in macOS 12.3.
export MACOSX_DEPLOYMENT_TARGET=12.3

universal=0
for arg in "$@"; do
    case "$arg" in
        --universal) universal=1 ;;
        -h|--help) sed -n '2,17p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "unknown option: $arg" >&2; exit 2 ;;
    esac
done

if [[ $universal == 1 ]]; then
    targets=(aarch64-apple-darwin x86_64-apple-darwin)
else
    case "$(uname -m)" in
        arm64) targets=(aarch64-apple-darwin) ;;
        x86_64) targets=(x86_64-apple-darwin) ;;
        *) echo "unsupported architecture $(uname -m)" >&2; exit 1 ;;
    esac
fi

version="$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' "$root/Cargo.toml")"
app="$root/target/macos/periscope.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"

for target in "${targets[@]}"; do
    echo "== Rust ($target)"
    cargo build --manifest-path "$root/Cargo.toml" --release --locked --target "$target" \
        -p periscope-viewer -p periscope-host
done

echo "== Bundle"
for program in periscope periscope-host; do
    binaries=()
    for target in "${targets[@]}"; do
        binaries+=("$root/target/$target/release/$program")
    done
    lipo -create "${binaries[@]}" -output "$app/Contents/MacOS/$program"
done
sed -e "s/@BUNDLE_ID@/$BUNDLE_ID/g" -e "s/@VERSION@/$version/g" \
    "$here/Info.plist" > "$app/Contents/Info.plist"
plutil -lint -s "$app/Contents/Info.plist"
printf 'APPL????' > "$app/Contents/PkgInfo"

# The icon, from the PNGs in assets/icon.
icons="$root/assets/icon"
iconset="$root/target/macos/periscope.iconset"
rm -rf "$iconset"
mkdir -p "$iconset"
for size in 16 32 128 256 512; do
    cp "$icons/periscope-$size.png" "$iconset/icon_${size}x${size}.png"
done
cp "$icons/periscope-32.png" "$iconset/icon_16x16@2x.png"
cp "$icons/periscope-64.png" "$iconset/icon_32x32@2x.png"
cp "$icons/periscope-256.png" "$iconset/icon_128x128@2x.png"
cp "$icons/periscope-512.png" "$iconset/icon_256x256@2x.png"
iconutil -c icns "$iconset" -o "$app/Contents/Resources/periscope.icns"

echo "== Sign ($SIGN_IDENTITY)"
# Ad hoc and self-signed: no timestamp, which only Apple's certificates
# get. A Developer ID (for notarization) also gets the hardened runtime.
if [[ $SIGN_IDENTITY == "Developer ID"* ]]; then
    sign_opts=(--timestamp --options runtime)
else
    sign_opts=(--timestamp=none)
fi
# The host first: it is not the bundle's main program, so signing the
# bundle does not sign it.
codesign --force --sign "$SIGN_IDENTITY" "${sign_opts[@]}" \
    --identifier "$BUNDLE_ID.host" "$app/Contents/MacOS/periscope-host"
codesign --force --sign "$SIGN_IDENTITY" "${sign_opts[@]}" "$app"
codesign --verify --strict --deep "$app"

echo
echo "Built $app ($(lipo -archs "$app/Contents/MacOS/periscope"))"
