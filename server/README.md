# Server

Serve's server and its worker: one Rust program, the same file in both containers of an install. The
dashboard is static files that `pnpm build` makes in `web/dist`; this program sends them.

```
browser, CLI, API  ->  serve (web)     ->  Postgres  <-  serve-worker  ->  Docker, SSH, proxies
```

What it is asked to be is its first word, or `SERVE_ROLE`:

| | |
| --- | --- |
| `web` | The dashboard, the API, sign-in, MCP and webhooks. It brings the database up to date first |
| `worker` | Deploys and all that runs on a clock: checks, backups, certificates, cleanup, metrics |
| `all` | Both in one process, for development |
| `migrate` | Only the database |
| `open-backup <file> <to>` | Decrypts a backup of Serve itself; `deploy/restore-instance.sh` uses it |

## Run

See [CONTRIBUTING.md](../CONTRIBUTING.md). In short: `cargo run -p serve-server`, and `pnpm dev` for the dashboard. Without an installed
Rust: `docker build -t serve .` and the stack in `deploy/compose.yml`.

| Variable | Default | |
| --- | --- | --- |
| `PORT`, `SERVE_BIND` | `3000`, `0.0.0.0` | Where it listens |
| `SERVE_WEB_DIR` | | Folder of the built dashboard. Without it there is only the API |
| `SERVE_AGENT_DIR` | `metrics-agent/dist` | The metrics agent for other servers (`metrics-agent/build.sh`) |
| `DATABASE_POOL_SIZE` | `10` | Database connections |

A debug build (`cargo run`) is `all` on port 3001, and reads `.env` of the repository.

## What is where

| | |
| --- | --- |
| `gateway.rs`, `dashboard/`, `actions/`, `routes/` | The front door, the data of each page (`/api/app`), what its buttons do, live logs and downloads |
| `api/`, `ai/` | The public API (`/api/v1`) and the same for AI tools (MCP), the agent |
| `sign_in/`, `access/` | Signing in; who somebody is and what they may do |
| `machine/`, `docker/` | Commands, files and Docker, here (`bollard`) or over SSH (`russh`) |
| `deploy/`, `databases/`, `stacks/`, `backups/`, `proxy/`, `domains/`, `mesh/` | The engines |
| `services/`, `variables/`, `monitoring/`, `notify/` | Services as a whole, their variables, how they are doing, who hears of it |
| `common/` | What every part uses: errors, requests to others, settings |
| `worker/` | The queue, the clock and what starts again after a restart |

Data that is not code sits in `data/`, and the tables of the database in `migrations/`.

## Test

`cargo test` runs the unit tests. Some compare with files in `tests/` (`proxy.json`, `engines.json`, …): what the
Node version of Serve made from the same input, so old installs keep working the same.

The others need something to work on, and are left out unless you ask for them:

```sh
tests/host.sh up /tmp/host       # a throwaway server with SSH and a Docker of its own
tests/storage.sh up              # S3, SFTP, FTPS and WebDAV
export DATABASE_URL=…            # an empty, migrated database for each test
export SERVE_TEST_SSH=root@127.0.0.1:12222 SERVE_TEST_KEY=/tmp/host/key
cargo test deploy::live -- --ignored
```

`tests/whole.mts` uses a whole install over HTTP like a person does: the first account, apps from an image, git and a
Dockerfile, a domain, replicas, a rollback, a database with a backup and its restore, a stack, a task, cleanup.

```sh
npx tsx server/tests/whole.mts http://127.0.0.1:8000 http://127.0.0.1:80
```

It also holds each answer next to the type the dashboard has for it (`web/scripts/answers.ts`), so a field that only one
side renamed is found. After it, `pnpm test:pages http://127.0.0.1:8000` in `web/` opens every page in a browser.

Never run them on an install with data you want to keep.

## Moved from Node: what to know

Until version 0.6.26 Serve was a Next.js dashboard and a Node worker. This server reads the same database, `.env`,
backups and folders, so an update is only another image, and the old image still works on the data after it.

Checked against the Node version, with the same input to both: the 366 actions, the API, the data of each page, sign-in
in every way, the AI agent and the files of the proxies. Checked on real machines: everything in "Test", an install of
0.6.26 that moves here and back, a restore of Serve's own backup, a second server with a private network, and that
neither a member without rights nor another organization can read or change what is not theirs.

Not tried on a real one yet, since it needs accounts or servers that a test does not have:

- **Settings → Updates** from a published image (the signature check has unit tests only).
- A GitHub App and its webhooks from GitHub itself, and CI sign-in with a token that GitHub signed.
- Cloudflare and Let's Encrypt themselves. The tests use a small copy of Cloudflare, and Pebble.
- Tailscale with a real tailnet, and passkeys with a real key.
- The arm64 image ran under emulation: first account and database. Not on a real ARM server.

To decide. Each was so in Node too:

- `GET /api/v1/services` and the routes like it show `runtime.volumes[].content`, the text of file mounts, to any token
  with `projects.view`. A mounted config file can hold passwords.
- Traefik 3.7 warns that headers like `X_Forwarded_For` pass as they are, and some apps read them as `X-Forwarded-For`.
  Its `aliasHeadersStrategy` could delete them.
- While Traefik checks a site written by hand that is wrong, that site is down for up to 8 seconds: Traefik reads the
  file before Serve knows it is wrong.
- File modes in a compose file such as `0644` are read as decimal numbers.

`cargo audit` names three libraries. None can be used against Serve: `rsa` 0.9 and `p256` 0.13 leak time when a private key
works, and Serve signs with one only for GitHub; the reader of AI answers (`eventsource-stream`) panics on a byte order mark,
which is taken away before it. `chrono` has no maintainer since September 2026 and works as before.
