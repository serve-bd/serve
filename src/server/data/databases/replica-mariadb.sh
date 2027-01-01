#!/bin/bash
set -eo pipefail
exec 3>&2 2>/tmp/serve-replica.err
trap 'code=$?; cat /tmp/serve-replica.err >&3; if [ $code -ne 0 ]; then { printf "%s" "$STEP"; tail -c 400 /tmp/serve-replica.err | grep -v "Using a password" | tail -n 2 | sed "s/^/: /"; } > /var/lib/serve-replica/error; fi' EXIT
export MYSQL_PWD="$MARIADB_ROOT_PASSWORD"
L() { mariadb --protocol=socket -uroot "$@"; }
STEP="Could not reach the database at $PRIMARY_HOST"
echo "Waiting for $PRIMARY_HOST" >&3
n=0; until mariadb-admin ping -h "$PRIMARY_HOST" -uroot --silent 2>/dev/null; do n=$((n+1)); [ $n -lt 150 ] || exit 1; sleep 2; done
STEP="Could not copy the database"
echo "Copying the database from $PRIMARY_HOST" >&3
# The database's health check login keeps its own password here: the replica's check uses its own.
mariadb-dump -h "$PRIMARY_HOST" -uroot --all-databases --ignore-database=mysql --system=users --insert-ignore --single-transaction --gtid --master-data=1 --routines --events --triggers \
  | grep -v -E '^(CREATE USER|GRANT|/\*M!100005 SET DEFAULT ROLE|/\*!80001 ALTER USER).*.healthcheck.@' | L
STEP="Could not start following the database"
L -e "FLUSH PRIVILEGES; CHANGE MASTER TO MASTER_HOST='$PRIMARY_HOST', MASTER_PORT=3306, MASTER_USER='serve_replicator', MASTER_PASSWORD='$REPLICA_PASSWORD', MASTER_USE_GTID=slave_pos, MASTER_SSL=$REPLICA_SSL; START SLAVE;"
# Read-only lets users with READ ONLY ADMIN write (root has it): not on this copy. Replication itself
# is not affected. Root's rights are kept aside first, to give back if this copy becomes the database.
STEP="Could not make the replica read-only"
L -N -e "SELECT Host, Priv FROM mysql.global_priv WHERE User = 'root'" > /SERVE_DATA/.serve-root-rights
for account in "'root'@'%'" "'root'@'localhost'"; do L -e "SET sql_log_bin = 0; REVOKE READ_ONLY ADMIN ON *.* FROM $account;" 2>/dev/null || true; done
touch /SERVE_DATA/.serve-replica-ready && rm -f /var/lib/serve-replica/error
echo "Copy finished" >&3
