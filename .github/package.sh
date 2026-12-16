#!/bin/sh
# Tests cfork on one target, builds it and packs it:
#
#   .github/package.sh x86_64-unknown-linux-musl cfork-linux-x86_64 dist
#
# The release workflow calls it, and it runs the same way on your own machine.
set -eu
target=$1 name=$2 to=$3
cd "$(dirname "$0")/.."
export CARGO_PROFILE_RELEASE_STRIP=symbols

# As a release build the engine's tests try far more cases, which takes too long here.
cargo test --no-fail-fast --locked --target "$target" -p cfork-core
cargo test --no-fail-fast --release --locked --target "$target" -p cfork
cargo build --release --locked --target "$target" -p cfork
cfork=$PWD/target/$target/release/cfork

# Nothing but the kernel, so that it runs on every distribution.
case $target in
*-musl)
    if readelf --program-headers --wide "$cfork" | grep INTERP; then
        echo "$cfork is not static" >&2
        exit 1
    fi
    ;;
esac

# What is packed is another build than what was tested, so it has to do something itself.
try=$(mktemp -d)
git init --quiet "$try"
(
    cd "$try"
    export XDG_CACHE_HOME="$try/.git/cache"
    echo one >file
    git add file
    git -c user.name=Test -c user.email=test@example.com commit --quiet --message base
    PATH=$(dirname "$cfork"):$PATH
    cfork init
    cfork doctor
    test "$(cfork check -- cat file)" = one
    cfork eject
)
rm -rf "$try"

mkdir -p "$to/$name"
cp "$cfork" LICENSE-MIT LICENSE-APACHE crates/cfork/README.md "$to/$name"
# On macOS `tar` would add a file `._cfork` with what the file system notes about it.
COPYFILE_DISABLE=1 tar -czf "$to/$name.tar.gz" -C "$to" "$name"
rm -r "${to:?}/$name"
ls -l "$to/$name.tar.gz"
