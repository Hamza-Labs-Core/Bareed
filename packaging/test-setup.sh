set -eu
name=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml)
setup="dist/BareedSetup-$name-$1"
export HOME="$(mktemp -d)"
export XDG_DATA_HOME="$HOME/.local/share"
"$setup" --quiet
"$setup" --quiet
if [ "$1" = macos-arm64 ]; then
  codesign --verify "$HOME/Applications/Bareed.app"
  test -x "$HOME/Applications/Bareed.app/Contents/MacOS/Bareed"
else
  test -s "$XDG_DATA_HOME/applications/dev.hamzalabs.bareed.desktop"
  test -x "$HOME/.local/opt/Bareed/current/Bareed"
fi
