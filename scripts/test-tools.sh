#!/usr/bin/env bash
# The programs the tests need beside the server, for running them on your own machine (and in CI).
# Linux and macOS, x86_64 and arm64; works in bash 3.2.
#
#   scripts/test-tools.sh fetch <dir>
#     Downloads PostgreSQL 17.12.0 (theseus-rs/postgresql-binaries' build, made from PostgreSQL's source with SLSA
#     provenance attestations) and VersityGW 1.11.0 (the S3 stand-in) for this machine into <dir>, checks each archive
#     against its SHA-256 below, and prints PRATTLE_TEST_PG_BIN and PRATTLE_TEST_S3_BIN, which
#     test/pg.ts and test/s3.ts read. Skips what <dir> already holds. On Linux in CI it also generates
#     the en_US.UTF-8 locale the test clusters use, if it's missing.
#   scripts/test-tools.sh postgres <dir>
#     Starts a Postgres 17 cluster in <dir> from PRATTLE_TEST_PG_BIN for the server's own tests
#     (cargo test): 127.0.0.1 on a free port, TLS on with a throwaway CA, and the login prattle_master
#     made like a managed Postgres's master user, not a superuser. Prints PRATTLE_TEST_DATABASE_URL,
#     PRATTLE_TEST_SSLROOTCERT and PRATTLE_TEST_OTHER_CA (a CA that signed nothing).
#   scripts/test-tools.sh stop <dir>
#     Stops that cluster and deletes <dir>.
#
# The settings print as export lines for eval; in GitHub Actions they also go to $GITHUB_ENV, so later
# steps have them. Locally:
#   eval "$(scripts/test-tools.sh fetch ~/.cache/prattle-test-tools)"
#   eval "$(scripts/test-tools.sh postgres ~/.cache/prattle-test-pg)"   (then cargo test at the repository root)
set -euo pipefail

PG_VERSION=17.12.0
S3_VERSION=1.11.0

say() { printf '%s\n' "$*" >&2; }
die() {
  say "$*"
  exit 1
}
usage() { die "Usage: test-tools.sh fetch <dir> | postgres <dir> | stop <dir>"; }

# export NAME=value on stdout, for eval; NAME=value into $GITHUB_ENV in GitHub Actions.
setting() {
  printf 'export %s=%q\n' "$1" "$2"
  [ -z "${GITHUB_ENV:-}" ] || printf '%s=%s\n' "$1" "$2" >> "$GITHUB_ENV"
}

sha256() {
  if command -v sha256sum > /dev/null; then sha256sum "$1" | cut -d' ' -f1; else shasum -a 256 "$1" | cut -d' ' -f1; fi
}

# Downloads $1 to $2 and checks it against the SHA-256 $3.
download() {
  local got
  say "Downloading $1"
  curl -fsSL --retry 3 -o "$2" "$1"
  got=$(sha256 "$2")
  if [ "$got" != "$3" ]; then
    rm -f "$2"
    die "$1 has SHA-256 $got, not the pinned $3."
  fi
}

