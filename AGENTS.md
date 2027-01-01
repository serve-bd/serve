# Serve

- `server/` is the server and the worker, in Rust. `web/` and `src/` are the dashboard: React, built by Vite to static files.
  There is no Next.js and no Node server.
- A dashboard page reads its data from `/api/app/…` (`web/src/pages`, `server/src/dashboard`) and changes things with
  actions: a function in `src/actions/` calls its twin of the same name in `server/src/actions/`.
- The database's tables are the SQL files in `drizzle/`. Add the next file and its line in `drizzle/meta/_journal.json`;
  never change a released one.
- Before you call something done: `pnpm lint && pnpm typecheck && pnpm test`, and in `server/`
  `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`.
