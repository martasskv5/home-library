#!/usr/bin/env bash
# Home Library LXC installer, in the style of the Proxmox VE community scripts.
#
# Run on the Proxmox VE host:
#   bash -c "$(curl -fsSL https://raw.githubusercontent.com/martasskv5/home-library/main/proxmox/home-library.sh)"
#
# Every setting can be preset through the var_* variables below. mode=default skips all questions.
set -Eeuo pipefail

APP="Home Library"
var_os="${var_os:-debian}" # debian | alpine
var_cpu="${var_cpu:-2}"
var_ram="${var_ram:-1024}"
var_disk="${var_disk:-4}"
var_hostname="${var_hostname:-home-library}"
var_bridge="${var_bridge:-vmbr0}"
var_net="${var_net:-dhcp}" # dhcp, or a static address such as 192.168.1.50/24
var_gateway="${var_gateway:-}"
var_vlan="${var_vlan:-}"
var_https="${var_https:-}" # yes | no; asked if empty, "no" with mode=default
var_port="${var_port:-}"   # default 8443 with HTTPS, otherwise 8080
var_ctid="${var_ctid:-}"
var_container_storage="${var_container_storage:-}"
var_template_storage="${var_template_storage:-}"
var_tags="${var_tags:-library}"
var_repo="${var_repo:-martasskv5/home-library}"
var_branch="${var_branch:-main}"
var_build="${var_build:-no}" # yes builds the newest commit instead of using a release
mode="${mode:-}"
CREATED=no

YW=$'\033[33m' BL=$'\033[36m' GN=$'\033[1;92m' BGN=$'\033[4;92m' RD=$'\033[01;31m' CL=$'\033[m'
msg_info() { printf '  %s…  %s%s\n' "$YW" "$1" "$CL"; }
msg_ok() { printf '  %s✔️  %s%s\n' "$GN" "$1" "$CL"; }
msg_error() { printf '  %s✖️  %s%s\n' "$RD" "$1" "$CL" >&2; }
fail() {
  msg_error "$1"
  exit 1
}

header_info() {
  if [[ -t 1 ]]; then clear; fi
  printf '%s' "$BL"
  cat <<'ART'
    __  __                        __    _ __
   / / / /___  ____ ___  ___     / /   (_) /_  _________ ________  __
  / /_/ / __ \/ __ `__ \/ _ \   / /   / / __ \/ ___/ __ `/ ___/ / / /
 / __  / /_/ / / / / / /  __/  / /___/ / /_/ / /  / /_/ / /  / /_/ /
/_/ /_/\____/_/ /_/ /_/\___/  /_____/_/_.___/_/   \__,_/_/   \__, /
                                                            /____/
ART
  printf '%s\n' "$CL"
}

on_exit() {
  local status=$?
  if [[ $status -eq 0 || $CREATED == no ]]; then return; fi
  msg_error "Installation failed (exit code $status)."
  if [[ $mode != default ]] && whiptail --backtitle "$APP" --title "INSTALLATION FAILED" --defaultno \
    --yesno "Remove the incomplete container $var_ctid?\n\nChoose No to keep it for troubleshooting." 11 60; then
    pct stop "$var_ctid" || true
    pct destroy "$var_ctid" --purge
    msg_ok "Removed container $var_ctid"
  else
    msg_info "Kept container $var_ctid. Inspect it with: pct enter $var_ctid"
  fi
}
trap on_exit EXIT
trap 'exit 130' INT TERM

# Cancelling any dialog ends the script.
dialog() { whiptail --backtitle "Proxmox VE Helper Script: $APP" "$@" 3>&1 1>&2 2>&3 || fail "Cancelled."; }
ask() { dialog --title "$1" --inputbox "$2" 10 62 "$3"; }

