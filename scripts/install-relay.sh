#!/bin/sh
# Builds the relay build of cfork (see docs/relay.md) and installs it beside the ordinary one, as
# `cfork-relay`. Given a source folder, it builds that one instead of this.
set -eu
source=${1:-$(dirname "$0")/..}
cd "$source"
home=${XDG_DATA_HOME:-$HOME/.local/share}/cfork-relay
cargo build --release --locked -p cfork --features relay --target-dir target/relay
mkdir -p "$home/bin" "$HOME/.local/bin"
# In place in one step: a daemon may be running it. Agents have this folder on their PATH. They are
# told to call it `cfork-relay`, and `cfork` is this one for them, too.
cp target/relay/release/cfork "$home/bin/cfork.new"
mv "$home/bin/cfork.new" "$home/bin/cfork"
ln -sfn cfork "$home/bin/cfork-relay"
ln -sfn "$home/bin/cfork" "$HOME/.local/bin/cfork-relay"
echo "cfork-relay is $("$home/bin/cfork" --version), in $home/bin"
