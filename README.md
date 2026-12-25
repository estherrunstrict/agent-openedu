# agent.openedu4u.com

P2P blind-matching and verified handoff service connecting English tutors and students, built on the four-crate Rust architecture from Verify.co (`crates/engine`, `crates/enclave`, `crates/enclave-server`, `crates/app`).

See [`docs/brief.md`](docs/brief.md) and [`docs/plan.md`](docs/plan.md).

## Local Setup

Requires Rust (stable with `rustfmt` and `clippy`), Postgres 17, `cargo-nextest`, and `cargo-deny`.

```sh
createdb agent_openedu
export DATABASE_URL=postgres://localhost/agent_openedu
cargo run -p app -- migrate
cargo run -p enclave-server -- serve --listen 127.0.0.1:4000 --provider fake --keys ephemeral --app-origin http://127.0.0.1:3000
cargo run -p app -- serve --port 3000
```

Run all checks:

```sh
bash scripts/check.sh
```
