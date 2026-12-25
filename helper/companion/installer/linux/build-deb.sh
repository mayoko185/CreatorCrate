#!/bin/sh
# Builds the CreatorCrate Companion package for Debian and Ubuntu on x64.
#
# Usage: sh build-deb.sh [--offline] [--binary FILE] [--output-dir DIR]
#
#   --offline         Keep cargo from using the network.
#   --binary FILE     Package this release program instead of building one. It has to come
#                     from the same source, which can't be checked.
#   --output-dir DIR  Where the package goes. The default, dist/linux, is ignored by Git.
#
# Never installs, registers or starts anything. The version comes from Cargo.toml. The time
# in the package is SOURCE_DATE_EPOCH or that of the last commit, so the same source and
# tools always result in the same package.
#
# Needs dpkg-deb and, without --binary, Rust and the libraries that README.md lists. An active
# CARGO_HOME or CARGO_TARGET_DIR is respected.

set -eu
umask 022
export LC_ALL=C

name=creatorcrate-companion

fail() {
    printf 'build-deb.sh: %s\n' "$1" >&2
    exit 1
}

binary=
output=
offline=
while [ $# -gt 0 ]; do
    case $1 in
        --binary | --output-dir)
            [ -n "${2:-}" ] || fail "$1 needs a value. See --help."
            if [ "$1" = --binary ]; then binary=$2; else output=$2; fi
            shift 2
            ;;
        --offline)
            offline=--offline
            shift
            ;;
        -h | --help)
            sed -n '2,/^$/s/^# \{0,1\}//p' "$0"
            exit 0
            ;;
        *) fail "unknown argument '$1'. See --help." ;;
    esac
done

here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd -P)
companion=$(dirname -- "$(dirname -- "$here")")
source=$companion/src-tauri

version=$(sed -n '/^\[package\]/,/^\[/s/^version *= *"\([^"]*\)".*/\1/p' "$source/Cargo.toml")
# A hyphen would mean something else to Debian.
printf '%s\n' "$version" | grep -Eqx '[0-9]+\.[0-9]+\.[0-9]+' ||
    fail "Cargo.toml has the version '$version' instead of one like 1.2.3."
# Tauri uses the one in Cargo.toml if its own configuration has none.
tauri=$(sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' "$source/tauri.conf.json")
[ "${tauri:-$version}" = "$version" ] ||
    fail "tauri.conf.json has version '$tauri', but Cargo.toml has '$version'. Make them the same."

output=$(realpath -m -- "${output:-$companion/dist/linux}")
downloads=$(dirname -- "$(dirname -- "$companion")")/downloads
case $output/ in
    "$downloads"/*) fail "'$output' is inside the published downloads folder. Choose another one." ;;
esac

carriage_return=$(printf '\r')
for file in creatorcrate-companion.desktop DEBIAN/control DEBIAN/postinst DEBIAN/postrm; do
    if grep -q "$carriage_return" "$here/$file"; then
        fail "$file has Windows line endings. Check it out again with those in .gitattributes."
    fi
done

if [ -z "${SOURCE_DATE_EPOCH:-}" ]; then
    SOURCE_DATE_EPOCH=$(git -C "$companion" log -1 --format=%ct 2>/dev/null) || SOURCE_DATE_EPOCH=
fi
case $SOURCE_DATE_EPOCH in
    '' | *[!0-9]*)
        fail "the time of the source isn't known. Use a Git checkout, or set SOURCE_DATE_EPOCH to seconds since 1970."
        ;;
esac
export SOURCE_DATE_EPOCH

# Before the build, because that takes minutes.
[ -z "$binary" ] || [ -f "$binary" ] || fail "there is no program at '$binary'."
command -v dpkg-deb >/dev/null ||
    fail 'dpkg-deb was not found. Build the package on Debian or Ubuntu, or install dpkg.'

if [ -z "$binary" ]; then
    command -v cargo >/dev/null ||
        fail 'cargo was not found. Install Rust, or pass a finished program with --binary.'
    target=${CARGO_TARGET_DIR:-$source/target}
    # The program would otherwise contain the folders of this computer.
    CARGO_ENCODED_RUSTFLAGS=$(printf -- '--remap-path-prefix=%s=cargo\037--remap-path-prefix=%s=companion' \
        "${CARGO_HOME:-$HOME/.cargo}" "$companion")
    CARGO_PROFILE_RELEASE_STRIP=symbols
    export CARGO_ENCODED_RUSTFLAGS CARGO_PROFILE_RELEASE_STRIP
    # Neither may change what is built or where.
    unset TAURI_CONFIG CARGO_BUILD_TARGET
    printf 'Building CreatorCrate Companion %s...\n' "$version"
    # Tauri's own command line builds releases with this feature, too.
    # shellcheck disable=SC2086 # It is empty or a single word.
    cargo build --release --bin "$name" --features tauri/custom-protocol \
        --manifest-path "$source/Cargo.toml" --target-dir "$target" --locked $offline
    binary=$target/release/$name
fi

# A 64-bit little-endian ELF file for x86-64.
case $(od -An -v -tx1 -N20 -- "$binary" | tr -d ' \n') in
    7f454c460201*3e00) ;;
    *) fail "'$binary' is not a Linux program for x64." ;;
esac
# A program that was built on a newer system than this may not start on an older one, which
# the package then has to say.
glibc=$(grep -aoE 'GLIBC_2\.[0-9]+' -- "$binary" | sort -uV | tail -n 1)
[ -n "$glibc" ] || fail "'$binary' doesn't say which version of glibc it needs."

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
trap 'exit 1' HUP INT TERM

root=$work/root
install -D -m 0755 -- "$binary" "$root/usr/bin/$name"
install -D -m 0644 -- "$here/$name.desktop" "$root/usr/share/applications/$name.desktop"
install -D -m 0644 -- "$source/icons/icon.png" "$root/usr/share/icons/hicolor/256x256/apps/$name.png"
install -D -m 0755 -t "$root/DEBIAN" -- "$here/DEBIAN/postinst" "$here/DEBIAN/postrm"
# In KiB. What `du` says depends on the file system.
size=$(find "$root/usr" -type f -printf '%s\n' | awk '{ size += int(($1 + 1023) / 1024) } END { print size }')
sed -e "s/@VERSION@/$version/" -e "s/@GLIBC@/${glibc#GLIBC_}/" -e "s/@INSTALLED_SIZE@/$size/" \
    "$here/DEBIAN/control" >"$root/DEBIAN/control"
find "$root" -exec touch -h -d "@$SOURCE_DATE_EPOCH" -- {} +

package=${name}_${version}_amd64.deb
# Older systems can't read the zstd that Ubuntu would choose.
dpkg-deb --build --root-owner-group -Zxz "$root" "$work/$package" >/dev/null
mkdir -p -- "$output"
cp -- "$work/$package" "$output/$package"

printf 'Package: %s\nVersion: %s\nBytes:   %s\nSha256:  %s\n' "$output/$package" "$version" \
    "$(stat -c %s -- "$output/$package")" "$(sha256sum <"$output/$package" | cut -d ' ' -f 1)"