choose_storage() { # content-type title
  local -a names=() items=()
  local name type free
  while read -r name type _ _ _ free _; do
    names+=("$name")
    items+=("$name" "$(printf '%-10s %5s GB free' "$type" "$((free / 1048576))")")
  done < <(pvesm status -content "$1" -enabled 1 | awk 'NR > 1 && $3 == "active"')
  ((${#names[@]})) || fail "No active storage supports content type '$1'."
  if ((${#names[@]} == 1)) || [[ $mode == default ]]; then
    echo "${names[0]}"
  else
    dialog --title "STORAGE" --menu "$2" 16 62 6 "${items[@]}"
  fi
}

advanced_settings() {
  var_os=$(dialog --title "OPERATING SYSTEM" --default-item "$var_os" --menu "Container base system" 11 62 2 \
    debian "Debian 13" alpine "Alpine (smaller)")
  var_ctid=$(ask "CONTAINER ID" "Container ID" "$var_ctid")
  var_hostname=$(ask "HOSTNAME" "Hostname" "$var_hostname")
  var_disk=$(ask "DISK" "Disk size in GB" "$var_disk")
  var_cpu=$(ask "CPU" "CPU cores" "$var_cpu")
  var_ram=$(ask "RAM" "Memory in MB" "$var_ram")
  var_bridge=$(ask "NETWORK" "Network bridge" "$var_bridge")
  var_net=$(ask "NETWORK" "IPv4 address: dhcp, or e.g. 192.168.1.50/24" "$var_net")
  if [[ $var_net != dhcp ]]; then var_gateway=$(ask "NETWORK" "Gateway" "$var_gateway"); fi
  var_vlan=$(ask "NETWORK" "VLAN tag (empty for none)" "$var_vlan")
  var_https="" var_port=""
}

ask_https() {
  if whiptail --backtitle "Proxmox VE Helper Script: $APP" --title "HTTPS" --defaultno --yesno \
    "Phone browsers only allow the camera barcode scanner over HTTPS.\n\nWill you put an HTTPS reverse proxy in front of $APP?\n\nYes: listen on plain HTTP for the proxy.\nNo: create a self-signed certificate and listen on HTTPS. You accept a browser warning once per device." 16 68; then
    var_https=no
  else
    # 1 is the No button; 255 is Esc.
    [[ $? -eq 1 ]] || fail "Cancelled."
    var_https=yes
  fi
}

validate() {
  local value
  [[ $var_os == debian || $var_os == alpine ]] || fail "var_os must be debian or alpine."
  [[ $var_https == yes || $var_https == no ]] || fail "var_https must be yes or no."
  for value in "$var_ctid" "$var_cpu" "$var_ram" "$var_disk" "$var_port"; do
    [[ $value =~ ^[1-9][0-9]*$ ]] || fail "'$value' is not a valid number."
  done
  ((var_port >= 1024 && var_port <= 65535)) || fail "The port must be between 1024 and 65535."
  [[ -z $var_vlan || $var_vlan =~ ^[1-9][0-9]*$ ]] || fail "'$var_vlan' is not a valid VLAN tag."
  [[ $var_hostname =~ ^[A-Za-z0-9]([A-Za-z0-9.-]*[A-Za-z0-9])?$ ]] || fail "'$var_hostname' is not a valid hostname."
  if [[ $var_net != dhcp ]]; then
    [[ $var_net == */* ]] || fail "A static address needs a prefix length, e.g. 192.168.1.50/24."
    [[ -n $var_gateway ]] || fail "A static address needs a gateway."
  fi
  if pct status "$var_ctid" &>/dev/null || qm status "$var_ctid" &>/dev/null; then
    fail "ID $var_ctid is already in use."
  fi
}

find_template() {
  local pattern="debian-13-standard"
  if [[ $var_os == alpine ]]; then pattern="alpine-[0-9.]+-default"; fi
  pveam available --section system | awk '{ print $2 }' |
    grep -E "^${pattern}_.*_${ARCH}\.tar\." | sort -V | tail -n 1
}

create_container() {
  local net="name=eth0,bridge=$var_bridge,ip=$var_net" template
  if [[ $var_net != dhcp ]]; then net+=",gw=$var_gateway"; fi
  if [[ -n $var_vlan ]]; then net+=",tag=$var_vlan"; fi

  msg_info "Finding the newest $var_os template"
  pveam update >/dev/null || msg_info "Could not refresh the template list, using the cached one"
  template=$(find_template) || fail "No $var_os template found for $ARCH."
  if ! pveam list "$var_template_storage" | grep -F "$template" >/dev/null; then
    msg_info "Downloading $template"
    pveam download "$var_template_storage" "$template" >/dev/null
  fi
  msg_ok "Template $template is ready"

  msg_info "Creating container $var_ctid"
  pct create "$var_ctid" "$var_template_storage:vztmpl/$template" \
    --hostname "$var_hostname" --arch "$ARCH" --ostype "$var_os" \
    --cores "$var_cpu" --memory "$var_ram" --swap 512 \
    --rootfs "$var_container_storage:$var_disk" --net0 "$net" \
    --unprivileged 1 --features nesting=1 --onboot 1 --tags "$var_tags" >/dev/null
  CREATED=yes
  pct start "$var_ctid"
  msg_ok "Created and started container $var_ctid"
}

in_ct() { pct exec "$var_ctid" -- "$@"; }

wait_for_network() {
  msg_info "Waiting for the network"
  for _ in {1..30}; do
    if in_ct /bin/sh -c 'getent hosts github.com' &>/dev/null; then
      msg_ok "Network is up"
      return
    fi
    sleep 2
  done
  fail "The container has no network or DNS after 60 seconds."
}

install_app() {
  local prepare="apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends ca-certificates curl"
  if [[ $var_os == alpine ]]; then prepare="apk add --no-cache bash ca-certificates curl"; fi
  msg_info "Preparing the container"
  in_ct /bin/sh -c "export LC_ALL=C; $prepare" >/dev/null
  in_ct curl -fsSL --retry 3 "https://github.com/$var_repo/raw/$var_branch/proxmox/install.sh" -o /root/install.sh
  msg_ok "Prepared the container"
  in_ct /usr/bin/env HTTPS="$var_https" PORT="$var_port" BUILD="$var_build" REPO="$var_repo" \
    BRANCH="$var_branch" bash /root/install.sh
  in_ct rm -f /root/install.sh
}

# Shown in the Notes panel of the container's Summary page (Markdown).
set_notes() { # url
  local restart="systemctl restart home-library" logs="journalctl -u home-library"
  if [[ $var_os == alpine ]]; then
    restart="rc-service home-library restart" logs="tail /var/log/home-library.log"
  fi
  pct set "$var_ctid" --description "# 📚 $APP

**Open:** [$1]($1)

**Source:** [github.com/$var_repo](https://github.com/$var_repo)

| | |
|---|---|
| Update | \`update\` |
| Restart | \`$restart\` |
| Logs | \`$logs\` |
| Configuration | \`/etc/home-library/env\` |
| Database backup | \`su postgres -s /bin/sh -c 'pg_dump homelibrary' > backup.sql\` |

Run commands inside the container: \`pct enter $var_ctid\`
" >/dev/null || msg_error "Could not set the container notes."
}

show_result() {
  local ip url scheme=http
  if [[ $var_https == yes ]]; then scheme=https; fi
  ip=$(in_ct ip -4 -o addr show dev eth0 | awk '{ sub(/\/.*/, "", $4); print $4; exit }')
  url=$scheme://$ip:$var_port
  set_notes "$url"
  printf '\n  %s%s is ready:%s\n  %s%s%s\n\n' "$GN" "$APP" "$CL" "$BGN" "$url" "$CL"
  if [[ $var_https == yes ]]; then
    echo "  The certificate is self-signed: accept the browser warning once on each device."
  else
    echo "  Put your HTTPS reverse proxy in front of it to use the camera scanner on a phone."
  fi
  echo "  Update later by running 'update' in the container (pct enter $var_ctid)."
}

header_info
if [[ -f /etc/home-library/env ]] && ! command -v pveversion >/dev/null; then
  exec /usr/bin/update # started inside an existing container
fi
[[ $EUID -eq 0 ]] || fail "Run this as root on the Proxmox VE host."
command -v pveversion >/dev/null || fail "This is not a Proxmox VE host."
ARCH=$(dpkg --print-architecture)
var_ctid="${var_ctid:-$(pvesh get /cluster/nextid)}"

if [[ -z $mode ]]; then
  mode=$(dialog --title "$APP LXC" --menu "This creates a new LXC container without Docker." 13 62 3 \
    debian "Default settings, Debian 13" alpine "Default settings, Alpine (smaller)" \
    advanced "Advanced settings")
  if [[ $mode != advanced ]]; then var_os=$mode; fi
fi
if [[ $mode == advanced ]]; then advanced_settings; fi
if [[ -z $var_https ]]; then
  if [[ $mode == default ]]; then var_https=no; else ask_https; fi
fi
if [[ -z $var_port ]]; then
  if [[ $var_https == yes ]]; then var_port=8443; else var_port=8080; fi
  if [[ $mode == advanced ]]; then var_port=$(ask "PORT" "Listen port (1024-65535)" "$var_port"); fi
fi
validate
var_template_storage="${var_template_storage:-$(choose_storage vztmpl "Storage for the container template")}"
var_container_storage="${var_container_storage:-$(choose_storage rootdir "Storage for the container disk")}"

printf '  %sOS:%s %s  %sID:%s %s  %sCPU:%s %s  %sRAM:%s %s MB  %sDisk:%s %s GB  %sHTTPS:%s %s  %sPort:%s %s\n\n' \
  "$BL" "$CL" "$var_os" "$BL" "$CL" "$var_ctid" "$BL" "$CL" "$var_cpu" "$BL" "$CL" "$var_ram" \
  "$BL" "$CL" "$var_disk" "$BL" "$CL" "$var_https" "$BL" "$CL" "$var_port"
create_container
wait_for_network
install_app
show_result
