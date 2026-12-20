#!/usr/bin/env bash
# Export the current commit as a FreeBSD port with offline Cargo sources.
set -euo pipefail
umask 022
export LC_ALL=C

output=${1:?usage: prepare-distfile.sh NEW_OUTPUT_DIRECTORY}
repo=$(cd "$(dirname "$0")/../.." && pwd)
rev=$(git -C "$repo" rev-parse --verify HEAD)
epoch=$(git -C "$repo" show -s --format=%ct "$rev")
name=unravel-$rev
temp=$(mktemp -d)
trap 'rm -rf "$temp"' EXIT

prepare_source() {
    git -C "$repo" archive --prefix="$name/" "$rev" | tar -xf - -C "$temp"
    (
        cd "$temp/$name"
        mkdir -p .cargo
        test ! -s .cargo/config.toml
        cargo vendor --frozen --versioned-dirs cargo-crates > .cargo/config.toml
        cargo metadata --frozen --format-version 1 > /dev/null
    )
}

write_port() {
    local archive=$name.tar.gz port=$temp/net/unravel
    mkdir "$temp/distfiles"
    cp -R "$temp/$name/dist/freebsd/net" "$temp/"
    printf 'SOURCE_REV=\t%s\n' "$rev" > "$port/source.mk"
    tar --sort=name --format=gnu --mtime="@$epoch" --owner=0 --group=0 \
        --numeric-owner --mode='a=rX,u+w' -C "$temp" -cf - "$name" |
        gzip -n > "$temp/distfiles/$archive"
    (
        cd "$temp/distfiles"
        printf 'TIMESTAMP = %s\n' "$epoch"
        printf 'SHA256 (%s) = %s\n' "$archive" "$(sha256sum "$archive" | cut -d' ' -f1)"
        printf 'SIZE (%s) = %s\n' "$archive" "$(wc -c < "$archive")"
    ) > "$port/distinfo"
    mkdir "$output"
    mv "$temp/net" "$temp/distfiles" "$output/"
    cat "$output/net/unravel/distinfo"
}

prepare_source
write_port
