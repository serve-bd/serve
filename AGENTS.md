# Serve

- `server/` is the server and the worker, in Rust. `web/` is the dashboard: React, built by Vite to static files. There is
  no Node server: Node only builds `web/`.
- A dashboard page (`web/src/pages`) reads its data from `/api/app/…` (`server/src/dashboard`), draws a screen
  (`web/src/screens`) and changes things with actions: a function in `web/src/actions` calls its twin of the same name in
  `server/src/actions`.
- The database's tables are the SQL files in `server/migrations/`, which are part of the program. Add the next number;
  never change a released one.
- The version is in `server/Cargo.toml`.
- Before you call something done: in `web/` `pnpm lint && pnpm typecheck && pnpm test`, and in `server/`
  `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`.
