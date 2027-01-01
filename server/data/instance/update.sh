set -u
D='@DIR@'
F="$D/docker-compose.yml"
PREV='@PREVIOUS@'
NEW='@IMAGE@'

compose() {
  if [ -f "$D/docker-compose.override.yml" ]; then
    docker compose --project-directory "$D" -f "$F" -f "$D/docker-compose.override.yml" "$@"
  else
    docker compose --project-directory "$D" -f "$F" "$@"
  fi
}

# Rewrites SERVE_IMAGE in place (same file, same permissions).
set_image() {
  awk -v img="$1" 'BEGIN { done = 0 } /^SERVE_IMAGE=/ { print "SERVE_IMAGE=" img; done = 1; next } { print } END { if (!done) print "SERVE_IMAGE=" img }' "$D/.env" > "$D/.env.next" \
    && cat "$D/.env.next" > "$D/.env" && rm -f "$D/.env.next"
}

rollback() {
  echo "!! $1"
  echo "==> Going back to $PREV"
  if [ -f "$D/docker-compose.previous.yml" ]; then cp "$D/docker-compose.previous.yml" "$F"; fi
  set_image "$PREV"
  if compose up -d --remove-orphans; then
    echo "The previous version runs again. Nothing was lost; the backup taken before the update is kept."
  else
    echo "!! Could not start the previous version either. Run: cd $D && docker compose up -d"
  fi
  exit 2
}

echo "==> Installing the stack definition of the new version"
cp "$F" "$D/docker-compose.previous.yml" || { echo "!! Could not keep a copy of $F"; exit 1; }
if [ -f /app/deploy/compose.yml ]; then cp /app/deploy/compose.yml "$F" || rollback "Could not write $F"; fi
if [ -f /app/deploy/restore-instance.sh ]; then cp /app/deploy/restore-instance.sh "$D/restore-instance.sh" && chmod 700 "$D/restore-instance.sh"; fi
set_image "$NEW" || rollback "Could not write $D/.env"
compose config --quiet || rollback "The new stack definition is not valid"

echo "==> Pulling images"
compose pull --quiet --ignore-pull-failures

echo "==> Restarting on $NEW"
# Give the worker that started this container a moment to record that it is running.
sleep 2
compose up -d --remove-orphans || rollback "docker compose could not start the new version"

echo "==> Waiting for the dashboard to report healthy"
waited=0
while :; do
  health=$(docker inspect -f '{{if .State.Health}}{{.State.Health.Status}}{{else}}none{{end}}' serve 2>/dev/null || echo missing)
  image=$(docker inspect -f '{{.Config.Image}}' serve 2>/dev/null || echo missing)
  if [ "$health" = healthy ] && [ "$image" = "$NEW" ]; then break; fi
  if [ "$health" = unhealthy ]; then
    docker logs --tail 30 serve 2>&1 | sed 's/^/   /'
    rollback "The new dashboard reports unhealthy"
  fi
  if [ "$waited" -ge 300 ]; then
    docker logs --tail 30 serve 2>&1 | sed 's/^/   /'
    rollback "The new dashboard did not become healthy within 300 seconds"
  fi
  sleep 5
  waited=$((waited + 5))
done
echo "Dashboard is healthy"

echo "==> Checking that the worker stays up"
sleep 20
worker=$(docker inspect -f '{{.State.Status}} {{.RestartCount}} {{.Config.Image}}' serve-worker 2>/dev/null || echo missing)
if [ "$worker" != "running 0 $NEW" ]; then
  docker logs --tail 30 serve-worker 2>&1 | sed 's/^/   /'
  rollback "The new worker did not stay up ($worker)"
fi
echo "Serve runs $NEW."
