ts_fail() { printf '\033[31mError:\033[0m %s\n' "$*" >&2; exit 1; }
ts_install() {
  command -v tailscale >/dev/null 2>&1 && return 0
  printf '\033[1m==>\033[0m %s\n' "Installing Tailscale (the official script from tailscale.com)"
  curl -fsSL https://tailscale.com/install.sh | sh || ts_fail "Tailscale could not be installed on this system. Install it by hand (https://tailscale.com/download/linux), then try again."
  command -v tailscale >/dev/null 2>&1 || ts_fail "Tailscale could not be installed on this system. Install it by hand (https://tailscale.com/download/linux), then try again."
}
ts_start() {
  tailscale status --json >/dev/null 2>&1 && return 0
  if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ]; then systemctl enable --now tailscaled >/dev/null 2>&1 || true
  elif command -v rc-service >/dev/null 2>&1; then rc-update add tailscale default >/dev/null 2>&1 || true; rc-service tailscale start >/dev/null 2>&1 || true
  else mkdir -p /var/lib/tailscale; nohup tailscaled --state=/var/lib/tailscale/tailscaled.state >/var/log/tailscaled.log 2>&1 &
  fi
  i=0
  while [ $i -lt 20 ]; do tailscale status --json >/dev/null 2>&1 && return 0; i=$((i + 1)); sleep 1; done
  ts_fail "The Tailscale service (tailscaled) does not run. Start it, then try again."
}
ts_field() { { printf '%s' "$TS_STATUS" | grep -o "\"$1\": *\"[^\"]*\"" | head -1 | sed 's/.*: *"\(.*\)"/\1/'; } || true; }
ts_read() {
  TS_STATUS=$(tailscale status --json --peers=false 2>/dev/null || true)
  TS_STATE=$(ts_field BackendState)
  TS_NODEKEY=$(ts_field PublicKey)
  TS_SUFFIX=$(ts_field MagicDNSSuffix)
  TS_IP=$(tailscale ip -4 2>/dev/null | head -1 || true)
}
[ "$(uname -s)" = Linux ] || ts_fail "Tailscale through Serve works on Linux only."
command -v curl >/dev/null 2>&1 || ts_fail "curl is required."
ts_install
ts_start
printf '\033[1m==>\033[0m %s\n' 'Joining the tailnet as @HOSTNAME@'
tailscale up --reset --auth-key='@KEY@' --hostname='@HOSTNAME@' --timeout=90s@REAUTH@ || ts_fail "tailscale up failed (see above). If it says the tags are not permitted, set the tag's owner in the tailnet policy."
ts_read
[ -n "$TS_IP" ] || ts_fail "Tailscale is up but has no address yet. Try again in a minute."
echo "TS_STATE=$TS_STATE"
echo "TS_NODEKEY=$TS_NODEKEY"
echo "TS_SUFFIX=$TS_SUFFIX"
echo "TS_IP=$TS_IP"
