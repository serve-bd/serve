set -e
D="${PGDATA:-/var/lib/postgresql/data}"
AS="$(command -v gosu || command -v su-exec)"
if [ ! -s "$D/PG_VERSION" ]; then
  mkdir -p "$D" && chown -R postgres:postgres "$D" && chmod 700 "$D"
  echo "Waiting for $PRIMARY_HOST"
  until "$AS" postgres pg_isready -q -h "$PRIMARY_HOST" -p 5432; do sleep 2; done
  echo "Copying the database from $PRIMARY_HOST"
  # -c fast: without it the copy first waits for the next checkpoint, up to minutes on a quiet database.
  "$AS" postgres env PGPASSWORD="$REPLICA_PASSWORD" pg_basebackup -h "$PRIMARY_HOST" -p 5432 -U serve_replicator -D "$D" -X stream -c fast -S "$REPLICA_SLOT" -R -P
  echo "Copy finished"
fi
touch "$D/standby.signal" && chown postgres:postgres "$D/standby.signal"
# Public access: TLS like the database's own, required from outside the container's networks.
if [ "$PUBLIC" = 1 ]; then
  mkdir -p /run/serve-tls && cp /etc/serve-tls/* /run/serve-tls/ && rm -f /run/serve-tls/ca.key
  if [ -n "$DOMAIN_CERT" ]; then cp -L "$DOMAIN_CERT" /run/serve-tls/server.crt && cp -L "$DOMAIN_KEY" /run/serve-tls/server.key; fi
  { awk 'function h(s) { return (index("0123456789ABCDEF", substr(s, 1, 1)) - 1) * 16 + index("0123456789ABCDEF", substr(s, 2, 1)) - 1 } NR > 1 && $2 == "00000000" && $3 != "00000000" { printf "hostnossl all all %d.%d.%d.%d/32 reject\n", h(substr($3, 7, 2)), h(substr($3, 5, 2)), h(substr($3, 3, 2)), h(substr($3, 1, 2)); exit }' /proc/net/route; awk '$1 == "host" && ($4 == "all" || $4 == "0.0.0.0/0" || $4 == "::/0") { $1 = "hostssl"; ssl = $0; $1 = "hostnossl"; $4 = "samenet"; print; $4 = "10.241.0.0/16"; print; print ssl; next } { print }' "$PGDATA/pg_hba.conf" 2>/dev/null || printf 'local all all trust\nhost all all 127.0.0.1/32 trust\nhost all all ::1/128 trust\nhostnossl all all samenet %s\nhostnossl all all 10.241.0.0/16 %s\nhostssl all all all %s\n' "${POSTGRES_HOST_AUTH_METHOD:-scram-sha-256}" "${POSTGRES_HOST_AUTH_METHOD:-scram-sha-256}" "${POSTGRES_HOST_AUTH_METHOD:-scram-sha-256}"; } > /run/serve-tls/pg_hba.conf
  chown -R postgres:postgres /run/serve-tls && chmod 600 /run/serve-tls/server.key
  set -- -c ssl=on -c ssl_cert_file=/run/serve-tls/server.crt -c ssl_key_file=/run/serve-tls/server.key -c ssl_ca_file=/run/serve-tls/ca.crt -c hba_file=/run/serve-tls/pg_hba.conf
fi
exec "$AS" postgres postgres "$@" -c hot_standby=on -c "primary_slot_name=$REPLICA_SLOT" \
  -c "primary_conninfo=host=$PRIMARY_HOST port=5432 user=serve_replicator password=$REPLICA_PASSWORD application_name=$REPLICA_SLOT"