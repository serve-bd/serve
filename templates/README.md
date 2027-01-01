# Templates

The one-click services in Serve's **New service** catalog. Every Serve instance reads
`templates/index.json` from the `main` branch on GitHub (refreshed every few minutes, in the
background), so a template added here shows up without a new release. The copy inside each
release's image is the fallback when GitHub cannot be reached.

## Add a template

1. Make a folder named after the template's id (lowercase letters, numbers and hyphens):

   ```
   templates/my-app/
     template.json   details shown in the catalog
     compose.yml     the stack
     logo.svg        optional: a white glyph on a transparent background
   ```

2. `template.json`:

   ```json
   {
     "name": "My App",
     "description": "One short sentence.",
     "category": "Productivity",
     "website": "https://example.com",
     "color": "#2563EB",
     "expose": { "service": "app", "port": 8080 },
     "vars": [
       { "key": "DB_PASSWORD", "generate": "password" },
       { "key": "APP_URL", "publicUrl": true },
       { "key": "ADMIN_EMAIL", "value": "admin@example.com", "label": "Admin email" }
     ]
   }
   ```

   - `expose`: the compose service and port that get the generated domain.
   - `vars`: every `${VAR}` in `compose.yml` without a default. A var has one of
     `generate` (`password`, `secret`, `hex32` = 64 hex characters, `hex16` = exactly 32 hex characters,
     `base64key`), `publicUrl` (https://domain),
     `publicHost` (domain only) or `value`. `label` shows it on the configure step.
   - Optional: `popular` (shown first), `note` (shown before creating: first login, extra ports),
     `hostAccess` (mounts the Docker socket or host paths: only Root admins may create it),
     `minVersion` (the oldest Serve version that can run it).
   - `domains`: more compose services that get a generated domain of their own, for apps with a
     second web address (an API, an admin console): `"domains": [{ "service": "admin", "port": 3002 }]`.
     A var with `"serviceUrl": "admin"` (or `"serviceHost"`) follows that service's domain, the way
     `publicUrl` follows the main one.
   - `domains`, `serviceUrl`, `serviceHost` and `hex16` need `"minVersion": "0.1.9"` (the build checks it).

   Config files an app needs can live in `compose.yml` itself, under a top-level `configs:` entry with
   `content: |`, mounted with `configs:` on the service. A setup step that runs once goes in its own
   service, and the app waits for it with `depends_on: { setup: { condition: service_completed_successfully } }`.

3. `compose.yml`: pin a major version for databases and for apps that cannot just jump to a new one
   (`NOTES` in `web/scripts/template-versions.ts`); other apps may follow `latest`. Add `restart: unless-stopped`,
   health checks on databases and `depends_on: { condition: service_healthy }` on what needs them.
   Use named volumes and declare them. No `ports:` unless the app needs a non-HTTP port.

4. In `web/`, run `pnpm templates:build`, and commit the folder and `templates/index.json` together.
   `pnpm templates:check` checks every template and that `index.json` is up to date.

## Keep the versions up to date

`pnpm templates:versions`, in `web/`, looks up every image in its registry. It writes small updates and asks
before each big step. Apps with a known risk get a fixed version; the others may stay on `latest`. Parts of one app
move together, and nothing goes above what the project itself calls `latest`. `--list` changes
nothing. The report is `.data/template-versions.html`.

A service keeps the compose file it was created with, so a new version here is only for new services.