# The archives for this machine. Postgres's SHA-256s are its release's .sha256 files; VersityGW's are its
# release's checksums.txt, which match GitHub's digests for the assets (read Nov 22, 2026).
pick() {
  case "$(uname -s)-$(uname -m)" in
    Linux-x86_64)
      pg_target=x86_64-unknown-linux-gnu pg_sha=af316b6e42266ec0a153bdc9194e0b1b5f12c9ce4f0b13d9a96dfca77d9aaecc
      s3_name=Linux_x86_64 s3_sha=1f075c9dc92fef232f5b3c7465711ddc5e1b062b2b6df4a3bd246a4be5b35b52
      ;;
    Linux-aarch64 | Linux-arm64)
      pg_target=aarch64-unknown-linux-gnu pg_sha=9b3ca376cbdecb297711f9b09bfe834ae0f7c231042de58b7cb4bb2c0a526301
      s3_name=Linux_arm64 s3_sha=8bd88019511c288de3ce2e5f0efb86f4092a98f7067371a1a8fa461ec0cc161b
      ;;
    Darwin-arm64)
      pg_target=aarch64-apple-darwin pg_sha=2f752033b208f9a6a12ef64a9ee23bf19149cff160841980db1e221bf7d24809
      s3_name=Darwin_arm64 s3_sha=678555913e0eb574f38d1daef36fcc584392e9ae2bb966ee6d3d6bbab1e14c31
      ;;
    Darwin-x86_64)
      pg_target=x86_64-apple-darwin pg_sha=34ba0eca0f15776b4ab9a07b2decc6fb0b1910a57870ad7d7dacb7399b43c9bd
      s3_name=Darwin_x86_64 s3_sha=1a2b405a3c2e4d771510d528c2b1ea364d382b2afe1e3b08f0295a16613a6674
      ;;
    *) die "No pinned PostgreSQL and VersityGW for $(uname -s) $(uname -m)." ;;
  esac
}

fetch() {
  local dir=${1:-} pg s3 tmp
  [ -n "$dir" ] || usage
  pick
  mkdir -p "$dir"
  dir=$(cd "$dir" && pwd)
  pg="$dir/postgresql-$PG_VERSION-$pg_target"
  s3="$dir/versitygw_v${S3_VERSION}_$s3_name"
  # Each is unpacked under a temporary name and renamed once complete, so an interrupted run leaves
  # nothing that looks finished.
  if [ ! -x "$pg/bin/initdb" ]; then
    tmp=$(mktemp -d "$dir/.partial-XXXXXX")
    download "https://github.com/theseus-rs/postgresql-binaries/releases/download/$PG_VERSION/postgresql-$PG_VERSION-$pg_target.tar.gz" "$tmp/pg.tar.gz" "$pg_sha"
    tar -xzf "$tmp/pg.tar.gz" -C "$tmp"
    rm -rf "$pg"
    mv "$tmp/postgresql-$PG_VERSION-$pg_target" "$pg"
    rm -rf "$tmp"
  fi
  if [ ! -x "$s3/versitygw" ]; then
    tmp=$(mktemp -d "$dir/.partial-XXXXXX")
    download "https://github.com/versity/versitygw/releases/download/v$S3_VERSION/versitygw_v${S3_VERSION}_$s3_name.tar.gz" "$tmp/s3.tar.gz" "$s3_sha"
    tar -xzf "$tmp/s3.tar.gz" -C "$tmp"
    rm -rf "$s3"
    mv "$tmp/versitygw_v${S3_VERSION}_$s3_name" "$s3"
    rm -rf "$tmp"
  fi
  "$pg/bin/postgres" --version >&2
  "$s3/versitygw" --version >&2
  # initdb needs the locale test/pg.ts and this script ask for; GitHub's Ubuntu images may lack it.
  if [ "$(uname -s)" = Linux ] && ! locale -a 2> /dev/null | grep -qix 'en_US\.utf-\?8'; then
    [ -n "${CI:-}" ] || die "This machine has no en_US.UTF-8 locale, which initdb needs: sudo locale-gen en_US.UTF-8"
    say "Generating the en_US.UTF-8 locale."
    sudo locale-gen en_US.UTF-8 > /dev/null
  fi
  setting PRATTLE_TEST_PG_BIN "$pg/bin"
  setting PRATTLE_TEST_S3_BIN "$s3/versitygw"
}

