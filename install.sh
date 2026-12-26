#!/bin/sh

# Installs the latest killport release to ~/.local/bin:
#
#   curl -fsSL https://raw.githubusercontent.com/jkfran/killport/main/install.sh | sh
#
# Runs under plain `sh`, so no bash-only syntax.

set -eu

# Overridden in CI to install a freshly packaged archive.
BASE_URL="${KILLPORT_BASE_URL:-https://github.com/jkfran/killport/releases/latest/download}"
INSTALL_DIR="${HOME}/.local/bin"

fail() {
    echo "Error: $1" >&2
    exit 1
}

detect_target() {
    os=$(uname -s)
    arch=$(uname -m)
    case "$os/$arch" in
        Linux/x86_64) echo "x86_64-linux-gnu" ;;
        Linux/i686) echo "i686-linux-gnu" ;;
        Linux/aarch64) echo "aarch64-linux-gnu" ;;
        Linux/armv7*) echo "armv7-linux-gnueabihf" ;;
        Linux/arm*) echo "arm-linux-gnueabihf" ;;
        Linux/ppc64le) echo "powerpc64le-linux-gnu" ;;
        Linux/s390x) echo "s390x-linux-gnu" ;;
        Darwin/arm64) echo "aarch64-apple-darwin" ;;
        Darwin/x86_64) echo "x86_64-apple-darwin" ;;
        CYGWIN*/* | MINGW*/* | MSYS*/*)
            fail "this script is for Linux and macOS, so get the version for Windows from \
https://github.com/jkfran/killport/releases/latest"
            ;;
        *) fail "no prebuilt killport for $os on $arch" ;;
    esac
}

# Called on the last line, so a partial download of this script does nothing.
main() {
    target=$(detect_target)
    archive="killport-$target"
    url="$BASE_URL/$archive.tar.gz"

    # Unpack next to the destination: the binary can be run from there, and the
    # final move replaces any previous version in a single step.
    mkdir -p "$INSTALL_DIR"
    tmp=$(mktemp -d "$INSTALL_DIR/.killport.XXXXXX")
    trap 'rm -rf "$tmp"' EXIT
    trap 'exit 1' HUP INT TERM

    echo "Downloading killport for $target..."
    curl -fsSL "$url" -o "$tmp/killport.tar.gz" || fail "could not download $url"
    tar -xzf "$tmp/killport.tar.gz" -C "$tmp" || fail "could not unpack $url"

    # scripts/package.sh defines this layout.
    binary="$tmp/$archive/killport"
    [ -f "$binary" ] || fail "no killport binary in $url"
    version=$("$binary" --version) ||
        fail "the prebuilt binary does not run on this system; try: cargo install killport"
    mv -f "$binary" "$INSTALL_DIR/killport"

    echo "Installed $version to $INSTALL_DIR/killport"
    case ":$PATH:" in
        *":$INSTALL_DIR:"*) ;;
        *) echo "Add $INSTALL_DIR to your PATH to use it." ;;
    esac
}

main
