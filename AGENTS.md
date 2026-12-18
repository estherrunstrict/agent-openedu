# agent.openedu4u.com workspace rules

This repository is a four-crate Rust workspace for `agent.openedu4u.com` (`crates/engine`, `crates/enclave`, `crates/enclave-server`, and `crates/app`). Start from [`docs/brief.md`](docs/brief.md) and [`docs/plan.md`](docs/plan.md).

## Architecture and privacy invariants

1. **No unsafe code.** Keep `#![forbid(unsafe_code)]` at the top of every workspace crate.
2. **Pure matching engine (`crates/engine`).** Depend on `serde` only, with no database, network, clock, or logging crates. Represent money as integer `Won(i64)` with `MAX_HOURLY_WON = 1_000_000`. Pass seeker max budgets and tutor min floors through ₩20,000/hr coarse banding before computing overlap so `no_inversion` holds across generated pairs and repeated-room sweeps.
3. **Stateless enclave (`crates/enclave`, `crates/enclave-server`).** Never depend on `sqlx`, `tracing`, `log`, or any logging crate, and never write files to disk (decision 3). Zero secrets and credential scrape buffers on drop via `zeroize`. Print no sensitive fields in `Debug` output or errors.
4. **Zero raw persistence.** Store active room constraints only as AES-256-GCM ciphertext under an unstored 32-byte `RoomKey`, and delete `sealed_inputs` atomically in the SQL transaction that marks a room `CONNECTED`, `DECLINED`, or `EXPIRED`.
5. **Symmetric verification (decision 6).** Record a fixed `VerificationLevel` at room creation and reject any submit whose level differs from the room's level.
6. **Human-only consent, verification, and payment (decision 4).** AI agents search banded cards and exchange at most 5 structured proposal rounds. Only a human completes 간편인증, consents to release contact details, or authorizes a trial deposit.
7. **Transparent Open Edu disclosure (decision 8).** Include `open_edu_affiliated` on every `PublicTutorCard` and `MatchReport`, and exclude it from ranking and match scores by construction.

## Build, test, and repository hygiene

- **Verification gate.** Run `scripts/check.sh` (`cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo nextest run`, `cargo deny check`) before every PR-facing push. CI `check` at the exact head SHA is required before a PR counts as verified.
- **Build directory.** Set `CARGO_TARGET_DIR=/Volumes/ORICO/.agent-openedu-build/target` so builds stay off the internal disk. Delete per-PR worktrees and temporary databases after merge.
- **Database.** Local tests require Postgres 17 with `DATABASE_URL` set and `CREATEDB` granted to the role so `#[sqlx::test]` can create and drop per-test databases.
- **Dependencies.** Add a crate only when Appendix D of `docs/plan.md` lists its repository. To add another crate, measure stars, last push, and license via `gh api repos/<owner>/<name>` that day, add the row to Appendix D in the same PR, and pass `cargo deny check`.
- **Secrets and data.** Never commit `.env`, `*.key`, OAuth client secrets, verification provider keys, Toss keys, enclave keys, KMS ciphertexts, real tutor documents, or real learner records. `fixtures/` holds synthetic personas only.
- **GitHub CLI isolation.** Run every `gh` command with `GH_CONFIG_DIR=/Users/itdowork/.config/gh-estherrunstrict gh ...`. Never run `gh auth switch`.
- **Pull requests.** Open every PR ready (never draft) targeting its parent branch when stacked.

## Claude to Antigravity harness mapping

`docs/plan.md` and the bundled `pstack` playbooks use Claude Code and Cursor names. Translate them in Antigravity as follows:

| Plan or Claude reference | Antigravity equivalent |
|---|---|
| `~/.claude/skills/...` (`poteto-mode`, `swarm`, `architect`, `interrogate`, `show-me-your-work`, `no-comments`, `unslop`, `technical-writing`, `principle-*`) | Read directly from the pstack skills directory or registered project skills. |
| `Task` or Claude `Agent` | `invoke_subagent` |
| `poteto-agent` | `invoke_subagent` with `TypeName: "self"`, instructing the subagent to read `poteto-mode/SKILL.md` in full first. |
| Parallel verification swarm (`swarm` skill) | `swarm` tool when `/swarm` is active, or parallel `invoke_subagent` lanes with isolated worktrees and Postgres databases. |
| `/loop 1h` audit tick | `schedule` tool (`CronExpression: "0 * * * *"`) |
| `control-ui` web UI verification | `ego-browser` skill |
| `/deslop` before commit | Self-review the diff to remove filler, then run `no-comments` and `unslop` before review. |