postgres() {
  local dir=${1:-} bin=${PRATTLE_TEST_PG_BIN:-} port
  [ -n "$dir" ] || usage
  [ -x "$bin/pg_ctl" ] || die "Set PRATTLE_TEST_PG_BIN to the folder with initdb and pg_ctl (test-tools.sh fetch prints it)."
  [ ! -e "$dir" ] || die "$dir already exists; stop the cluster there first (test-tools.sh stop $dir)."
  mkdir -p "$dir"
  dir=$(cd "$dir" && pwd)
  # Its own sections only, so neither OpenSSL's nor LibreSSL's default configuration adds anything.
  cat > "$dir/tls.cnf" << 'EOF'
[req]
distinguished_name = dn
prompt = no
[dn]
CN = Prattle test
[ca]
basicConstraints = critical,CA:TRUE
keyUsage = critical,keyCertSign,cRLSign
subjectKeyIdentifier = hash
[server]
basicConstraints = critical,CA:FALSE
keyUsage = critical,digitalSignature,keyEncipherment
extendedKeyUsage = serverAuth
subjectAltName = DNS:localhost,IP:127.0.0.1
EOF
  (
    cd "$dir"
    for ca in ca other; do
      openssl req -x509 -config tls.cnf -extensions ca -newkey rsa:2048 -nodes -days 2 -subj "/CN=Prattle test $ca" -keyout "$ca.key" -out "$ca.pem" 2> /dev/null
    done
    openssl req -new -config tls.cnf -newkey rsa:2048 -nodes -subj /CN=localhost -keyout server.key -out server.csr 2> /dev/null
    openssl x509 -req -in server.csr -CA ca.pem -CAkey ca.key -set_serial "0x$(openssl rand -hex 8)" -days 2 -extfile tls.cnf -extensions server -out server.pem 2> /dev/null
    chmod 600 server.key
  ) || die "openssl couldn't make the test certificates."
  "$bin/initdb" -D "$dir/data" --auth=trust --username=postgres --encoding=UTF8 --locale=en_US.UTF-8 --no-sync --no-instructions > "$dir/initdb.log" 2>&1 ||
    die "initdb failed: $(cat "$dir/initdb.log")"
  port=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
  # TCP only (a socket path can be too long on macOS); fsync off, since the data is thrown away.
  "$bin/pg_ctl" -D "$dir/data" -l "$dir/pg.log" -w -t 60 start -o "-p $port -c listen_addresses=127.0.0.1 -c unix_socket_directories='' -c fsync=off -c synchronous_commit=off -c full_page_writes=off -c ssl=on -c ssl_cert_file=$dir/server.pem -c ssl_key_file=$dir/server.key" > /dev/null ||
    die "Postgres didn't start: $(tail -20 "$dir/pg.log")"
  # Like RDS's master user: not a superuser, so row-level security and grants apply as on RDS.
  "$bin/psql" -h 127.0.0.1 -p "$port" -U postgres -d postgres -X -q -v ON_ERROR_STOP=1 \
    -c "CREATE ROLE prattle_master LOGIN NOSUPERUSER CREATEROLE CREATEDB" -c "CREATE DATABASE prattle OWNER prattle_master"
  say "Postgres $PG_VERSION is on 127.0.0.1:$port, with TLS; its folder is $dir."
  setting PRATTLE_TEST_DATABASE_URL "postgres://prattle_master@127.0.0.1:$port/prattle?sslmode=disable"
  setting PRATTLE_TEST_SSLROOTCERT "$dir/ca.pem"
  setting PRATTLE_TEST_OTHER_CA "$dir/other.pem"
}

stop() {
  local dir=${1:-}
  [ -n "$dir" ] || usage
  [ -d "$dir" ] || return 0
  if [ -f "$dir/data/postmaster.pid" ]; then
    [ -x "${PRATTLE_TEST_PG_BIN:-}/pg_ctl" ] || die "Set PRATTLE_TEST_PG_BIN to stop the cluster in $dir."
    "$PRATTLE_TEST_PG_BIN/pg_ctl" -D "$dir/data" -m fast -w stop > /dev/null
  fi
  rm -rf "$dir"
}

case ${1:-} in
  fetch | postgres | stop) "$1" "${2:-}" ;;
  *) usage ;;
esac
