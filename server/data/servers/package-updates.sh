if command -v apt-get >/dev/null 2>&1; then echo __PM__=apt; elif command -v dnf >/dev/null 2>&1; then echo __PM__=dnf; elif command -v yum >/dev/null 2>&1; then echo __PM__=yum; elif command -v zypper >/dev/null 2>&1; then echo __PM__=zypper; elif command -v pacman >/dev/null 2>&1; then echo __PM__=pacman; elif command -v apk >/dev/null 2>&1; then echo __PM__=apk; else echo __PM__=none; fi
case "$(if command -v apt-get >/dev/null 2>&1; then echo __PM__=apt; elif command -v dnf >/dev/null 2>&1; then echo __PM__=dnf; elif command -v yum >/dev/null 2>&1; then echo __PM__=yum; elif command -v zypper >/dev/null 2>&1; then echo __PM__=zypper; elif command -v pacman >/dev/null 2>&1; then echo __PM__=pacman; elif command -v apk >/dev/null 2>&1; then echo __PM__=apk; else echo __PM__=none; fi | cut -d= -f2)" in
  apt) export DEBIAN_FRONTEND=noninteractive; apt-get update -qq >/dev/null 2>&1 || apt-get update -q 2>&1 | tail -3; echo __LIST__; apt list --upgradable 2>/dev/null; [ -f /var/run/reboot-required ] && echo __REBOOT__ ;;
  dnf|yum) PM=$(command -v dnf >/dev/null 2>&1 && echo dnf || echo yum); echo __LIST__; $PM -q check-update 2>/dev/null; command -v needs-restarting >/dev/null 2>&1 && { needs-restarting -r >/dev/null 2>&1 || echo __REBOOT__; } ;;
  zypper) zypper -q -n refresh >/dev/null 2>&1; echo __LIST__; zypper -q -n list-updates 2>/dev/null ;;
  pacman) if command -v checkupdates >/dev/null 2>&1; then echo __LIST__; checkupdates 2>/dev/null; else echo __NOCHECKUPDATES__; fi ;;
  apk) apk update -q >/dev/null 2>&1; echo __LIST__; apk version -l '<' 2>/dev/null ;;
esac
exit 0
