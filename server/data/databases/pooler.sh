set -e
EXTRA="auth_type = scram-sha-256"
if [ "$PUBLIC" = 1 ]; then
  T=/etc/pgbouncer/tls
  mkdir -p $T
  cp /etc/serve-tls/server.crt /etc/serve-tls/server.key $T/
  if [ -n "$DOMAIN_CERT" ]; then cp -L "$DOMAIN_CERT" $T/server.crt && cp -L "$DOMAIN_KEY" $T/server.key; fi
  chown -R postgres $T && chmod 600 $T/server.key
  GW=$(awk 'function h(s) { return (index("0123456789ABCDEF", substr(s, 1, 1)) - 1) * 16 + index("0123456789ABCDEF", substr(s, 2, 1)) - 1 } NR > 1 && $2 == "00000000" && $3 != "00000000" { printf "%d.%d.%d.%d", h(substr($3, 7, 2)), h(substr($3, 5, 2)), h(substr($3, 3, 2)), h(substr($3, 1, 2)); exit }' /proc/net/route)
  {
    if [ -n "$GW" ]; then echo "hostnossl all all $GW/32 reject"; fi
    for net in 10.0.0.0/8 172.16.0.0/12 192.168.0.0/16; do echo "hostnossl all all $net scram-sha-256"; done
    echo "hostssl all all 0.0.0.0/0 scram-sha-256"
    echo "hostssl all all ::/0 scram-sha-256"
  } > /etc/pgbouncer/hba.conf
  EXTRA="auth_type = hba
auth_hba_file = /etc/pgbouncer/hba.conf
client_tls_sslmode = allow
client_tls_cert_file = $T/server.crt
client_tls_key_file = $T/server.key"
fi
cat > /etc/pgbouncer/pgbouncer.ini <<EOF
[databases]
* = host=$DB_HOST port=5432 auth_dbname=postgres

[pgbouncer]
listen_addr = 0.0.0.0
listen_port = 5432
$EXTRA
auth_file = /etc/pgbouncer/userlist.txt
auth_user = serve_pooler
auth_query = SELECT usename, passwd FROM serve_pooler.lookup(\$1)
pool_mode = $POOL_MODE
default_pool_size = $POOL_SIZE
max_client_conn = $MAX_CLIENTS
max_prepared_statements = 200
ignore_startup_parameters = extra_float_digits,options,search_path
server_tls_sslmode = prefer
EOF
printf '"serve_pooler" "%s"\n' "$AUTH_PASSWORD" > /etc/pgbouncer/userlist.txt
chown postgres /etc/pgbouncer/pgbouncer.ini /etc/pgbouncer/userlist.txt
exec /usr/bin/pgbouncer -u postgres /etc/pgbouncer/pgbouncer.ini