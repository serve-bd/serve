#!/bin/sh
# A throwaway server with SSH and a Docker of its own, for tests: `host.sh up <folder>` makes it and puts
# its key in the folder, `host.sh down` removes it. Nothing here touches the Docker of this machine.
set -e
name=serve-test-host
case "$1" in
up)
  mkdir -p "$2"
  [ -f "$2/key" ] || ssh-keygen -q -t ed25519 -N "" -f "$2/key"
  [ -f "$2/rsa" ] || ssh-keygen -q -t rsa -b 3072 -N "" -f "$2/rsa"
  docker rm -f -v "$name" >/dev/null 2>&1 || true
  docker run -d --privileged --name "$name" -p 127.0.0.1:12222:22 -p 127.0.0.1:12280:80 -p 127.0.0.1:12243:443 -e DOCKER_TLS_CERTDIR= docker:29-dind >/dev/null
  docker exec "$name" sh -c 'apk add -q openssh bash tar && ssh-keygen -A >/dev/null && mkdir -p /root/.ssh && passwd -u root >/dev/null 2>&1; sed -i "s/^AllowTcpForwarding no/AllowTcpForwarding yes/" /etc/ssh/sshd_config; /usr/sbin/sshd'
  cat "$2/key.pub" "$2/rsa.pub" | docker exec -i "$name" sh -c 'cat > /root/.ssh/authorized_keys && chmod 600 /root/.ssh/authorized_keys'
  until docker exec "$name" docker info >/dev/null 2>&1; do sleep 0.5; done
  ;;
down) docker rm -f -v "$name" >/dev/null ;;
esac
