#!/usr/bin/env bash
# Installs or updates Home Library inside a Debian or Alpine container, without Docker.
#
# Installs the binary from the newest GitHub release. If there is no release yet, or with BUILD=yes,
# it builds the newest commit of BRANCH from source instead. Normally started by
# proxmox/home-library.sh (install) or by the `update` command it creates (update).
#
#   BUILD=yes   build from source instead of using a release (default: no)
#   HTTPS=yes   listen on HTTPS with a self-signed certificate (default: no)
#   PORT=8443   listen port, 1024-65535 (default: 8443 with HTTPS, otherwise 8080)
#
# HTTPS and PORT are only read on first install; afterwards edit /etc/home-library/env.
set -Eeuo pipefail
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
export LC_ALL=C

GITHUB=${GITHUB:-https://github.com}
REPO=${REPO:-martasskv5/home-library}
BRANCH=${BRANCH:-main}
BUILD=${BUILD:-no}
RUST_VERSION=1.90.0
APP_USER=homelibrary # also the PostgreSQL role and database, so peer authentication just works
BIN=/usr/local/bin/home-library
CONF=/etc/home-library
COVERS=/var/lib/home-library/covers
VERSION_FILE=$CONF/version
LOG=/var/log/home-library-install.log
WORK=""

if [[ -t 1 ]]; then
  YW=$'\033[33m' GN=$'\033[1;92m' RD=$'\033[01;31m' CL=$'\033[m' BFR=$'\r\033[K'
else
  YW="" GN="" RD="" CL="" BFR=""
fi
msg_ok() { printf '%s  %s✔️  %s%s\n' "$BFR" "$GN" "$1" "$CL"; }
msg_error() { printf '%s  %s✖️  %s%s\n' "$BFR" "$RD" "$1" "$CL" >&2; }

fail() {
  msg_error "$1"
  exit 1
}

# run "message" command...: log the output, show a spinner, print the log's end on failure.
run() {
  local message=$1 pid frame=0 frames='|/-\'
  shift
  ("$@") >>"$LOG" 2>&1 &
  pid=$!
  if [[ -t 1 ]]; then
    while kill -0 "$pid" 2>/dev/null; do
      printf '%s  %s%s  %s%s' "$BFR" "$YW" "${frames:frame++%4:1}" "$message" "$CL"
      sleep 0.2
    done
  else
    printf '  ... %s\n' "$message"
  fi
  if ! wait "$pid"; then
    msg_error "$message failed. Last lines of $LOG:"
    tail -n 25 "$LOG" >&2
    exit 1
  fi
  msg_ok "$message"
}

cleanup() {
  if [[ -n $WORK ]]; then rm -rf -- "$WORK"; fi
}
trap cleanup EXIT

as_postgres() { (cd / && su postgres -s /bin/sh -c "$1"); }

install_packages_debian() {
  export DEBIAN_FRONTEND=noninteractive
  apt-get update
  apt-get install -y --no-install-recommends \
    ca-certificates curl iproute2 openssl postgresql zbar-tools
  if [[ $VERSION != v* ]]; then
    apt-get install -y --no-install-recommends build-essential git
  fi
  apt-get clean
}

install_packages_alpine() {
  # postgresql17 is pinned so that `apk upgrade` never crosses a major version, which would need a
  # manual pg_upgrade.
  apk add --no-cache bash ca-certificates curl openssl postgresql17 zbar
  if [[ $VERSION != v* ]]; then apk add --no-cache build-base git; fi
}

# The toolchain lives in the work directory and is removed again afterwards.
install_rust() {
  curl -fsSL https://sh.rustup.rs -o "$WORK/rustup-init.sh"
  sh "$WORK/rustup-init.sh" -y --no-modify-path --profile minimal --default-toolchain "$RUST_VERSION"
}

build() {
  git clone --quiet --depth 1 --branch "$BRANCH" "$GITHUB/$REPO.git" "$WORK/src"
  cd "$WORK/src"
  "$CARGO_HOME/bin/cargo" build --release --locked
  mv target/release/home-library "$WORK/home-library"
}

download() {
  local asset
  asset=home-library-$(uname -m)-linux
  cd "$WORK"
  curl -fsSL --retry 3 --remote-name-all \
    "$GITHUB/$REPO/releases/download/$VERSION/$asset" \
    "$GITHUB/$REPO/releases/download/$VERSION/$asset.sha256"
  sha256sum -c "$asset.sha256"
  mv "$asset" home-library
}

# Tag of the newest release; empty if there is none. /releases/latest redirects to its page.
latest_release() {
  local url
  url=$(curl -fsS --retry 3 -o /dev/null -w '%{redirect_url}' "$GITHUB/$REPO/releases/latest") || return 1
  if [[ $url == */releases/tag/v* ]]; then echo "${url##*/}"; fi
}

latest_commit() {
  # The git protocol's ref listing, so that git is not needed just to check for updates.
  curl -fsS --retry 3 "$GITHUB/$REPO.git/info/refs?service=git-upload-pack" |
    tr -d '\0' | sed -n "s|^....\([0-9a-f]\{40\}\) refs/heads/$BRANCH\$|\1|p"
}

service_ctl() { # start|stop|restart service
  if [[ $OS == alpine ]]; then rc-service "$2" "$1"; else systemctl "$1" "$2"; fi
}

start_postgres() {
  if [[ $OS == alpine ]]; then
    rc-update add postgresql default
    rc-service postgresql status || rc-service postgresql start
  else
    systemctl enable --now postgresql
  fi
  for _ in {1..30}; do
    if as_postgres "psql -tAc 'SELECT 1'"; then return 0; fi
    sleep 1
  done
  return 1
}

create_user() {
  if id "$APP_USER"; then return 0; fi
  if [[ $OS == alpine ]]; then
    addgroup -S "$APP_USER"
    adduser -S -D -H -h /nonexistent -s /sbin/nologin -G "$APP_USER" "$APP_USER"
  else
    useradd --system --user-group --no-create-home --home-dir /nonexistent \
      --shell /usr/sbin/nologin "$APP_USER"
  fi
}

create_database() {
  if [[ -z $(as_postgres "psql -tAc \"SELECT 1 FROM pg_roles WHERE rolname='$APP_USER'\"") ]]; then
    as_postgres "createuser $APP_USER"
  fi
  if [[ -z $(as_postgres "psql -tAc \"SELECT 1 FROM pg_database WHERE datname='$APP_USER'\"") ]]; then
    # ICU gives correct case-insensitive search and sorting of č, š, ž... on both glibc and musl.
    as_postgres "createdb --owner=$APP_USER --template=template0 --encoding=UTF8 \
      --locale=C --locale-provider=icu --icu-locale=und $APP_USER"
  fi
}

# Self-signed, only meant to give phone browsers the secure context that camera access requires.
create_certificate() {
  local host san ip
  host=$(hostname)
  san="DNS:$host,DNS:localhost,IP:127.0.0.1"
  for ip in $(ip -4 -o addr show scope global | awk '{ sub(/\/.*/, "", $4); print $4 }'); do
    san="$san,IP:$ip"
  done
  mkdir -p "$CONF/tls"
  cat >"$WORK/openssl.cnf" <<CNF
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
O = Home Library self-signed
CN = $host
[ext]
basicConstraints = critical,CA:FALSE
keyUsage = critical,digitalSignature
extendedKeyUsage = serverAuth
subjectAltName = $san
CNF
  # 825 days is the longest validity Apple devices accept.
  (umask 077 && openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 825 \
    -config "$WORK/openssl.cnf" -keyout "$CONF/tls/server.key" -out "$CONF/tls/server.crt")
  chown "root:$APP_USER" "$CONF/tls/server.key" "$CONF/tls/server.crt"
  chmod 640 "$CONF/tls/server.key"
  chmod 644 "$CONF/tls/server.crt"
}

# Renew only our own certificate, never one the user put in its place.
certificate_needs_renewal() {
  local cert=$CONF/tls/server.crt
  [[ -f $cert ]] || return 1
  openssl x509 -in "$cert" -noout -issuer | grep "Home Library self-signed" >/dev/null || return 1
  ! openssl x509 -in "$cert" -noout -checkend $((60 * 86400)) >/dev/null
}

write_config() {
  local pg_port
  # Debian picks another port if 5432 is taken, and the socket name contains it.
  pg_port=$(as_postgres "psql -tAc 'SHOW port'")
  mkdir -p "$CONF"
  {
    echo "PORT=$PORT"
    echo "# Unix socket with peer authentication: no password needed."
    echo "DATABASE_URL=postgresql://$APP_USER@%2Frun%2Fpostgresql:$pg_port/$APP_USER"
    if [[ $HTTPS == yes ]]; then
      echo "TLS_CERT=$CONF/tls/server.crt"
      echo "TLS_KEY=$CONF/tls/server.key"
    fi
  } >"$CONF/env"
  chown "root:$APP_USER" "$CONF/env"
  chmod 640 "$CONF/env"
}

# Also runs on updates: installations from before covers were saved lack the setting.
prepare_covers() {
  if grep '^COVERS_DIR=' "$CONF/env"; then return 0; fi
  mkdir -p "$COVERS"
  chown "$APP_USER:$APP_USER" "${COVERS%/*}" "$COVERS"
  chmod 750 "${COVERS%/*}" "$COVERS"
  # The leading newline guards against a hand-edited file without one at its end.
  printf '\nCOVERS_DIR=%s\n' "$COVERS" >>"$CONF/env"
}

write_service() {
  if [[ $OS == alpine ]]; then
    cat >/etc/init.d/home-library <<RC
#!/sbin/openrc-run
name="Home Library"
supervisor=supervise-daemon
command=$BIN
command_user=$APP_USER:$APP_USER
output_log=/var/log/home-library.log
error_log=/var/log/home-library.log
respawn_delay=5
respawn_max=0

set -a
. $CONF/env
set +a

depend() {
	need net
	use postgresql
	after postgresql
}

start_pre() {
	checkpath -f -o $APP_USER:$APP_USER -m 0640 /var/log/home-library.log
}
RC
    chmod 755 /etc/init.d/home-library
    rc-update add home-library default
  else
    cat >/etc/systemd/system/home-library.service <<UNIT
[Unit]
Description=Home Library
After=network-online.target postgresql.service
Wants=network-online.target postgresql.service

[Service]
User=$APP_USER
Group=$APP_USER
EnvironmentFile=$CONF/env
ExecStart=$BIN
Restart=always
RestartSec=5
NoNewPrivileges=true

[Install]
WantedBy=multi-user.target
UNIT
    systemctl daemon-reload
    systemctl enable home-library
  fi
}

write_update_command() {
  cat >/usr/bin/update <<UPDATE
#!/usr/bin/env bash
# Update Home Library to the newest release. BUILD=yes update builds the newest commit instead.
set -euo pipefail
export GITHUB=$(printf %q "$GITHUB") REPO=$(printf %q "$REPO") BRANCH=$(printf %q "$BRANCH")
script=\$(curl -fsSL --retry 3 "\$GITHUB/\$REPO/raw/\$BRANCH/proxmox/install.sh")
bash -c "\$script"
UPDATE
  chmod 755 /usr/bin/update
}

healthy() {
  local scheme=http port
  port=$(sed -n 's/^PORT=//p' "$CONF/env")
  if grep '^TLS_CERT=' "$CONF/env" >/dev/null; then scheme=https; fi
  for _ in {1..30}; do
    if curl -fsk --max-time 3 "$scheme://127.0.0.1:$port/healthz"; then return 0; fi
    sleep 1
  done
  return 1
}

# Swap the binary, and go back to the previous one if the new version does not come up.
deploy() {
  if [[ -f $BIN ]]; then cp -p "$BIN" "$BIN.old"; fi
  install -m 755 "$WORK/home-library" "$BIN.new"
  mv "$BIN.new" "$BIN"
  service_ctl restart home-library
  if healthy; then
    rm -f "$BIN.old"
    return 0
  fi
  if [[ $OS == alpine ]]; then
    tail -n 15 /var/log/home-library.log
  else
    journalctl -u home-library -n 15 --no-pager
  fi
  if [[ -f $BIN.old ]]; then
    echo "The new version did not start; restoring the previous one."
    mv "$BIN.old" "$BIN"
    service_ctl restart home-library
  fi
  return 1
}

[[ $EUID -eq 0 ]] || fail "Run this as root."
if [[ -f /etc/alpine-release ]]; then
  OS=alpine
elif [[ -f /etc/debian_version ]]; then
  OS=debian
else
  fail "Only Debian and Alpine are supported."
fi

FIRST_INSTALL=no
if [[ ! -f $CONF/env ]]; then
  FIRST_INSTALL=yes
  HTTPS=${HTTPS:-no}
  [[ $HTTPS == yes || $HTTPS == no ]] || fail "HTTPS must be yes or no."
  if [[ $HTTPS == yes ]]; then PORT=${PORT:-8443}; else PORT=${PORT:-8080}; fi
  [[ $PORT =~ ^[0-9]{4,5}$ ]] && ((10#$PORT >= 1024 && 10#$PORT <= 65535)) ||
    fail "PORT must be between 1024 and 65535."
fi

: >"$LOG"
# Not /tmp: it is a RAM-backed tmpfs on Debian 13 and a source build needs over a gigabyte.
WORK=$(mktemp -d /var/tmp/home-library-build.XXXXXX)
export CARGO_HOME=$WORK/cargo RUSTUP_HOME=$WORK/rustup

if [[ $FIRST_INSTALL == no ]] && certificate_needs_renewal; then
  run "Renewing the self-signed certificate" create_certificate
  run "Restarting Home Library" service_ctl restart home-library
fi

VERSION=""
if [[ $BUILD != yes ]]; then
  VERSION=$(latest_release) || fail "Could not check $GITHUB/$REPO for releases."
fi
if [[ -z $VERSION ]]; then
  VERSION=$(latest_commit) || fail "Could not reach $GITHUB/$REPO."
  [[ -n $VERSION ]] || fail "Branch $BRANCH was not found in $GITHUB/$REPO."
fi
if [[ $VERSION == v* ]]; then LABEL=$VERSION; else LABEL=${VERSION:0:7}; fi
if [[ -x $BIN && -f $VERSION_FILE && $(<"$VERSION_FILE") == "$VERSION" ]]; then
  msg_ok "Home Library is already up to date ($LABEL)"
  exit 0
fi

run "Installing packages" "install_packages_$OS"
if [[ $VERSION == v* ]]; then
  run "Downloading Home Library $LABEL" download
else
  run "Installing the Rust $RUST_VERSION toolchain (temporary)" install_rust
  run "Building Home Library from source (this takes several minutes)" build
fi
run "Creating the service user" create_user
run "Starting PostgreSQL" start_postgres
run "Creating the database" create_database
if [[ $FIRST_INSTALL == yes ]]; then
  if [[ $HTTPS == yes ]]; then run "Creating a self-signed certificate" create_certificate; fi
  run "Writing the configuration" write_config
fi
run "Preparing the cover directory" prepare_covers
run "Creating the service" write_service
run "Starting Home Library" deploy
run "Creating the update command" write_update_command
echo "$VERSION" >"$VERSION_FILE"
msg_ok "Home Library $LABEL is running"
