# ServerBee

- Build the web bundle (`bun run build:web`) before verifying the embedded SPA or built-in widgets; `crates/server/build.rs` only creates an empty placeholder directory for cold Rust builds.
- Discover project commands in `Makefile` and `package.json`; run `bun run check:repo-invariants` after structural changes.
