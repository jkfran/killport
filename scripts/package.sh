#!/usr/bin/env bash

# Packages a finished release build as killport-<target>.tar.gz in the current
# directory: the binary, shell completions, and the man page.
#
# Usage: scripts/package.sh <rust-target>
#
# install.sh depends on this layout; the Cross Build CI job runs both together.

set -euo pipefail

target=$1
release_dir="target/$target/release"
staging="killport-${target/-unknown/}"

binary="$release_dir/killport"
if [[ "$target" == *windows* ]]; then
    binary+=".exe"
fi

# build.rs writes completions and the man page to Cargo's OUT_DIR, whose path
# changes between Cargo versions, so look for the files instead. Takes the newest
# match, in case earlier builds left copies behind.
copy_generated() {
    local file
    file=$(find "$release_dir/build" -type f -name "$1" -exec ls -t {} + | head -n 1)
    if [[ -z "$file" ]]; then
        echo "Error: no $1 in $release_dir/build; build.rs should have written it" >&2
        exit 1
    fi
    cp "$file" "$2"
}

rm -rf "$staging"
mkdir -p "$staging/completions" "$staging/man"
cp "$binary" "$staging/"
for completion in killport.bash _killport killport.fish; do
    copy_generated "$completion" "$staging/completions/"
done
copy_generated killport.1 "$staging/man/"

tar czvf "$staging.tar.gz" "$staging"
