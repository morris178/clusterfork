#!/bin/sh
# Tests cfork on one target, builds it and packs it:
#
#   .github/package.sh x86_64-unknown-linux-musl cfork-linux-x86_64 dist
#   .github/package.sh --relay x86_64-unknown-linux-musl cfork-relay-linux-x86_64 dist
#
# The second is the relay build (docs/relay.md), for Linux only, in an archive of its own with the
# script that installs it as `cfork-relay`. The release workflow calls it, and it runs the same way
# on your own machine.
set -eu
relay=
if [ "${1-}" = --relay ]; then
    relay=1
    shift
fi
target=$1 name=$2 to=$3
mkdir -p "$to"
to=$(cd "$to" && pwd)
cd "$(dirname "$0")/.."
export CARGO_PROFILE_RELEASE_STRIP=symbols

if [ -n "$relay" ]; then
    # A folder of its own, as in install-relay.sh: the feature changes what everything is built as.
    built=target/relay
    # Only these suites: the others make native edits, which this build refuses.
    cargo test --no-fail-fast --release --locked --target "$target" --target-dir "$built" \
        -p cfork --features relay --bins --test relay_confine --test relay_request
    cargo build --release --locked --target "$target" --target-dir "$built" -p cfork --features relay
else
    built=target
    # As a release build the engine's tests try far more cases, which takes too long here.
    cargo test --no-fail-fast --locked --target "$target" -p cfork-core
    cargo test --no-fail-fast --release --locked --target "$target" -p cfork
    cargo build --release --locked --target "$target" -p cfork
fi
cfork=$PWD/$built/$target/release/cfork

# Nothing but the kernel, so that it runs on every distribution.
case $target in
*-musl)
    if readelf --program-headers --wide "$cfork" | grep INTERP; then
        echo "$cfork is not static" >&2
        exit 1
    fi
    ;;
esac

mkdir -p "$to/$name"
cp "$cfork" LICENSE-MIT LICENSE-APACHE crates/cfork/README.md "$to/$name"
if [ -n "$relay" ]; then
    cp docs/relay.md scripts/install-relay.sh "$to/$name"
fi
# On macOS `tar` would add a file `._cfork` with what the file system notes about it.
COPYFILE_DISABLE=1 tar -czf "$to/$name.tar.gz.new" -C "$to" "$name"
rm -r "${to:?}/$name"

# What is packed is another build than what was tested, so it has to do something itself. The relay
# build is tried as it is installed from the archive, and with the commands it allows the person.
try=$(mktemp -d)
git init --quiet "$try/project"
if [ -n "$relay" ]; then
    archive=$to/$name.tar.gz.new
    tar -xzf "$archive" -C "$try"
    export HOME="$try/home" XDG_DATA_HOME="$try/home/data"
    # Once from the unpacked folder, and over it from the archive, as an update would be.
    "$try/$name/install-relay.sh"
    "$try/$name/install-relay.sh" --from "$archive"
    test -L "$HOME/.local/bin/cfork-relay"
    PATH=$XDG_DATA_HOME/cfork-relay/bin:$PATH
    program=cfork-relay
else
    PATH=$(dirname "$cfork"):$PATH
    program=cfork
fi
(
    cd "$try/project"
    export XDG_CACHE_HOME="$try/project/.git/cache"
    echo one >file
    git add file
    git -c user.name=Test -c user.email=test@example.com commit --quiet --message base
    "$program" --version
    "$program" init
    "$program" doctor
    test "$("$program" check -- cat file)" = one
    "$program" eject
)
rm -rf "$try"

mv "$to/$name.tar.gz.new" "$to/$name.tar.gz"
ls -l "$to/$name.tar.gz"
