#!/bin/sh
set -u
DIR=/etc/serve-mesh
CONF=$DIR/config.json
STATUS=$DIR/status.json
IF=serve-mesh
SOCK=/var/run/docker.sock
TMP=/tmp/serve-mesh
WGCONF=/etc/wireguard/serve-mesh.conf
IMAGE=$(printenv SERVE_MESH_IMAGE || echo serve-mesh:latest)
MODE=kernel
ERR=""
LAST=""
IPT=iptables-nft
umask 077
mkdir -p $TMP

log() { echo "[serve-mesh] $*"; }

# Docker uses either iptables flavour; the rules must go where Docker's own rules are.
pick_backend() {
  if iptables-nft -t nat -S DOCKER >/dev/null 2>&1 || iptables-nft -t filter -S DOCKER-USER >/dev/null 2>&1; then IPT=iptables-nft
  elif iptables-legacy -t nat -S DOCKER >/dev/null 2>&1 || iptables-legacy -t filter -S DOCKER-USER >/dev/null 2>&1; then IPT=iptables-legacy
  else IPT=iptables-nft; fi
}

ensure_iface() {
  ip link show $IF >/dev/null 2>&1 && return 0
  if ip link add $IF type wireguard 2>$TMP/link.err; then MODE=kernel; LAST=""; return 0; fi
  log "kernel WireGuard is not available ($(cat $TMP/link.err)); starting wireguard-go"
  MODE=userspace
  LAST=""
  WG_PROCESS_FOREGROUND=0 wireguard-go $IF >$TMP/wg-go.log 2>&1 || return 1
  ip link show $IF >/dev/null 2>&1
}

# Put a rule at the top of a chain (Docker inserts its own rules above ours at times).
first() {
  t=$1; c=$2; shift 2
  if [ "$($IPT -t $t -S $c 2>/dev/null | sed -n 2p)" != "-A $c $*" ]; then
    while $IPT -t $t -D $c "$@" 2>/dev/null; do :; done
    $IPT -t $t -I $c 1 "$@"
  fi
}

jumps() {
  first nat PREROUTING -j SERVE-MESH-PRE
  first nat POSTROUTING -j SERVE-MESH-POST
  if $IPT -t filter -S DOCKER-USER >/dev/null 2>&1; then first filter DOCKER-USER -j SERVE-MESH-FWD; else first filter FORWARD -j SERVE-MESH-FWD; fi
  first filter INPUT -j SERVE-MESH-IN
  first mangle FORWARD -j SERVE-MESH-MSS
}

apply() {
  jq -e .privateKey $CONF >/dev/null 2>&1 || { ERR="The configuration file is missing."; return 1; }
  ensure_iface || { ERR="Could not create the WireGuard interface: $(cat $TMP/link.err $TMP/wg-go.log 2>/dev/null | tail -2)"; return 1; }

  curl -sf -G --unix-socket $SOCK --data-urlencode 'filters={"label":["serve.service"],"status":["running"]}' http://docker/containers/json >$TMP/containers.json \
    || { ERR="Could not list containers through the Docker socket."; return 1; }
  echo '{}' >$TMP/nets.json
  for n in $(jq -r '[.sources[].networks[]] | unique | .[]' $CONF); do
    s=$(curl -sf --unix-socket $SOCK "http://docker/networks/$n" | jq -c '[.IPAM.Config[]?.Subnet | select(. != null and (contains(":") | not))]') || s='[]'
    [ -n "$s" ] || s='[]'
    jq --arg n "$n" --argjson s "$s" '. + {($n): $s}' $TMP/nets.json >$TMP/nets.next && mv $TMP/nets.next $TMP/nets.json
  done

  # Under /etc/wireguard: hosts with an AppArmor profile for wg (Ubuntu 26.04) let it read nothing else.
  mkdir -p /etc/wireguard && jq -r -f /usr/local/share/serve-mesh/wg.jq $CONF >$WGCONF
  jq -r --arg if $IF --slurpfile c $TMP/containers.json --slurpfile nets $TMP/nets.json -f /usr/local/share/serve-mesh/rules.jq $CONF >$TMP/rules
  jq -r '[.address] + .localAddresses | unique | .[]' $CONF >$TMP/addresses
  sig=$(cat $WGCONF $TMP/rules $TMP/addresses | md5sum | cut -d' ' -f1)-$IPT

  if [ "$sig" != "$LAST" ]; then
    wg syncconf $IF $WGCONF 2>$TMP/wg.err || { ERR="WireGuard rejected the configuration: $(head -1 $TMP/wg.err)"; return 1; }
    ip -o -4 addr show dev $IF | awk '{print $4}' | cut -d/ -f1 | sort -u >$TMP/have
    for a in $(cat $TMP/addresses); do grep -qx "$a" $TMP/have || ip addr add "$a/32" dev $IF; done
    for a in $(cat $TMP/have); do grep -qx "$a" $TMP/addresses || ip addr del "$a/32" dev $IF; done
    ip link set $IF mtu "$(jq -r '.mtu // 1420' $CONF)" up
    src=$(jq -r .address $CONF)
    for r in $(jq -r '.routes[]' $CONF); do
      # Another interface already uses the range (a VPN, for example): do not take it over.
      other=$(ip -4 route show root "$r" | grep -v "dev $IF" | head -1)
      [ -z "$other" ] || { ERR="The private range $r is already used on this server ($other)."; return 1; }
      ip route replace "$r" dev $IF src "$src"
    done
    $IPT-restore --noflush <$TMP/rules 2>$TMP/ipt.err || { ERR="The firewall rules were rejected: $(head -1 $TMP/ipt.err)"; return 1; }
    LAST=$sig
    log "applied ($(grep -c DNAT $TMP/rules) forwarded addresses, $(grep -c '^\[Peer\]' $WGCONF) peers, $IPT)"
  fi
  jumps 2>$TMP/jumps.err || { ERR="Could not install the firewall rules: $(head -1 $TMP/jumps.err)"; LAST=""; return 1; }
  links || { ERR="Could not start the name forwarders: $(tail -1 $TMP/links.err 2>/dev/null)"; return 1; }
  ERR=""
  return 0
}

