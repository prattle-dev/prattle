#!/bin/sh
# Glama (glama.ai/mcp/servers/prattle-dev/prattle) builds a server from this repository and checks that it starts
# and lists its tools. This is its build step, run as root from the repository's root in Glama's Debian image,
# which has Node.js: it adds PostgreSQL and Rust, builds prattle-server, and removes the build tools. start.sh is
# the command Glama runs.
set -eu
export DEBIAN_FRONTEND=noninteractive
# start.sh makes a database for each run, so the package's default cluster isn't needed.
mkdir -p /etc/postgresql-common/createcluster.d
echo 'create_main_cluster = false' > /etc/postgresql-common/createcluster.d/glama.conf
apt-get update
apt-get install -y --no-install-recommends ca-certificates curl gcc libc6-dev postgresql
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none
(cd web && PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD=1 npm ci && npm run build)
# The fast profile skips link-time optimization, which takes most of a release build's time and memory.
"$HOME/.cargo/bin/cargo" build --locked --profile fast -p prattle-server
install -m 0755 target/fast/prattle-server /usr/local/bin/prattle-server
rm -rf target web/node_modules "$HOME/.cargo" "$HOME/.rustup" /var/lib/apt/lists/*
