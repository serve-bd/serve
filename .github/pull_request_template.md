## What this changes

<!-- What it does and why. Link the issue it closes, if any: Closes #123 -->

## How it was tested

<!-- What you ran or clicked, and on what. -->

## Checklist

- [ ] For `web/`: `pnpm lint`, `pnpm typecheck` and `pnpm test` pass
- [ ] For Rust (`src/server/`, `src/agent/`, `src/cli/`): `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` pass
- [ ] A database change comes with its migration (the next file in `src/server/migrations/`)
- [ ] A new or changed template passes `pnpm templates:build`
- [ ] Screenshots for visible changes, light and dark
