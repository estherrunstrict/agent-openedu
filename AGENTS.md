# AGENTS.md — agent.openedu4u.com

Rules for engineers and AI agents working in this repository:

- **Four-crate boundary.**
  - `crates/engine`: pure matching & banding library. `serde` only. No I/O, clock, DB, or logging.
  - `crates/enclave`: stateless verification & token library. No `sqlx`, `tracing`, `log`, or disk writes. Zeroize all secrets and scrape buffers on drop.
  - `crates/enclave-server`: zero-logging `tutor-enclave` binary (`hyper` HTTP/1.1).
  - `crates/app`: `tutor-agent` binary (`axum`, `sqlx`, Postgres 17, A2A, MCP, payments, web UI).
- **Privacy invariants.**
  - Never log `RoomKey`, raw `SeekerConstraints`, raw `TutorConstraints`, OAuth secrets, or credential documents.
  - Never emit exact budget ceilings or minimum rate floors in `MatchReport`, `PublicTutorCard`, A2A artifacts, or MCP responses. All money uses integer `Won(i64)` banded on a ₩20,000/hr grid.
  - `sealed_inputs` must be deleted atomically on `CONNECTED`, `DECLINED`, and `EXPIRED`.
  - CODEF is **not required** for Phase 0 or standard Phase 1 verification.
- **Safety.** `#![forbid(unsafe_code)]` on every workspace crate.
- **Build dir.** On macOS with external disk, set `CARGO_TARGET_DIR=/Volumes/ORICO/.agent-openedu-build/target`.
- **Checks.** `bash scripts/check.sh` runs `fmt`, `clippy -D warnings`, `nextest`, and `cargo deny check`.
