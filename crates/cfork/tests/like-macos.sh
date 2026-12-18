#!/bin/sh
# Runs the tests with Linux as much like macOS as it gets:
#
#   crates/cfork/tests/like-macos.sh                      # all
#   crates/cfork/tests/like-macos.sh --test flow shell    # with arguments for `cargo test`
#
# - CFORK_LIKE_MACOS: without /proc and leases, with one watch for the whole folder, and with a
#   `make` that goes by whole seconds.
# - A file system where capitals don't count, nor how an umlaut is written. This needs Linux 6.13
#   and leave to mount in a namespace of one's own; without it the script says so and goes on.
# - A path for temporary files that is as long as there.
#
# What it can't show: FSEvents, how terminals and signals behave, and the other sed, ps and lsof.
set -eu
cd "$(dirname "$0")/../../.."
dir=$(mktemp -d)
# Go makes its module cache read-only, and a test with Go leaves one in its home here.
trap 'chmod -R u+w "$dir" 2>/dev/null || :; rm -rf "$dir"' EXIT
long=$dir/folders/zz/zyxvpxvq6csfxvn_n0000000000000/T
mkdir -p "$long"
export CFORK_LIKE_MACOS=1
[ $# -gt 0 ] || set -- --no-fail-fast
test='cargo test -p cfork --locked "$@"'
folding='mount -t tmpfs -o casefold like-macos "$LONG" && mkdir "$LONG/a" && chattr +F "$LONG/a"'

if LONG=$long unshare --user --map-root-user --mount sh -c "$folding" 2>/dev/null; then
    # As oneself again, or nothing would be read-only.
    LONG=$long ME=$(id -u) US=$(id -g) unshare --user --map-root-user --mount sh -c "$folding
        TMPDIR=\$LONG/a exec unshare --user --map-user=\$ME --map-group=\$US sh -c '$test' sh \"\$@\"" \
        sh "$@"
else
    echo "no file system here that ignores capitals; going on without" >&2
    TMPDIR=$long sh -c "$test" sh "$@"
fi
