# Serve

- `src/server/` is the server and the worker, in Rust. `web/` is the dashboard: React, built by Vite to static files. There is
  no Node server: Node only builds `web/`.
- `src/agent/` is what other servers run to report their metrics, and `src/cli/` is the command line tool `serve`. Both are
  in Rust, in one Cargo workspace with the server. `serve` calls the public API (`src/server/src/api`), so a change there may
  need one in `src/cli/src/commands`.
- A dashboard page (`web/src/pages`) reads its data from `/api/app/…` (`src/server/src/dashboard`), draws a screen
  (`web/src/screens`) and changes things with actions: a function in `web/src/actions` calls its twin of the same name in
  `src/server/src/actions`.
- The database's tables are the SQL files in `src/server/migrations/`, which are part of the program. Add the next number;
  never change a released one.
- The server's answers have no types of their own. Change the type in `web/` with the answer, and run
  `src/server/tests/whole.mts` (see `src/server/README.md`), which compares the two.
- The version is in `src/server/Cargo.toml`. That of `serve` is the tag of its release (`cli-v1.2.3`).
- Before you call something done: in `web/` `pnpm lint && pnpm typecheck && pnpm test`, and at the top
  `cargo fmt --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`.
