#!/bin/sh
# Throwaway storage servers for `cargo test storage::tests::every_kind -- --ignored`: S3 (Versity), SFTP, FTPS and
# WebDAV on this machine's own address only. `storage.sh up`, `storage.sh down`.
set -e
names="serve-test-s3 serve-test-sftp serve-test-ftps serve-test-webdav"
down() { for n in $names; do docker rm -f -v "$n" >/dev/null 2>&1 || true; done; }
case "$1" in
up)
  down
  docker run -d --name serve-test-s3 -p 127.0.0.1:19000:7070 -e ROOT_ACCESS_KEY=serve -e ROOT_SECRET_KEY=secret-password --entrypoint sh versity/versitygw -c 'mkdir -p /data/serve && exec versitygw --port :7070 posix /data' >/dev/null
  docker run -d --name serve-test-sftp -p 127.0.0.1:19022:22 atmoz/sftp serve:secret-password:::upload >/dev/null
  docker run -d --name serve-test-ftps -p 127.0.0.1:19021:21 -p 127.0.0.1:19100-19110:19100-19110 -e FTP_USER=serve -e FTP_PASS=secret-password -e MIN_PORT=19100 -e MAX_PORT=19110 alpine:3 sh -c '
    apk add -q vsftpd openssl && adduser -D serve && echo serve:secret-password | chpasswd
    openssl req -x509 -newkey rsa:2048 -nodes -days 30 -subj /CN=nas -keyout /k.pem -out /c.pem 2>/dev/null
    printf "%s\n" listen=YES background=NO anonymous_enable=NO local_enable=YES write_enable=YES seccomp_sandbox=NO ssl_enable=YES force_local_data_ssl=YES force_local_logins_ssl=YES rsa_cert_file=/c.pem \
      rsa_private_key_file=/k.pem pasv_min_port=19100 pasv_max_port=19110 pasv_address=127.0.0.1 local_root=/home/serve >/v.conf
    while true; do vsftpd /v.conf; done' >/dev/null
  docker run -d --name serve-test-webdav -p 127.0.0.1:19080:80 -e AUTH_TYPE=Basic -e USERNAME=serve -e PASSWORD=secret-password bytemark/webdav >/dev/null
  sleep 8
  ;;
down) down ;;
esac
