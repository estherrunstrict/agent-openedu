# agent.openedu4u.com

`agent.openedu4u.com` is an A2A v1.0 blind-matching and verified handoff service connecting a learner's private AI agent with an English tutor's private AI agent. Start with [`docs/brief.md`](docs/brief.md) and [`docs/plan.md`](docs/plan.md).

## Workspace layout

- `crates/engine`: pure tutor-seeker matching and banding library (`serde` only).
- `crates/enclave`: stateless verification library with zero logging or disk writes.
- `crates/enclave-server`: `tutor-enclave` binary.
- `crates/app`: `tutor-agent` HTTP server, Postgres storage, and CLI.

## Running checks locally

You need the Rust toolchain from `rust-toolchain.toml`, Postgres 17, `cargo-nextest`, and `cargo-deny`.

1. Export `DATABASE_URL` pointing at a running Postgres 17 instance, for example `export DATABASE_URL=postgres://localhost/agent_openedu`.
2. Grant `CREATEDB` to your Postgres role (`ALTER ROLE <user> CREATEDB;`) so `#[sqlx::test]` can create and drop per-test databases.
3. Run `scripts/check.sh`. It runs `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo nextest run`, and `cargo deny check`.

## Running the server locally

1. Copy `.env.example` to `.env` or export `DATABASE_URL`.
2. Apply database migrations:
   ```sh
   cargo run -p app -- migrate
   ```
3. Start the HTTP server on `127.0.0.1:3000`:
   ```sh
   cargo run -p app -- serve
   ```
4. Check database connectivity:
   ```sh
   curl -s http://127.0.0.1:3000/api/health
   ```