api() { curl -sf --unix-socket $SOCK "$@"; }

# One "link" container per service on another server, on each environment network that uses it.
# It answers to the service's names and forwards every connection into the private network.
links() {
  : >$TMP/links.err
  api -G --data-urlencode all=1 --data-urlencode 'filters={"label":["serve.kind=mesh-link"]}' http://docker/containers/json >$TMP/links.json || { echo "Docker did not answer" >$TMP/links.err; return 1; }
  jq -c --arg img "$IMAGE" -f /usr/local/share/serve-mesh/links.jq $CONF >$TMP/links.want
  jq -r '.[] | "\(.Names[0] | ltrimstr("/")) \(.Labels["serve.mesh-link"] // "")"' $TMP/links.json | while read -r name spec; do
    jq -e --arg n "$name" --arg s "$spec" 'select(.name == $n and .spec == $s)' $TMP/links.want >/dev/null 2>&1 && continue
    api -X DELETE "http://docker/containers/$name?force=1" >/dev/null || echo "Could not remove $name" >>$TMP/links.err
  done
  while read -r want; do
    name=$(echo "$want" | jq -r .name)
    state=$(jq -r --arg n "/$name" --arg s "$(echo "$want" | jq -r .spec)" '.[] | select(.Names[0] == $n and .Labels["serve.mesh-link"] == $s) | .State' $TMP/links.json)
    [ "$state" = "running" ] && continue
    if [ -z "$state" ]; then
      echo "$want" | jq -c .body | api -X POST -H 'Content-Type: application/json' -d @- "http://docker/containers/create?name=$name" >/dev/null 2>>$TMP/links.err || {
        # The environment network does not exist here yet (nothing of it deployed): try again later.
        api "http://docker/networks/$(echo "$want" | jq -r .network)" >/dev/null || continue
        echo "Could not create $name" >>$TMP/links.err; continue; }
    fi
    api -X POST "http://docker/containers/$name/start" >/dev/null || echo "Could not start $name" >>$TMP/links.err
  done <$TMP/links.want
  [ ! -s $TMP/links.err ]
}

# Inside a link container: send everything addressed to it on to the service's mesh address.
link() {
  me=$(ip -4 -o addr show eth0 | awk '{print $4}' | cut -d/ -f1)
  iptables -t nat -C PREROUTING -d "$me" -j DNAT --to-destination "$1" 2>/dev/null || iptables -t nat -A PREROUTING -d "$me" -j DNAT --to-destination "$1"
  iptables -t nat -C POSTROUTING -d "$1" -j MASQUERADE 2>/dev/null || iptables -t nat -A POSTROUTING -d "$1" -j MASQUERADE
  trap 'exit 0' TERM INT
  while :; do sleep 3600 & wait $!; done
}

status() {
  wg show $IF dump 2>/dev/null | tail -n +2 >$TMP/dump || : >$TMP/dump
  jq -R -s -c --arg err "$ERR" --arg mode "$MODE" --arg ipt "$IPT" --arg hash "$(jq -r '.hash // ""' $CONF 2>/dev/null)" --argjson now "$(date +%s)" '
    { ok: ($err == ""), error: (if $err == "" then null else $err end), mode: $mode, firewall: $ipt, hash: $hash, updatedAt: $now,
      peers: [split("\n")[] | select(length > 0) | split("\t") | { publicKey: .[0], endpoint: (if .[2] == "(none)" then null else .[2] end),
        latestHandshake: (.[4] | tonumber), rx: (.[5] | tonumber), tx: (.[6] | tonumber) }] }' $TMP/dump >$STATUS.tmp && chmod 644 $STATUS.tmp && mv $STATUS.tmp $STATUS
}

down() {
  pick_backend
  for spec in "nat PREROUTING SERVE-MESH-PRE" "nat POSTROUTING SERVE-MESH-POST" "filter DOCKER-USER SERVE-MESH-FWD" "filter FORWARD SERVE-MESH-FWD" "filter INPUT SERVE-MESH-IN" "mangle FORWARD SERVE-MESH-MSS"; do
    set -- $spec
    while $IPT -t $1 -D $2 -j $3 2>/dev/null; do :; done
    $IPT -t $1 -F $3 2>/dev/null
    $IPT -t $1 -X $3 2>/dev/null
  done
  ip link del $IF 2>/dev/null
  api -G --data-urlencode all=1 --data-urlencode 'filters={"label":["serve.kind=mesh-link"]}' http://docker/containers/json 2>/dev/null \
    | jq -r '.[].Id' 2>/dev/null | while read -r id; do api -X DELETE "http://docker/containers/$id?force=1" >/dev/null; done
  rm -f $STATUS
  log "removed"
}

if [ "$#" -gt 0 ] && [ "$1" = "down" ]; then down; exit 0; fi
if [ "$#" -gt 1 ] && [ "$1" = "link" ]; then link "$2"; exit 0; fi

trap 'exit 0' TERM INT
trap ':' USR1
log "starting"
while :; do
  pick_backend
  apply || log "$ERR"
  status
  sleep 3 &
  wait $! 2>/dev/null
  kill $! 2>/dev/null
done
