#!/bin/bash
set -eo pipefail
exec 3>&2 2>/tmp/serve-replica.err
trap 'code=$?; cat /tmp/serve-replica.err >&3; if [ $code -ne 0 ]; then { printf "%s" "$STEP"; tail -c 400 /tmp/serve-replica.err | grep -v "Using a password" | tail -n 2 | sed "s/^/: /"; } > /var/lib/serve-replica/error; fi' EXIT
export MYSQL_PWD="$MYSQL_ROOT_PASSWORD"
L() { mysql --protocol=socket -uroot "$@"; }
STEP="Could not prepare the replica"
L -e "SET GLOBAL super_read_only = OFF; SET GLOBAL read_only = OFF;"
L -e "RESET BINARY LOGS AND GTIDS" 2>/dev/null || L -e "RESET MASTER"
STEP="Could not reach the database at $PRIMARY_HOST"
echo "Waiting for $PRIMARY_HOST" >&3
n=0; until mysqladmin ping -h "$PRIMARY_HOST" -uroot --silent --get-server-public-key 2>/dev/null; do n=$((n+1)); [ $n -lt 150 ] || exit 1; sleep 2; done
STEP="Could not copy the database"
echo "Copying the database from $PRIMARY_HOST" >&3
mysqldump -h "$PRIMARY_HOST" -uroot --get-server-public-key --all-databases --single-transaction --routines --events --triggers --set-gtid-purged=ON | L
L -e "FLUSH PRIVILEGES"
STEP="Could not start following the database"
L -e "CHANGE REPLICATION SOURCE TO SOURCE_HOST='$PRIMARY_HOST', SOURCE_PORT=3306, SOURCE_USER='serve_replicator', SOURCE_PASSWORD='$REPLICA_PASSWORD', SOURCE_AUTO_POSITION=1, GET_SOURCE_PUBLIC_KEY=1, SOURCE_SSL=$REPLICA_SSL; START REPLICA;"
L -e "SET PERSIST super_read_only = ON"
touch /SERVE_DATA/.serve-replica-ready && rm -f /var/lib/serve-replica/error
echo "Copy finished" >&3
