#!/bin/sh
# Installs the relay build of cfork (see docs/relay.md) beside the ordinary one, as `cfork-relay`:
#
#   scripts/install-relay.sh                                         # builds it from this source
#   scripts/install-relay.sh <folder>                                # builds it from that source
#   scripts/install-relay.sh --from cfork-relay-linux-x86_64.tar.gz  # takes it from a release
#
# A release archive has this script in it, too: unpacked, it installs the `cfork` beside it.
set -eu
here=$(dirname "$0")
home=${XDG_DATA_HOME:-$HOME/.local/share}/cfork-relay
unpacked=
trap 'if [ -n "$unpacked" ]; then rm -rf "$unpacked"; fi' EXIT
if [ "${1-}" = --from ]; then
    if [ $# -ne 2 ]; then
        echo "usage: $0 --from <release archive, or the folder unpacked from it>" >&2
        exit 2
    fi
    built=$2/cfork
    if [ -f "$2" ]; then
        unpacked=$(mktemp -d)
        tar -xzf "$2" -C "$unpacked"
        for built in "$unpacked"/*/cfork "$unpacked"/cfork; do
            [ ! -f "$built" ] || break
        done
    fi
elif [ $# -eq 0 ] && [ -f "$here/cfork" ]; then
    built=$here/cfork
else
    cd "${1:-$here/..}"
    cargo build --release --locked -p cfork --features relay --target-dir target/relay
    built=target/relay/release/cfork
fi
if [ ! -f "$built" ]; then
    echo "no cfork in ${2:-$here}" >&2
    exit 1
fi
# Also refuses the ordinary build, and one for another computer.
case $("$built" --version 2>/dev/null || :) in
*-relay) ;;
*)
    echo "$built is not the relay build of cfork for this computer" >&2
    exit 1
    ;;
esac
mkdir -p "$home/bin" "$HOME/.local/bin"
# In place in one step: a daemon may be running it. Agents have this folder on their PATH. They are
# told to call it `cfork-relay`, and `cfork` is this one for them, too.
cp "$built" "$home/bin/cfork.new"
chmod 755 "$home/bin/cfork.new"
mv "$home/bin/cfork.new" "$home/bin/cfork"
ln -sfn cfork "$home/bin/cfork-relay"
ln -sfn "$home/bin/cfork" "$HOME/.local/bin/cfork-relay"
echo "cfork-relay is $("$home/bin/cfork" --version), in $home/bin"
