set -eu
name="Bareed-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml)-$1"
dir="dist/$name"
mkdir -p "$dir"
assets="$dir"
if [ "$1" = macos-arm64 ]; then
  test "$(uname -m)" = arm64
  app="$dir/Bareed.app/Contents"
  assets="$app/Resources"
  mkdir -p "$assets" "$app/MacOS"
  cp target/release/bareed-desktop "$app/MacOS/Bareed"
  cp packaging/Info.plist "$app/"
  mkdir Bareed.iconset
  for size in 16 32 128 256 512; do
    sips -z "$size" "$size" website/logo.png --out "Bareed.iconset/icon_${size}x${size}.png"
  done
  iconutil -c icns Bareed.iconset -o "$assets/Bareed.icns"
else
  cp target/release/bareed-desktop "$dir/Bareed"
  cp website/logo.png "$dir/"
fi
sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml > "$assets/.bareed-version"
mkdir -p "$assets/bareed"
cp bareed/{graph,imap_mail,formatting}.py "$assets/bareed/"
cp requirements.txt desktop_transport.py "$assets/"
cp README.md packaging/setup-providers.sh "$dir/"
chmod +x "$dir/setup-providers.sh"
if [ "$1" = macos-arm64 ]; then
  cp packaging/setup-providers.sh "$assets/"
  codesign --force --sign - "$dir/Bareed.app"
  codesign --verify "$dir/Bareed.app"
fi
tar -czf "dist/$name.tar.gz" -C dist "$name"
