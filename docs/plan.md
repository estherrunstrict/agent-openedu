# agent.openedu4u.com plan

This plan builds `agent.openedu4u.com`, an A2A v1.0 blind-matching and verified handoff service connecting a learner's private AI agent with an English tutor's private AI agent under the `/Volumes/ORICO/verifyco` Rust workspace scheme.
Seeker and tutor agents discover banded cards, run async multi-day A2A negotiation tasks in a sealed Match Room (max 5 rounds, with SSE streaming and Push Notification webhooks), and hand off to their humans via A2A `AUTH_REQUIRED` (or MCP URL-mode elicitation through the thin MCP client adapter) before any contact detail, identity check, or deposit moves.
The rule the program holds is that no raw private constraint or credential scrape outlives its transaction or enclave session, no `MatchReport` lets either party invert the counterparty's exact hourly budget or rate floor, and no agent ever completes human authentication or payment.
The app is a four-crate Rust workspace (`crates/engine`, `crates/enclave`, `crates/enclave-server`, `crates/app`) in `estherrunstrict/agent-openedu` at `/Volumes/ORICO/agent-openedu`, leaving `openedu4u.com` GitHub Pages and the 학원실록 Supabase database untouched.
The PRs are A0 through A12. A0 to A8 build and verify the complete local stack against fakes and a local enclave stand-in (launching Phase 0 pilot on adult and corporate English first), and A9 to A12 swap in live Korean verification, Toss Payments, Seoul Nitro deployment, and lawyer-reviewed legal pages (unlocking K-12) behind explicit external gates.
`docs/agent-openedu-brief.md` is the product brief, copied into the new repository as `docs/brief.md` in A0 alongside this plan as `docs/plan.md`.

## How to read this

One box is one unit of work. Every box names the evidence that checks it. A nested box is a sub-step of the box above it. Check a box only when its evidence exists, a file, a log line, a screenshot, a test run, or a SHA. The body is a how-to. The appendices explain and record.

The program runs `~/.claude/skills/poteto-mode/playbooks/autopilot-stack.md`. The operator lands every PR. A6, A7, A8, A10, and A12 change an interaction and stop at merge-ready for the operator's review. A9 to A12 also wait on external gates named in **Track the external gates** and in each PR's **Depends on.** line.

The brief's decisions are cited by number, such as (decision 3), where they constrain the work. Appendix E holds the core types and trust boundaries for A1 to A5. Appendix F lists product and policy calls only the operator can make.

Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

## Program checklist

### Arm the program

- [ ] State the protocol and this plan to the operator, then stop. Start execution only on the operator's explicit go.
- [ ] Create the GitHub repository `estherrunstrict/agent-openedu` and clone it at `/Volumes/ORICO/agent-openedu` (Appendix F Q1 confirmed 2026-12-18). Confirm `gh` isolation using `GH_CONFIG_DIR=/Users/itdowork/.config/gh-estherrunstrict gh auth status` and never run `gh auth switch`.
  - [ ] Copy `docs/agent-openedu-brief.md` as `docs/brief.md` and `docs/agent-openedu-plan.md` as `docs/plan.md` as the first commit on `main`, and push.
  - [ ] Protect `main` so that a PR merges only when the `check` job passes.
- [ ] Confirm the local toolchain on `/Volumes/ORICO`. Verified on 2026-12-18 (`rustc 1.100.1`, `cargo-nextest 0.9.152`, `cargo-deny 0.22.2`, `psql 17.12`, `node v26.13.1`, `gh`). Run `export PATH="$HOME/.cargo/bin:$PATH"` in shells that do not load `~/.cargo/bin`, and verify `ALTER ROLE <user> CREATEDB;` on local Postgres 17.
- [ ] Read these from trunk at program start. Re-read them at every tick.
  - [ ] `git show origin/main:docs/plan.md` and `git show origin/main:docs/brief.md`
  - [ ] `~/.claude/skills/poteto-mode/playbooks/autopilot-stack.md`
  - [ ] `~/.claude/skills/swarm/SKILL.md`
  - [ ] `~/.gemini/antigravity-cli/skills/ego-browser/SKILL.md`. This skill drives the web UI, because `control-ui` is not installed.
  - [ ] `~/.claude/skills/poteto-mode/playbooks/opening-a-pr.md`
  - [ ] `~/.claude/skills/architect/SKILL.md`, `~/.claude/skills/interrogate/SKILL.md`, and `~/.claude/skills/show-me-your-work/SKILL.md`
- [ ] On the operator's go, arm the audit tick as `/loop 1h` (or Antigravity `schedule` with `CronExpression` `0 * * * *`) with the tick prompt below. Never leave the cadence to memory.
- [ ] Use this tick prompt, verbatim. "Re-read the execution playbook at `~/.claude/skills/poteto-mode/playbooks/autopilot-stack.md`. Audit the operation against it and fix drift in this tick. Probe every active lane and judge progress by side effects only. Stand down a stuck lane and dispatch its replacement now. Then post a short status message to the operator in chat only when the audit found a tracked change that no earlier status message reported, such as a PR opened, a code-ready head, a round launched or closed, a verdict, a stuck agent and the action taken, a blocker added or cleared, a gate answered, or a decision only the operator can make. Name every such change and nothing else. Do not repeat a table or an unchanged blocker. If the audit found none, end the turn with no reply text. Either way, log this tick's row in your decision trail. The row names the items reported, or none."
- [ ] On the operator's hold or stand-down, send every owner a zero-writes order at once.

### Spawn owners

- [ ] Spawn one owner per PR with the full lifecycle the execution playbook names. Use `claude-opus-5-5-high` for every owner, per `~/.agents/pstack-models.md`. A1, A3, A4, and A5 set core types and run `~/.claude/skills/architect/SKILL.md` first against Appendix E. A3, A4, A5, and A11 handle keys, OAuth tokens, or attestation and run `~/.claude/skills/interrogate/SKILL.md` before review.
- [ ] Follow this dependency graph. Base each PR on its parent branch, because the execution playbook stacks. A gated PR branches from `main` after its parents merged and its gate cleared.
  - [ ] A0 is first and branches from `main`.
  - [ ] A1 after A0.
  - [ ] A2, A3, and A4 after A1. They are independent of each other.
  - [ ] A5 after A2, A3, and A4. Base A5 on A4 after A2 and A3 merge into the stack below it.
  - [ ] A6 after A3. Independent of A4 and A5.
  - [ ] A7 after A4, A5, and A6.
  - [ ] A8 after A7.
  - [ ] A9 after A7 and gate G1.
  - [ ] A10 after A6 and gate G3.
  - [ ] A11 after A8 and gate G2.
  - [ ] A12 after A8, A11, and gate G4.
- [ ] Hold the file boundaries.
  - [ ] A1 touches only `crates/engine/**`, `fixtures/engine/**`, `crates/app/src/cli/engine.rs`, and `crates/app/src/cli/bench.rs`. `crates/engine/Cargo.toml` lists no dependency other than `serde`.
  - [ ] A2 touches only `crates/engine/src/rank.rs`, `crates/app/src/directory/**`, `crates/app/src/cli/directory.rs`, `migrations/0001_directory.sql`, `fixtures/directory/**`, and `crates/app/tests/directory*.rs`.
  - [ ] A3 touches only `crates/app/src/rooms/**`, `crates/app/src/cli/room.rs`, `crates/app/src/cli/bench.rs`, `migrations/0002_rooms.sql`, and `crates/app/tests/rooms*.rs`.
  - [ ] A4 touches only `crates/enclave/**`, `crates/enclave-server/**`, `crates/app/src/enclave/**`, `crates/app/src/cli/enclave.rs`, `fixtures/provider/**`, `crates/app/tests/enclave*.rs`, `Cargo.toml`, and `Cargo.lock`.
  - [ ] `crates/enclave` and `crates/enclave-server` never depend on `sqlx`, `tracing`, `log`, or any other logging crate, and never open a file for writing (decision 3). Every PR that touches them keeps this invariant true.
  - [ ] A5 touches only `crates/app/src/agent/**`, `crates/app/src/http/a2a.rs`, `crates/app/src/http/mcp.rs`, `crates/app/src/http/oauth.rs`, `crates/app/src/http/mod.rs`, `migrations/0003_agent_a2a_oauth.sql`, `fixtures/agent/**`, and `crates/app/tests/agent*.rs`.
  - [ ] A6 touches only `crates/app/src/payments/**`, `crates/app/src/http/pay.rs`, `crates/app/src/http/mod.rs`, `crates/app/src/cli/refunds.rs`, `crates/app/templates/checkout.html`, `migrations/0004_payments.sql`, and `crates/app/tests/payments.rs`.
  - [ ] A7 touches only `crates/app/src/http/room.rs`, `crates/app/src/http/directory.rs`, `crates/app/templates/**`, `crates/app/static/**`, `crates/enclave-server/templates/**`, `crates/enclave-server/static/**`, and `crates/app/tests/web_flow.rs`. It does not change `crates/engine/**` or `crates/app/src/rooms/state.rs`.
  - [ ] A8 touches only `crates/app/src/cli/stats.rs`, `crates/app/src/cli/seed.rs`, `crates/app/src/http/funnel.rs`, `crates/app/src/http/limit.rs`, `crates/app/src/config.rs`, `crates/app/templates/limited.html`, `migrations/0005_telemetry_indexes.sql`, and `crates/app/tests/{stats,limit}.rs`.
  - [ ] A9 touches only `crates/enclave/src/provider/**`, `crates/enclave-server/Cargo.toml`, `fixtures/provider/**`, `crates/app/src/config.rs`, and `docs/research-verification.md`.
  - [ ] A10 touches only `crates/app/src/payments/toss.rs`, `crates/app/src/payments/mod.rs`, `crates/app/src/http/pay.rs`, `crates/app/templates/checkout.html`, and `crates/app/tests/payments.rs`.
  - [ ] A11 puts every cloud, container, DNS, and systemd file under `deploy/**` plus vsock and Nitro attestation glue under `crates/enclave/src/attestation.rs` and `crates/enclave-server/src/nitro.rs`. It does not change `crates/engine/**` or `crates/app/src/rooms/**`.
  - [ ] A12 touches only `crates/app/templates/{base,privacy,terms,refund,method,consent}.html`, `crates/app/src/http/legal.rs`, `crates/app/static/room.js`, `docs/directories/**`, and `crates/app/tests/legal.rs`.
- [ ] Hold the review gate. A6, A7, A8, A10, and A12 change an interaction. They wait for the operator's review in chat with screenshots and a video before merge.
- [ ] Hold the operator actions. A9 needs provider sandbox credentials. A10 needs Toss Payments test keys. A11 needs the Seoul cloud account, Nitro-capable host, KMS key, and DNS access for `openedu4u.com`. A12 needs lawyer-reviewed text and PlayMCP, Claude, and ChatGPT developer accounts. An owner whose action is missing reports a blocker and does not build a workaround.

### Track the external gates

Each gate is an answer or action from outside the program. No PR before A9 waits on any gate.

| Gate | What it settles | What unblocks it | Waits on it |
|---|---|---|---|
| G0. Phase 0 pilot | Agent-to-agent match agreement rate and human consent rate measured with real Open Edu test tutors and real private agents. | 10 seeded Open Edu tutor cards and real pilot runs reported by `tutor-agent stats`. | Go-live. Building does not wait. |
| G1. Verification provider | Multi-track verification stack by `TutorCategory`: (1) **Korean tutors**: standard 간편인증 (PASS/Kakao) + free **국세청 사업자등록 상태조회 Open API** (`data.go.kr`); (2) **Foreign residents in Korea**: passport/ARC eKYC + **visa work-eligibility check** (F-2/F-4/F-5/F-6 eligible; restricted E-2/tourist flagged privately, raw docs never stored); (3) **Overseas online tutors**: global passport eKYC (Stripe Identity/Persona/Sumsub) + RAM-only credential PDF check (`credential_pdf.rs`). **개인과외교습자** is NOT mandatory for foreign/overseas/adult tutors, and **CODEF is NOT required**. | Operator selects domestic 간편인증 + global eKYC vendor and gets free NTS Open API key. | A9 |
| G2. Hosting and DNS (Cost-Effective MVP) | **Primary MVP topology (same as Verify.co):** **Railway** (2 services: `tutor-agent` + `tutor-enclave` via `deploy/railway.toml` & `deploy/railway.enclave.toml`) + **Supabase Seoul (`ap-northeast-2`)** Postgres 17. Alternative: single Seoul VPS + Docker Compose + Caddy (`deploy/compose.yml`). **AWS Nitro Enclaves are deferred** to Phase 2 / enterprise scale. | Operator creates Railway project + Supabase Seoul DB and adds DNS CNAME for `agent.openedu4u.com`. | A11 |
| G3. Toss Payments | Toss Payments test keys for A10 and live merchant review for go-live, confirming idempotent cancel API for refundable trial deposits. | Operator creates Toss developer account for test keys; live keys follow A12 legal pages online. | A10 (test keys), Go-live (live keys) |
| G4. Legal review and directories | Lawyer review of 학원법 (개인과외교습자 안내), 아청법 및 **형의 실효 등에 관한 법률** (플랫폼의 경찰청 범죄경력회보서 직접 수집 금지 및 트랙별 대체 배지 경계), 출입국관리법 (외국인 비자 취업가능 여부 안내), 개인정보보호법 consent and retention, 전자상거래법 refund terms, 직업안정법 boundary, and PlayMCP, Claude, and ChatGPT submission guidelines. | Written legal opinion and approved copy from Korean counsel. | A12 merge and Go-live |

- [ ] Record each gate answer with its date and source in `docs/research-verification.md` inside the PR that waits on it.
- [ ] When G1 drops a verification check, remove that check from `VERIFIED_CHECKS` and every page that lists it so the service never claims a check it did not run (decision 7).

### PR mechanics, for every PR

- [ ] Resolve the forge once. Default to `gh`; if `command -v origin` succeeds and Origin can resolve the repository, use `origin pr` for every PR operation. Record any fallback to `gh`. Never require `gt`.
- [ ] Run every `gh` command with the repository's isolated config directory (`GH_CONFIG_DIR=/Users/itdowork/.config/gh-estherrunstrict gh ...` when hosted under `estherrunstrict`). Never run `gh auth switch`.
- [ ] Open the PR ready, never draft, per **Opening a PR**. Use `gh pr create --base <base-branch>`. A stack child targets its parent branch.
- [ ] Run `scripts/check.sh` once before the PR-facing push. Push with hooks on.
- [ ] Add a crate only when Appendix D lists its repository. To add another crate, measure its stars, last push, and license with `gh api repos/<owner>/<name>` that day, add the row to Appendix D in the same PR, and pass `cargo deny check`.
- [ ] Count a PR as verified only when the `check` job on GitHub Actions passed at its head SHA. A local pass is not enough.
- [ ] Reread the diff and cut filler before each commit, because `/deslop` is not installed. Run `/no-comments` before review.
- [ ] Triage every review-bot comment per `~/.claude/skills/poteto-mode/references/bugbot-triage.md`.
- [ ] Rebase onto the parent branch before the code-ready report and babysit. Keep that merge base in fix rounds. Rebase again only at merge prep, on a `git merge-tree` conflict, on a CI failure that comes from a change below, or when a known concurrent change to the same files lands.
- [ ] Never commit `.env`, `*.key`, OAuth client secrets, provider keys, Toss keys, enclave keys, KMS ciphertexts, real tutor documents, or real learner records. `fixtures/` holds synthetic personas only.
- [ ] Put `CARGO_TARGET_DIR` under `/Volumes/ORICO/.agent-openedu-build/`, never on the internal disk, and delete per-PR worktrees once merged.

### Verdict and merge, for every PR

- [ ] A full swarm runs once, at the code-ready head. Another full swarm runs only for new behavior, a redesign, or a large new diff. A rebase, a merge-conflict resolution, or a minor fix gets a single verifier at the new head, and a wording-only change gets none. Run each full swarm per `~/.claude/skills/swarm/SKILL.md`. One gates lane. The ten live lanes from the PR's **Verify, live** block. The perf lane from its **Verify, perf** block. Two or more audit lanes, each with its own focus, that read the diff and the receipts and distrust the PR body. One audit lane in every PR from A1 to A12 hunts for a privacy hole, meaning raw constraints written, exact floor or ceiling leaked, PII in logs, or an inversion break. The root audits the receipts in the merge-ready report before the verdict.
- [ ] Judge every finding by the execution playbook's blocking rule. The verdict is clean when none blocks. A failure on trunk behavior in a lane marked `Regression lane against trunk.` is recorded against trunk and does not block the PR. A new head gets a fresh verdict, except for results that stay valid under the patch-id rule in `~/.claude/skills/poteto-mode/playbooks/shipping.md`.
- [ ] Stop at verified. Hand each PR to the operator with its verdict. After the handoff, nobody pushes without the operator's go. A restack that leaves a PR's `git patch-id` unchanged keeps its verdict.

### Boot recipe, for every live lane

Each live lane runs in its own git worktree at the PR head, with its own Postgres 17 database and its own local enclave stand-in, so lanes do not share state. Drive web pages through `ego-browser`, MCP and A2A endpoints through `curl` or the CLI test harness, and commands through a shell.

- [ ] Build once per head. Run `CARGO_TARGET_DIR=/Volumes/ORICO/.agent-openedu-build/target cargo build --release` and copy `tutor-agent` and, from A4 on, `tutor-enclave` to `/Volumes/ORICO/.agent-openedu-build/<head SHA>/`. Every lane of that head runs those binaries.
- [ ] `git fetch origin <head-branch> && git worktree add /Volumes/ORICO/.agent-openedu-build/wt-<pr-id>-l<n> <head SHA>`.
- [ ] `createdb agent_openedu_<pr-id>_l<n>`, set `DATABASE_URL` to that database, then run `tutor-agent migrate`.
- [ ] From A4 on, start the stand-in with `tutor-enclave serve --listen 127.0.0.1:<port A> --provider fake --keys ephemeral --app-origin http://127.0.0.1:<port B>`. Wait until `GET /v1/health` returns 200.
- [ ] Run `tutor-agent serve --port <port B>` with `ENCLAVE_URL=http://127.0.0.1:<port A>`, `ENCLAVE_ATTESTATION=local`, `PAYMENT_GATEWAY=fake` from A6 on, and `PUBLIC_ORIGIN=http://127.0.0.1:<port B>`. Wait until `GET /api/health` returns 200.
- [ ] Deliver input only through `ego-browser`, the MCP or A2A HTTP endpoints, or the CLI named in the lane. Read-only diagnostics are `psql` queries, the app server log, and the stand-in stdout and stderr.
- [ ] Save every screenshot or terminal capture to `/Volumes/ORICO/.agent-openedu-build/swarm-<pr-id>/worker-<n>/<slug>.png` (or `.txt` for CLI lanes) and return the paths with the report.
- [ ] Stop both servers, run `dropdb agent_openedu_<pr-id>_l<n>`, and remove the worktree when the lane ends.

## Set up the Rust workspace and CI (A0)

**Depends on.** None.

**Files.**

- [ ] Create `Cargo.toml` as a four-member workspace (`crates/engine`, `crates/enclave`, `crates/enclave-server`, `crates/app`), `rust-toolchain.toml`, and `deny.toml` copied from `/Volumes/ORICO/verifyco`.
- [ ] Create `crates/engine/Cargo.toml` and `crates/engine/src/lib.rs`, `crates/enclave/Cargo.toml` and `crates/enclave/src/lib.rs`, and `crates/enclave-server/Cargo.toml` and `crates/enclave-server/src/main.rs` as minimal `#![forbid(unsafe_code)]` stubs.
- [ ] Create `crates/app/Cargo.toml`, `crates/app/src/main.rs`, `crates/app/src/lib.rs`, `crates/app/src/config.rs`, `crates/app/src/http/mod.rs`, and `crates/app/src/http/health.rs`.
- [ ] Create `scripts/check.sh`, `.github/workflows/ci.yml` (with `postgres:17`), `.env.example`, `.gitignore`, `AGENTS.md`, and `README.md`.

**Build.**

- [ ] Build the `tutor-agent` binary with `clap` supporting `serve` and `migrate` subcommands, and a stub `tutor-enclave` binary.
- [ ] `tutor-agent serve` starts an `axum` server where `GET /api/health` pings Postgres through `sqlx` and returns `{"db":"ok"}` on 200 or `{"db":"error"}` on 503.
- [ ] `scripts/check.sh` runs `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo nextest run`, and `cargo deny check` in order.
- [ ] Put `#![forbid(unsafe_code)]` at the top of every workspace crate and `[profile.release] panic = "abort"` in root `Cargo.toml`.
- [ ] Copy `AGENTS.md` privacy and harness rules adapted from `/Volumes/ORICO/verifyco/AGENTS.md`, naming `CARGO_TARGET_DIR=/Volumes/ORICO/.agent-openedu-build/target`.

**You see.**

- [ ] After `createdb agent_openedu && cargo run -p app -- serve`, `curl -s http://127.0.0.1:3000/api/health` prints `{"db":"ok"}`.

**Verify, unit.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] `crates/app/tests/health.rs` verifies 200 with healthy Postgres and 503 when the database is unreachable. Run `scripts/check.sh`.

**Verify, live.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Ten lanes on `claude-opus-5-5-high` at the PR head, per the boot recipe.

- [ ] Lane 1. Regression lane against trunk. Trunk has no app. Record that, then run `scripts/check.sh` and `tutor-agent serve` in a fresh worktree at the head. Save `a0-l1-fresh.txt`. Pass when `scripts/check.sh` exits 0 and `/api/health` returns 200 with `{"db":"ok"}`.
- [ ] Lane 2. Point `DATABASE_URL` at a stopped port and call `/api/health`. Save `a0-l2-db-down.txt`. Pass when status is 503 and the JSON marks `db` failed.
- [ ] Lane 3. Add a temporary GPL crate to `Cargo.toml` and run `cargo deny check`. Save `a0-l3-deny-license.txt`. Pass when exit code is non-zero and output names the offending crate.
- [ ] Lane 4. Add a temporary git-sourced dependency and run `cargo deny check`. Save `a0-l4-deny-source.txt`. Pass when exit code is non-zero.
- [ ] Lane 5. Add a temporary `unsafe {}` block in `crates/engine/src/lib.rs` and run `scripts/check.sh`. Save `a0-l5-forbid-unsafe.txt`. Pass when compilation fails on `forbid(unsafe_code)`.
- [ ] Lane 6. Add a temporary unused variable in `crates/app/src/main.rs` and run `scripts/check.sh`. Save `a0-l6-clippy.txt`. Pass when clippy fails with `-D warnings`.
- [ ] Lane 7. Build the release binary and run `tutor-agent serve --port 3107`. Save `a0-l7-release.txt`. Pass when `/api/health` returns 200.
- [ ] Lane 8. Run `tutor-agent serve` with `DATABASE_URL` unset. Save `a0-l8-no-env.txt`. Pass when the command prints `DATABASE_URL` and exits non-zero.
- [ ] Lane 9. Create `.env` and `secrets.key`, then run `git status --ignored`. Save `a0-l9-ignored.txt`. Pass when `.env`, `*.key`, and `target` are ignored.
- [ ] Lane 10. Inspect the PR GitHub Actions `check` job at the head SHA. Save `a0-l10-ci.png`. Pass when `check` is green at the exact head SHA.

**Verify, perf.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Metric. Warm-cache `scripts/check.sh` duration and `/api/health` latency. Trunk has no app, so measure absolute values at the head only.
- [ ] Probe. Run `time scripts/check.sh` 3 times and `curl -w "%{time_total}\n" http://127.0.0.1:3000/api/health` 20 times.
- [ ] Baseline. Record first that trunk has no app.
- [ ] Rule. Fail when median `scripts/check.sh` exceeds 120 seconds or `/api/health` p95 exceeds 50 ms.

**Review gate.** None. A0 is not review-gated.

**Merge.**

- [ ] Root's clean verdict at the exact head SHA.
- [ ] Review comments triaged per `~/.claude/skills/poteto-mode/references/bugbot-triage.md`.
- [ ] Rebased onto `main` after the verdict, patch-id unchanged.
- [ ] The root appends A0 to the stack and the operator lands it bottom-up.

## Build the pure tutor-seeker matching and banding engine (A1)

**Depends on.** A0. Decisions 3, 5, 6, and 8 apply here.

**Files.**

- [ ] Create `crates/engine/src/types.rs`, `crates/engine/src/taxonomy.rs`, `crates/engine/src/band.rs`, `crates/engine/src/match_eval.rs`, and edit `crates/engine/src/lib.rs`.
- [ ] Create `fixtures/engine/pair-fit.json`, `fixtures/engine/pair-fit.expected.json`, `fixtures/engine/pair-gap.json`, and `fixtures/engine/pair-gap.expected.json`.
- [ ] Create `crates/engine/tests/match_eval.rs` and `crates/engine/tests/no_inversion.rs`.
- [ ] Create `crates/app/src/cli/engine.rs` and `crates/app/src/cli/bench.rs`, and wire them into `crates/app/src/main.rs`.

**Build.**

- [ ] Keep `crates/engine/Cargo.toml` dependent on `serde` only, with zero I/O, clock, database, or logging crates.
- [ ] Define `Won(i64)` (`MAX_HOURLY_WON = 1_000_000`), `SlotMask([u64; 3])` (168 hourly slots in a week), `Modality` (`Online`, `InPerson`, `Hybrid`), `DistrictBand`, and `AgeBand` (`ElemLower`, `ElemUpper`, `Middle`, `High`, `AdultExec`) in `types.rs`.
- [ ] Encode Open Edu's taxonomy in `taxonomy.rs`. Define `LearnerProfile` (FLCAS anxiety band, WTC band, 5 dimension scores `1..=5`, and the 8 `LearnerArchetype` variants from `openedu/assessment-data.js`), `TutorArchetype` (`TypeAWarm`, `TypeBAcademic`, `TypeCMentoring` from `openedu/teachers.html`), and `GoalTrack` (`FluencyFirst`, `AcademicLearner`, `Balanced`, `DaechiLevelTest`, `BusinessConversation`, `Presentation`, `ToeicSpeaking`, `Opic`).
- [ ] Define `SeekerConstraints` (private max hourly budget `Won`, `LearnerProfile`, `GoalTrack`, `SlotMask`, `Modality`, `DistrictBand`) and `TutorConstraints` (private min hourly floor `Won`, `TutorArchetype`, supported tracks, `SlotMask`, `Modality`, `DistrictBand`, `open_edu_affiliated: bool`, `CredentialChecks`).
- [ ] Write `band::coarse_fee(Won)` on a ₩20,000/hr grid (`NARROWEST_FEE_BAND = 20_000`) in `band.rs`. Both seeker max budget and tutor min floor pass through `coarse_fee` before overlap is computed, so repeated-room budget probing cannot narrow the counterparty below one band.
- [ ] Write `evaluate_match(&SeekerConstraints, &TutorConstraints)` in `match_eval.rs` returning `MatchOutcome { report: MatchReport, seeker_private: PrivateAdvice, tutor_private: PrivateAdvice }`. `MatchReport` contains only `fit_tier` (`StrongFit`, `GoodFit`, `PartialFit`, `NoFit`), `fee_compatibility` (`StrongOverlap`, `TightOverlap`, `SmallGap`, `OutOfRange`), a coarse `suggested_fee_band`, `overlapping_slot_count`, `curriculum_fit_band`, `open_edu_affiliated`, and `verification_summary`. It never holds either side's exact budget, exact floor, or per-party check failure detail.
- [ ] Write `project_public_card(&TutorConstraints)` returning `PublicTutorCard` with coarse fee band, masked availability density, archetypes, tracks, and `open_edu_affiliated`, omitting `min_floor_won` and exact open slot list.
- [ ] Add `tutor-agent engine <fixture>` and `tutor-agent bench engine` CLI subcommands.

**You see.**

- [ ] `cargo run -q -p app -- engine fixtures/engine/pair-fit.json` prints a `MatchReport` and two `PrivateAdvice` blocks matching `fixtures/engine/pair-fit.expected.json`.

**Verify, unit.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] `crates/engine/tests/match_eval.rs` verifies fixture equality, deterministic tie-breaking, symmetric `CredentialChecks` enforcement, and that serialized `MatchReport` JSON contains no key named `max_budget`, `min_floor`, or `failed_checks`. Run `scripts/check.sh`.
- [ ] `crates/engine/tests/no_inversion.rs` sweeps 10,000 generated pairs and repeated-room budget sweeps, failing if knowing one party's exact `Won` input and the `MatchReport` narrows the other party's exact `Won` value below `NARROWEST_FEE_BAND`.

**Verify, live.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Ten lanes on `claude-opus-5-5-high` at the PR head, per the boot recipe.

- [ ] Lane 1. Regression lane against trunk. Trunk has no engine command. Record that, then run `tutor-agent engine fixtures/engine/pair-fit.json` at the head. Save `a1-l1-fit.txt`. Pass when output equals `pair-fit.expected.json`.
- [ ] Lane 2. Run `tutor-agent engine fixtures/engine/pair-gap.json` where seeker budget is below tutor floor. Save `a1-l2-gap.txt`. Pass when `fee_compatibility` is `OutOfRange` and neither exact rate appears.
- [ ] Lane 3. Sweep seeker max budget by ₩1,000 steps across a ₩20,000 band boundary. Save `a1-l3-band-edge.txt`. Pass when `MatchReport` changes only on the ₩20,000 coarse grid edge.
- [ ] Lane 4. Toggle `open_edu_affiliated` between `true` and `false` on an otherwise identical tutor fixture. Save `a1-l4-affiliation.txt`. Pass when `fit_tier` and compatibility score are identical and only `open_edu_affiliated` changes (decision 8).
- [ ] Lane 5. Give a pair with zero overlapping slots in `SlotMask`. Save `a1-l5-no-slots.txt`. Pass when `fit_tier` is `NoFit` and `overlapping_slot_count` is 0.
- [ ] Lane 6. Give negative or above-cap `Won` amounts in a fixture. Save `a1-l6-bounds.txt`. Pass when the CLI rejects the input with a field error and exits non-zero.
- [ ] Lane 7. Run `tutor-agent engine` twice on `pair-fit.json` and `diff` outputs. Save `a1-l7-deterministic.txt`. Pass when `diff` produces no output.
- [ ] Lane 8. Inspect `crates/engine/Cargo.toml`. Save `a1-l8-deps.txt`. Pass when `serde` is the only runtime dependency.
- [ ] Lane 9. Run `cargo nextest run -p engine no_inversion --no-capture`. Save `a1-l9-inversion.txt`. Pass when all 10,000 pairs and repeated-room sweeps pass and the seed is printed.
- [ ] Lane 10. Run `tutor-agent engine --public-card fixtures/engine/pair-fit.json`. Save `a1-l10-public-card.txt`. Pass when `PublicTutorCard` omits `min_floor_won` and prints only the coarse fee band.

**Verify, perf.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Metric. Execution time of `evaluate_match` across 10,000 evaluations. Trunk has no engine, so measure absolute p95 at the head only.
- [ ] Probe. Run `tutor-agent bench engine --iterations 10000` 3 times with the release binary.
- [ ] Baseline. Record first that trunk has no engine.
- [ ] Rule. Fail when p95 per match evaluation exceeds 0.5 ms.

**Review gate.** None. A1 is not review-gated.

**Merge.**

- [ ] Root's clean verdict at the exact head SHA.
- [ ] Review comments triaged per `~/.claude/skills/poteto-mode/references/bugbot-triage.md`.
- [ ] Rebased onto A0 after the verdict, patch-id unchanged.
- [ ] The root appends A1 to the stack and the operator lands it bottom-up.

## Build the anonymous banded tutor directory and discovery index (A2)

**Depends on.** A1. Decision 8 applies here.

**Files.**

- [ ] Create `crates/engine/src/rank.rs` and export it in `crates/engine/src/lib.rs`.
- [ ] Create `migrations/0001_directory.sql`.
- [ ] Create `crates/app/src/directory/mod.rs` and `crates/app/src/directory/repo.rs`.
- [ ] Create `crates/app/src/cli/directory.rs` and `fixtures/directory/tutors-seed.json`.
- [ ] Create `crates/app/tests/directory_repo.rs`.

**Build.**

- [ ] Define `rank_candidates(query, cards)` in `crates/engine/src/rank.rs` as a pure deterministic scorer using explicit published weights (goal track match, learner-tutor archetype fit, modality and district match, coarse fee band overlap, slot density, verification badge). `open_edu_affiliated` is excluded from the score calculation by construction (decision 8).
- [ ] Create `migrations/0001_directory.sql` with `agent_principals` (`id uuid PK`, `role text CHECK (role IN ('seeker', 'tutor'))`, `api_key_hash bytea UNIQUE` 32B, `agent_card_url text`, `card_mode text CHECK (card_mode IN ('hosted', 'federated_a2a'))`, `status text`, `created_at`) and `tutor_cards` (`tutor_id uuid PK REFERENCES agent_principals`, `card_json jsonb`, `fee_band_min_won bigint`, `fee_band_max_won bigint`, `modality text`, `district_band text`, `open_edu_affiliated boolean NOT NULL`, `verification_badge text`, `active boolean`, `updated_at`). Add CHECK constraints rejecting any `card_json` that contains forbidden keys (`min_floor_won`, `phone`, `email`, `kakao_id`) and forbidding negative or unbanded fees.
- [ ] Implement `DirectoryStore` in `crates/app/src/directory/repo.rs` supporting idempotent `upsert_tutor_card`, `pause_tutor_card`, and `search_tutors` with deterministic cursor pagination.
- [ ] Add `tutor-agent directory register`, `tutor-agent directory search`, and `tutor-agent directory seed fixtures/directory/tutors-seed.json` CLI commands.

**You see.**

- [ ] `tutor-agent directory seed fixtures/directory/tutors-seed.json && tutor-agent directory search --track fluency_first --modality online` prints ranked `PublicTutorCard` JSON rows with `open_edu_affiliated` visible and zero contact PII.

**Verify, unit.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] `crates/app/tests/directory_repo.rs` checks on real Postgres that forbidden PII keys are rejected at both app boundary and DB CHECK constraint, that `upsert_tutor_card` is idempotent, and that `open_edu_affiliated` never alters rank order. Run `scripts/check.sh`.

**Verify, live.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Ten lanes on `claude-opus-5-5-high` at the PR head, per the boot recipe.

- [ ] Lane 1. Regression lane against trunk. Trunk has no directory command. Record that, then seed `tutors-seed.json` and run a filtered search at the head. Save `a2-l1-search.txt`. Pass when results match expected rank order and include `open_edu_affiliated`.
- [ ] Lane 2. Submit a tutor card payload containing `phone` or `min_floor_won`. Save `a2-l2-reject-pii.txt`. Pass when rejected with a validation error and zero rows written.
- [ ] Lane 3. Register two identical tutors differing only by `open_edu_affiliated` (`true` vs `false`). Save `a2-l3-neutral-rank.txt`. Pass when both receive the exact same score and deterministic ID tie-break.
- [ ] Lane 4. Pause a tutor card and repeat search. Save `a2-l4-pause.txt`. Pass when the paused tutor disappears from search results.
- [ ] Lane 5. Re-run `tutor-agent directory seed` twice on the same database. Save `a2-l5-idempotent.txt`. Pass when row count stays unchanged.
- [ ] Lane 6. Search with a modality and district filter that matches zero tutors. Save `a2-l6-empty.txt`. Pass when CLI returns an empty JSON array and exit code 0.
- [ ] Lane 7. Attempt raw SQL insert of a `tutor_cards` row containing `"min_floor_won"` via `psql`. Save `a2-l7-db-check.txt`. Pass when Postgres rejects the insert via CHECK constraint.
- [ ] Lane 8. Run `tutor-agent migrate` twice on an empty DB. Save `a2-l8-migrate.txt`. Pass when second run succeeds with zero pending migrations.
- [ ] Lane 9. Search with an invalid `GoalTrack` slug. Save `a2-l9-invalid-track.txt`. Pass when CLI prints allowed tracks and exits non-zero.
- [ ] Lane 10. Dump `tutor_cards` with `pg_dump` after seeding and grep for any synthetic raw phone or floor rate from the generator. Save `a2-l10-dump-clean.txt`. Pass when zero matches appear.

**Verify, perf.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Metric. `search_tutors` query and ranking latency over 10,000 active tutor cards. Trunk has no directory, so measure absolute p95 at the head only.
- [ ] Probe. Seed 10,000 synthetic tutor cards via `tutor-agent directory seed --count 10000` and time 200 filtered searches.
- [ ] Baseline. Record first that trunk has no directory.
- [ ] Rule. Fail when p95 exceeds 25 ms on local Postgres.

**Review gate.** None. A2 is not review-gated.

**Merge.**

- [ ] Root's clean verdict at the exact head SHA.
- [ ] Review comments triaged per `~/.claude/skills/poteto-mode/references/bugbot-triage.md`.
- [ ] Rebased onto A1 after the verdict, patch-id unchanged.
- [ ] The root appends A2 to the stack and the operator lands it bottom-up.

## Build the blind match room state machine with sealed constraints (A3)

**Depends on.** A1. Decisions 3, 4, 6, and 9 apply here.

**Files.**

- [ ] Create `crates/app/src/rooms/mod.rs`, `crates/app/src/rooms/state.rs`, `crates/app/src/rooms/seal.rs`, `crates/app/src/rooms/compute.rs`, and `crates/app/src/rooms/repo.rs`.
- [ ] Create `migrations/0002_rooms.sql`.
- [ ] Create `crates/app/src/cli/room.rs` and edit `crates/app/src/cli/bench.rs`.
- [ ] Create `crates/app/tests/rooms_repo.rs`.

**Build.**

- [ ] Model `RoomStatus` as `CREATED`, `WAITING_FOR_COUNTERPARTY`, `NEGOTIATING`, `AWAITING_HUMAN_CONSENT`, `PENDING_PAYMENT`, `HELD`, `CONNECTED`, `DECLINED`, and `EXPIRED` in `state.rs`. Define `Side` (`Seeker`, `Tutor`), `VerificationLevel` (`SelfDeclared`, `Verified(BTreeSet<CheckKind>)`), and `HoldState` (`FlaggedSeeker`, `FlaggedTutor`, `FlaggedBoth`, `DisclosedSeeker`, `DisclosedTutor`).
- [ ] Implement pure `transition(&Room, &RoomEvent) -> Result<Transition, TransitionError>` returning `Direct { next, effects }` or `NeedsCombine(PendingCombine)` where `PendingCombine` is a linear proof token, mirroring `/Volumes/ORICO/verifyco/crates/app/src/rooms/state.rs`.
- [ ] Enforce `LevelMismatch` on any submit whose `VerificationLevel` differs from the room's declared level (decision 6), and enforce `MAX_PROPOSAL_ROUNDS = 5` during `NEGOTIATING` (decision 9).
- [ ] Copy the `RoomKey` (32 random bytes, `ZeroizeOnDrop`, redacted `Debug`), 28-byte AES-256-GCM `key_check`, SHA-256 `ParticipantToken`, and AAD-bound `sealed_inputs` encryption pattern from `verifyco/crates/app/src/rooms/seal.rs`.
- [ ] Write `migrations/0002_rooms.sql` (`match_rooms`, `room_parties`, `sealed_inputs`, `proposal_rounds`, `room_events`) with strict Postgres CHECK constraints, `FOR UPDATE` row locking in `repo.rs`, and atomic deletion of `sealed_inputs` whenever a room transitions to `CONNECTED`, `DECLINED`, or `EXPIRED` (7-day TTL).
- [ ] Add `tutor-agent room create|submit|propose|accept|consent|expire|inspect` and `tutor-agent bench room` CLI commands.

**You see.**

- [ ] Creating a room, submitting sealed seeker and tutor constraints, exchanging 1 proposal round, and recording both human consents transitions the room to `CONNECTED` and leaves `SELECT count(*) FROM sealed_inputs` equal to 0.

**Verify, unit.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] `crates/app/src/rooms/state.rs` tests every valid transition, rejects every invalid transition, enforces `LevelMismatch`, and caps proposals at round 5. Run `scripts/check.sh`.
- [ ] `crates/app/tests/rooms_repo.rs` checks on real Postgres that wrong `RoomKey` leaves the room unchanged, concurrent second submits evaluate once, and terminal transitions delete `sealed_inputs` atomically.

**Verify, live.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Ten lanes on `claude-opus-5-5-high` at the PR head, per the boot recipe.

- [ ] Lane 1. Regression lane against trunk. Trunk has no rooms. Record that, then run the full CLI lifecycle (`create -> submit seeker -> submit tutor -> propose -> accept -> human consent x2`) at the head. Save `a3-l1-happy.txt`. Pass when status is `CONNECTED` and `sealed_inputs` count is 0.
- [ ] Lane 2. After seeker submit, dump Postgres with `pg_dump` and grep for the fixture's `max_budget_won` and contact handle. Save `a3-l2-no-plaintext.txt`. Pass when neither appears anywhere in the dump.
- [ ] Lane 3. Submit tutor constraints with a 1-byte flipped `RoomKey`. Save `a3-l3-wrong-key.txt`. Pass when rejected, room remains `WAITING_FOR_COUNTERPARTY`, and seeker ciphertext stays intact.
- [ ] Lane 4. Fire two concurrent tutor submits from two shells against the same room. Save `a3-l4-concurrent.txt`. Pass when one succeeds, one fails cleanly, and `room_events` records one `SECOND_SUBMITTED` row.
- [ ] Lane 5. Submit 6 consecutive proposal rounds in `NEGOTIATING`. Save `a3-l5-round-cap.txt`. Pass when round 6 is rejected with `RoundLimitExceeded`.
- [ ] Lane 6. Backdate `created_at` by 7 days via `psql` and run `tutor-agent room expire`. Save `a3-l6-expire.txt`. Pass when status becomes `EXPIRED` and `sealed_inputs` count is 0.
- [ ] Lane 7. Submit a tutor input with `SELF_DECLARED` into a `VERIFIED` room. Save `a3-l7-level-mismatch.txt`. Pass when rejected with `LevelMismatch`.
- [ ] Lane 8. Decline a room during `NEGOTIATING`. Save `a3-l8-decline.txt`. Pass when status becomes `DECLINED` and `sealed_inputs` are deleted.
- [ ] Lane 9. Inspect debug logs during the full happy path. Save `a3-l9-logs-clean.txt`. Pass when no `RoomKey`, exact budget, exact floor, or contact handle appears in logs.
- [ ] Lane 10. Query `room_events` after Lane 1. Save `a3-l10-events.txt`. Pass when transitions have timestamps and no amount or PII column exists in `room_events`.

**Verify, perf.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Metric. Latency of the second submit transaction (decrypt, evaluate, persist banded report, delete or retain per phase). Trunk has no rooms, so measure absolute p95 at the head only.
- [ ] Probe. Run `tutor-agent bench room --rooms 500` on local Postgres with the release binary.
- [ ] Baseline. Record first that trunk has no rooms.
- [ ] Rule. Fail when p95 exceeds 30 ms.

**Review gate.** None. A3 is not review-gated.

**Merge.**

- [ ] Root's clean verdict at the exact head SHA.
- [ ] Review comments triaged per `~/.claude/skills/poteto-mode/references/bugbot-triage.md`.
- [ ] Rebased onto A1 after the verdict, patch-id unchanged.
- [ ] The root appends A3 to the stack and the operator lands it bottom-up.

## Build the stateless verification enclave and local stand-in (A4)

**Depends on.** A1. Decisions 3, 4, 6, and 7 apply here.

**Files.**

- [ ] Create `crates/enclave/src/{lib,secret,keys,token,session,combine}.rs` and `crates/enclave/src/provider/{mod,fake,verify_record}.rs`.
- [ ] Create `fixtures/provider/` personas (`verified-native`, `verified-bilingual`, `openedu-staff`, `unregistered-tutor`, `expired-visa`, `seeker-verified`, `cancel`, `timeout`).
- [ ] Create `crates/enclave-server/src/{main,api,local,dev}.rs` (zero-logging `hyper` HTTP/1.1 server).
- [ ] Create `crates/app/src/enclave/mod.rs` (`EnclaveClient` + `HttpEnclave`) and `crates/app/src/cli/enclave.rs`.
- [ ] Create `crates/enclave/tests/{provider_fake,session,token}.rs` and `crates/app/tests/enclave_client.rs`.

**Build.**

- [ ] Enforce zero logging and zero disk writes in `crates/enclave` and `crates/enclave-server`. Neither crate depends on `sqlx`, `tracing`, `log`, or `axum`. Set a custom panic hook in `tutor-enclave` that writes only `enclave panic\n` (decision 3).
- [ ] Define `Secret<T>` (`Zeroize`, `ZeroizeOnDrop`, redacted `Debug`, no `Serialize`), `CredentialProvider` trait (`start`, `fetch`), and deterministic `FakeProvider` reading compile-time embedded fixtures.
- [ ] Implement `EnclaveKeys` (Ed25519 `SigningKey` + `Aes256Gcm` + `KeyId`), `KeyRing`, `AttestationDocument` (`Local` and `Nitro` variants), and `verify_attestation(doc, policy, nonce)` mirroring `verifyco/crates/enclave/src/keys.rs`.
- [ ] Implement non-JWT Base64url JSON tokens in `token.rs`. `PartyToken` (`k = "v1:party"`) binds `room_id`, `side`, `level`, and AES-256-GCM sealed coarse constraints + credential pass flags under Ed25519 signature verified strictly over raw bytes before JSON parsing. `MatchToken` (`k = "v1:match"`) carries a 24-hour signed `MatchReport` and mutual contact release payload only when `outcome` is `Connected` (never `Held`).
- [ ] Implement `SessionStore` (32-byte random `SessionId`, 10-minute TTL, `DEFAULT_MAX_SESSIONS = 4096`, `RemoveOnDrop` cleanup guard) and `combine` + `refresh` endpoints in `crates/enclave-server/src/api.rs` (`/v1/health`, `/v1/attestation`, `/v1/sessions`, `/v1/combine`, `/v1/refresh`, plus `/dev/approve/<handle>` enabled only when `--provider fake`).
- [ ] Implement `EnclaveClient` and `HttpEnclave` in `crates/app/src/enclave/mod.rs`, refusing `ENCLAVE_ATTESTATION=local` when `AGENT_ENV=production`.

**You see.**

- [ ] Starting `tutor-enclave serve --provider fake --keys ephemeral` and running `tutor-agent enclave smoke` attests the key, mints seeker and tutor `PartyToken`s, combines them into a verified `MatchToken`, and refreshes it cleanly.

**Verify, unit.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] `crates/enclave/tests/{provider_fake,session,token}.rs` and `crates/app/tests/enclave_client.rs` test signature verification, tampered AAD rejection, nonce mismatch rejection, private-first `Held` outcome on `unregistered-tutor`, session expiry, and production refusal of `local` attestation. Run `scripts/check.sh`.

**Verify, live.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Ten lanes on `claude-opus-5-5-high` at the PR head, per the boot recipe.

- [ ] Lane 1. Regression lane against trunk. Trunk has no enclave server. Record that, then run `tutor-enclave serve` and `tutor-agent enclave smoke` at the head. Save `a4-l1-smoke.txt`. Pass when attestation, mint, combine, and refresh all succeed.
- [ ] Lane 2. Run `tutor-agent enclave smoke --tutor unregistered-tutor`. Save `a4-l2-held.txt`. Pass when `combine` returns `Held`, tutor sees the failed check privately, and `MatchToken` is not minted.
- [ ] Lane 3. Tamper one byte of a `PartyToken` payload and call `/v1/combine`. Save `a4-l3-tamper.txt`. Pass when enclave rejects the token before JSON parsing with 400.
- [ ] Lane 4. Pass two `PartyToken`s with mismatched `room_id` or `VerificationLevel`. Save `a4-l4-mismatch.txt`. Pass when `/v1/combine` rejects with 400.
- [ ] Lane 5. Call `/v1/attestation` with a fresh nonce and verify echo. Save `a4-l5-attest.txt`. Pass when returned nonce matches and Ed25519 signature validates.
- [ ] Lane 6. Start `tutor-enclave` with `AGENT_ENV=production --provider fake`. Save `a4-l6-prod-refuse.txt`. Pass when process exits non-zero immediately.
- [ ] Lane 7. Run `cargo tree -p enclave -p enclave-server` and grep for `sqlx`, `tracing`, `log`. Save `a4-l7-zero-log-deps.txt`. Pass when zero matches appear.
- [ ] Lane 8. Run `tutor-enclave` in a read-only working directory and execute 10 sessions. Save `a4-l8-readonly.txt`. Pass when all sessions succeed with zero file writes and stdout shows only the startup line.
- [ ] Lane 9. Trigger `/dev/approve/<handle>` cancellation persona (`cancel`). Save `a4-l9-cancel.txt`. Pass when session terminates with `cancelled` and is removed from memory.
- [ ] Lane 10. Expire a `MatchToken` TTL and call `/v1/refresh`. Save `a4-l10-refresh.txt`. Pass when enclave issues a freshly signed `MatchToken` and rejects refreshing a `Held` token.

**Verify, perf.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Metric. End-to-end `/v1/combine` latency (decrypt 2 `PartyToken`s, evaluate match, sign `MatchToken`) over local HTTP. Trunk has no enclave, so measure absolute p95 at the head only.
- [ ] Probe. Run `tutor-agent enclave bench --requests 1000` against local `tutor-enclave`.
- [ ] Baseline. Record first that trunk has no enclave.
- [ ] Rule. Fail when p95 exceeds 15 ms.

**Review gate.** None. A4 is not review-gated.

**Merge.**

- [ ] Root's clean verdict at the exact head SHA.
- [ ] Review comments triaged per `~/.claude/skills/poteto-mode/references/bugbot-triage.md`.
- [ ] Rebased onto A1 after the verdict, patch-id unchanged.
- [ ] The root appends A4 to the stack and the operator lands it bottom-up.

## Build the A2A v1.0 async task engine, push webhooks, and MCP client adapter (A5)

**Depends on.** A2, A3, and A4. Decisions 1, 4, 5, 8, and 9 apply here.

**Files.**

- [ ] Create `migrations/0003_agent_a2a_oauth.sql`.
- [ ] Create `crates/app/src/agent/{mod,a2a_schema,a2a_tasks,a2a_push,a2a_handlers,mcp_adapter,oauth}.rs`.
- [ ] Create `crates/app/src/http/{a2a,mcp,oauth}.rs` and edit `crates/app/src/http/mod.rs`.
- [ ] Create `fixtures/agent/seeker-tutor-a2a-transcript.json` and `crates/app/tests/agent_protocols.rs`.

**Build.**

- [ ] Publish the A2A v1.0 Agent Card at `GET /.well-known/agent-card.json` (plus `GET /llms.txt`) declaring `supportedInterfaces`, `capabilities` (`streaming: true`, `pushNotifications: true`, `stateTransitionHistory: true`), OAuth 2.1 and bearer `securitySchemes`, skills (`discover_tutors`, `register_tutor_agent`, `negotiate_match_room`, `verify_and_handoff`), and the custom A2A Extension URI `https://agent.openedu4u.com/ext/blind-match/v1` (negotiated via `A2A-Extensions` header) specifying `no_inversion` ₩20,000/hr banding, sealed constraints, 5-round cap, and human-only auth.
- [ ] Implement the A2A v1.0 durable task engine in `a2a_tasks.rs` and `migrations/0003_agent_a2a_oauth.sql` (`a2a_tasks`, `a2a_push_configs`, `oauth_clients`, `oauth_tokens` hashed) mapping `RoomStatus` 1-to-1 onto official A2A v1.0 `TaskState` values (`CREATED` to `SUBMITTED`, `WAITING_FOR_COUNTERPARTY` to `WORKING`, `NEGOTIATING` to `INPUT_REQUIRED`, `AWAITING_HUMAN_CONSENT`, `PENDING_PAYMENT`, and `HELD` to `AUTH_REQUIRED`, `CONNECTED` to `COMPLETED`, `DECLINED` to `REJECTED`, `EXPIRED` to `CANCELED`).
- [ ] Implement A2A v1.0 JSON-RPC methods at `POST /a2a` covering `message/send`, `message/stream` (SSE), `tasks/get`, `tasks/cancel`, `tasks/resubscribe` (SSE), and `tasks/pushNotificationConfig/{set,get,delete}` so multi-day Seeker-Agent and Tutor-Agent negotiations advance asynchronously without polling.
- [ ] Implement HMAC-signed async Push Notification delivery in `a2a_push.rs` (with SSRF protection blocking private IP ranges and loopback outside test mode, bounded exponential retry, and zero private constraint leakage) to wake up both hosted webhooks and federated external A2A Tutor Agents when a counterparty submits or a human consents.
- [ ] Emit typed A2A `Artifact` payloads for `PublicTutorCard` lists, banded `MatchReport`, structured `ProposalRound`, and the final signed `MatchToken` upon `COMPLETED`, and emit an out-of-band handoff URL (`agent.openedu4u.com/r/{token}#<key>` or `auth.agent.openedu4u.com/s/{session_id}`) whenever a task pauses in `AUTH_REQUIRED` (decision 4).
- [ ] Implement OAuth 2.1 with PKCE (`/.well-known/oauth-authorization-server`, `/.well-known/oauth-protected-resource`, `/oauth/authorize`, `/oauth/token`) for personal AI agent clients.
- [ ] Implement a thin Remote MCP Streamable HTTP adapter at `POST /mcp` (MCP spec `2026-07-28`) delegating every tool call directly to the A2A task engine (`search_tutors`, `publish_tutor_card`, `open_match_room`, `submit_sealed_constraints`, `get_match_report`, `propose_trial_slot`, `respond_proposal`, `request_human_consent`), marking read-only tools with `readOnlyHint: true` and mapping A2A `AUTH_REQUIRED` to MCP URL-mode elicitation.

**You see.**

- [ ] A Seeker Agent calling `POST /a2a` (`message/send`) and a federated Tutor Agent receiving an async Push Notification webhook discover fit, exchange sealed constraints, settle a trial slot in 1 round (`INPUT_REQUIRED`), and both pause in `AUTH_REQUIRED` with valid human-consent handoff URLs, while an MCP client running the same flow over `POST /mcp` receives identical banded artifacts and URL-mode elicitation.

**Verify, unit.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] `crates/app/tests/agent_protocols.rs` tests A2A Agent Card schema, `A2A-Extensions` negotiation, every `RoomStatus` to `TaskState` mapping, SSE `message/stream` and `tasks/resubscribe`, signed Push Notification delivery and SSRF rejection, OAuth 2.1 PKCE, MCP adapter parity, and cross-protocol Seeker-MCP to Tutor-A2A negotiation. Run `scripts/check.sh`.

**Verify, live.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Ten lanes on `claude-opus-5-5-high` at the PR head, per the boot recipe.

- [ ] Lane 1. Regression lane against trunk. Trunk has no `/a2a` or `/mcp`. Record that, then run the full Seeker-A2A to Tutor-A2A async negotiation flow with a live webhook receiver at the head. Save `a5-l1-a2a-flow.txt`. Pass when tasks progress `SUBMITTED -> WORKING -> INPUT_REQUIRED -> AUTH_REQUIRED`, signed webhooks fire at each transition, and both sides get consent URLs.
- [ ] Lane 2. Run a cross-protocol flow where Seeker uses the Remote MCP adapter (`POST /mcp`) and Tutor runs as a federated A2A agent (`POST /a2a` + push webhook). Save `a5-l2-mcp-a2a.txt`. Pass when Seeker receives MCP URL-mode elicitation and Tutor receives A2A `AUTH_REQUIRED` for the same room.
- [ ] Lane 3. Fetch `/.well-known/agent-card.json` and `/llms.txt`. Save `a5-l3-discovery.txt`. Pass when both return 200, advertise `streaming`, `pushNotifications`, `https://agent.openedu4u.com/ext/blind-match/v1`, and Open Edu disclosure.
- [ ] Lane 4. Subscribe via `POST /a2a` `tasks/resubscribe` SSE while the counterparty submits constraints in another shell. Save `a5-l4-sse.txt`. Pass when the SSE stream emits the `INPUT_REQUIRED` event and banded `MatchReport` artifact live.
- [ ] Lane 5. Attempt to register a push notification webhook pointing to `http://169.254.169.254/latest/meta-data/` or `http://127.0.0.1:5432/`. Save `a5-l5-ssrf.txt`. Pass when `tasks/pushNotificationConfig/set` rejects private and loopback targets with 400.
- [ ] Lane 6. Inspect every A2A JSON-RPC response, SSE event, push webhook body, and MCP tool response across the full flow. Save `a5-l6-no-leak.txt`. Pass when zero exact budget ceilings, exact rate floors, or phone/Kakao contacts appear.
- [ ] Lane 7. Send 6 `INPUT_REQUIRED` proposal rounds between two A2A agents. Save `a5-l7-round-cap.txt`. Pass when round 6 is rejected with a structured error naming the 5-round limit.
- [ ] Lane 8. Call `POST /a2a` and `POST /mcp` without a valid OAuth bearer token, and attempt cross-principal `tasks/get` on another user's task ID. Save `a5-l8-auth-idor.txt`. Pass when unauthenticated calls return 401 and cross-principal access returns 403.
- [ ] Lane 9. Verify `POST /mcp` `tools/list` annotations and replay an already-used PKCE code. Save `a5-l9-mcp-oauth.txt`. Pass when read-only tools declare `readOnlyHint: true` and PKCE code replay fails with 400.
- [ ] Lane 10. Verify `publish_tutor_card` rejects a tutor bio containing a raw phone number or `min_floor_won` field over both A2A and MCP. Save `a5-l10-pii-block.txt`. Pass when both return 400 and write zero rows.

**Verify, perf.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Metric. `POST /a2a` (`message/send`) and `POST /mcp` (`search_tutors` and `submit_sealed_constraints`) round-trip p95 latency, plus push webhook dispatch latency. Trunk has no agent endpoints, so measure absolute p95 at the head only.
- [ ] Probe. Execute 500 authenticated `search_tutors` calls and 200 A2A `message/send` task transitions with local webhook delivery against localhost with the release binary.
- [ ] Baseline. Record first that trunk has no `/a2a` or `/mcp`.
- [ ] Rule. Fail when `search_tutors` p95 exceeds 35 ms, `message/send` p95 exceeds 50 ms, or webhook dispatch p95 exceeds 100 ms.

**Review gate.** None. A5 is not review-gated.

**Merge.**

- [ ] Root's clean verdict at the exact head SHA.
- [ ] Review comments triaged per `~/.claude/skills/poteto-mode/references/bugbot-triage.md`.
- [ ] Rebased onto A4 after the verdict, patch-id unchanged.
- [ ] The root appends A5 to the stack and the operator lands it bottom-up.

## Add refundable trial-deposit payments and automated refund sweep (A6)

**Depends on.** A3. Decisions 4 and 9 apply here.

**Files.**

- [ ] Create `migrations/0004_payments.sql`.
- [ ] Create `crates/app/src/payments/{mod,gateway,confirm,refund,fake}.rs`.
- [ ] Create `crates/app/src/http/pay.rs`, `crates/app/src/cli/refunds.rs`, and `crates/app/templates/checkout.html`.
- [ ] Edit `crates/app/src/http/mod.rs`, `crates/app/src/main.rs`, and `crates/app/src/rooms/repo.rs`.
- [ ] Create `crates/app/tests/payments.rs`.

**Build.**

- [ ] Copy the `PaymentGateway` trait (`confirm`, `cancel`, `fetch`, `verify_webhook`, `widget`), `FakeGateway` (with DB-backed fault injection `fake_gateway_faults` and `fake_gateway_calls`), and idempotent refund policy from `/Volumes/ORICO/verifyco/crates/app/src/payments/`.
- [ ] Create `migrations/0004_payments.sql` (`payments`, `payment_webhooks`, `fake_gateway_calls`, `fake_gateway_faults`) with zero payer PII columns, partial unique index `payments_one_confirmed_per_room`, and `(status = 'REFUNDED') = (refunded_at IS NOT NULL)`.
- [ ] Require payment confirmation only when a paid room (`TRIAL_DEPOSIT_WON > 0`) advances from `PENDING_PAYMENT` on human checkout (`GET /r/{token}/checkout`, `POST /api/pay/confirm`, `POST /api/pay/webhook`). Webhooks deduplicate via `payment_webhooks` and authoritatively `fetch` from the gateway.
- [ ] Wire the 5-minute background sweep in `tutor-agent serve` to expire overdue rooms, mark paid expired or declined rooms `REFUND_DUE` atomically, execute idempotent cancels (`Idempotency-Key: refund-<payment_id>`), retry up to 5 times with backoff before marking `REFUND_FAILED`, and sweep opened results after `RESULT_RETENTION_DAYS`.
- [ ] Add `tutor-agent refunds list --failed`, `tutor-agent refunds retry <payment_id>`, and `tutor-agent bench pay` CLI commands.

**You see.**

- [ ] A human confirms a fake trial deposit on `/r/{token}/checkout`, expires the room after 7 days, runs the refund sweep, and sees `payments.status = 'REFUNDED'` with exactly one `cancel` call recorded.

**Verify, unit.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] `crates/app/tests/payments.rs` tests confirm idempotency, authoritative webhook verification, duplicate webhook dedupe, fault-injected refund retry backoff, and `REFUND_FAILED` operator retry. Run `scripts/check.sh`.

**Verify, live.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Ten lanes on `claude-opus-5-5-high` at the PR head, per the boot recipe.

- [ ] Lane 1. Regression lane against trunk. Trunk has no checkout route. Record that, then complete fake checkout on `/r/{token}/checkout` via `ego-browser` at the head. Save `a6-l1-checkout.png`. Pass when room advances out of `PENDING_PAYMENT` and one `CONFIRMED` payment row exists.
- [ ] Lane 2. Expire a paid waiting room and run the sweep. Save `a6-l2-auto-refund.txt`. Pass when payment becomes `REFUNDED` and `room_events` records one `REFUNDED` event.
- [ ] Lane 3. Enable `fake_gateway_faults` for `cancel` with `remaining = 2` and run sweep cycles. Save `a6-l3-retry.txt`. Pass when the third attempt succeeds with the same idempotency key and transitions to `REFUNDED`.
- [ ] Lane 4. Exhaust 5 refund attempts under persistent fault, clear the fault, and run `tutor-agent refunds retry <id>`. Save `a6-l4-manual-retry.txt`. Pass when status moves from `REFUND_FAILED` to `REFUNDED`.
- [ ] Lane 5. Send the same payment webhook event twice concurrently. Save `a6-l5-webhook-dedupe.txt`. Pass when `payment_webhooks` holds one row and room confirms once.
- [ ] Lane 6. Send a webhook with an invalid signature. Save `a6-l6-bad-sig.txt`. Pass when status is 401 and no payment state changes.
- [ ] Lane 7. Attempt to confirm a payment with an altered amount lower than `TRIAL_DEPOSIT_WON`. Save `a6-l7-amount-mismatch.txt`. Pass when rejected with 400.
- [ ] Lane 8. Decline a paid room before both humans approve. Save `a6-l8-decline-refund.txt`. Pass when payment is marked `REFUND_DUE` and refunded on sweep.
- [ ] Lane 9. Inspect `payments` schema and rows via `psql`. Save `a6-l9-no-pii.txt`. Pass when zero card number, name, phone, or email columns exist.
- [ ] Lane 10. Screenshot `/r/{token}/checkout` at 375 px mobile viewport via `ego-browser`. Save `a6-l10-mobile.png`. Pass when refundable deposit rules and CTA fit with zero horizontal scroll.

**Verify, perf.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Metric. Webhook processing p95 across 500 fake webhook calls. Trunk has no payments, so measure absolute p95 at the head only.
- [ ] Probe. Run `tutor-agent bench pay --webhooks 500` on local Postgres with the release binary.
- [ ] Baseline. Record first that trunk has no payments.
- [ ] Rule. Fail when p95 exceeds 20 ms.

**Review gate.** The operator reviews before merge, because `/r/{token}/checkout` introduces a human payment interaction.

- [ ] Copy lane 1 and lane 10 screenshots into `docs/media/a6-review-checkout.png` and `docs/media/a6-review-mobile.png`.
- [ ] Record a 30 to 60 second video of the fake checkout and refund flow in a lane worktree. Save it as `docs/media/a6-review.mp4`.
- [ ] Post the screenshots and the video in chat. Stop at merge-ready. Wait for the operator's go.

**Merge.**

- [ ] Root's clean verdict at the exact head SHA.
- [ ] Review comments triaged per `~/.claude/skills/poteto-mode/references/bugbot-triage.md`.
- [ ] Rebased onto A3 after the verdict, patch-id unchanged.
- [ ] The root appends A6 to the stack and the operator lands it bottom-up.

## Build the human consent, enclave verification, and handoff web pages (A7)

**Depends on.** A4, A5, and A6. Decisions 3, 4, 6, 7, and 8 apply here.

**Files.**

- [ ] Create `crates/app/src/http/room.rs` and `crates/app/src/http/directory.rs`.
- [ ] Create `crates/app/templates/{base,start,connect_guide,method,consent,return,waiting,hold,report,expired,missing}.html`.
- [ ] Create `crates/app/static/{room.js,room.css}`.
- [ ] Create `crates/enclave-server/templates/{identity,approve,notice}.html` and `crates/enclave-server/static/{auth.js,auth.css}`.
- [ ] Create `crates/app/tests/web_flow.rs`.

**Build.**

- [ ] Build `/` (explainer for seeker and tutor AI agent connection, copying Open Edu clean visual tone and mobile-first 375 px layout) and `/method` (published deterministic matching formula and Open Edu neutrality rule, per decision 8).
- [ ] Build `/r/{token}#<key>` consent landing opened from MCP URL-mode elicitation or A2A `AUTH_REQUIRED`. `room.js` reads `#key` from `location.hash` into tab `sessionStorage` and sends it only in POST bodies, never in URL paths or query strings.
- [ ] Display on `/r/{token}/consent` what stays hidden (exact budget ceiling, exact tutor floor, raw credentials), the room's `VerificationLevel`, `open_edu_affiliated` disclosure, agreed trial slot and banded fee, and an explicit human approval button.
- [ ] For `VERIFIED` rooms, hand off the browser to `ENCLAVE_ORIGIN/s/{session_id}` served directly by `tutor-enclave` (strict self-only CSP) so identity and credential approval happen on the enclave origin without the app ever seeing raw inputs (decision 3 and 4).
- [ ] Build private-first `/r/{token}/hold` (flagged party sees their missing or failed check privately and chooses to reverify, disclose, or withdraw; counterparty sees only a neutral waiting notice) and `/r/{token}/report` (displays connected trial schedule, curriculum summary, and mutual contact channel only after `CONNECTED`, backed by the 24-hour refreshable `MatchToken`).

**You see.**

- [ ] Opening both seeker and tutor elicitation URLs in two `ego-browser` tabs, completing enclave approval and human consent on both sides, renders the matching connected trial handoff card on both tabs.

**Verify, unit.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] `crates/app/tests/web_flow.rs` checks every route status, CSP headers, `Referrer-Policy: no-referrer`, missing-fragment handling, private-first hold rendering, and zero key or raw amount leakage in HTML responses or server logs. Run `scripts/check.sh`.

**Verify, live.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Ten lanes on `claude-opus-5-5-high` at the PR head, per the boot recipe.

- [ ] Lane 1. Regression lane against trunk. Trunk has no human consent pages. Record that, then run the full two-agent plus two-human verified flow with two `ego-browser` pages at the head. Save `a7-l1-flow.png`. Pass when both humans see the same trial slot and mutual contact channel after both approve.
- [ ] Lane 2. Screenshot seeker consent page `/r/{token}/consent`. Save `a7-l2-consent.png`. Pass when hidden items, `VerificationLevel`, and `open_edu_affiliated` disclosure are visible above the CTA.
- [ ] Lane 3. Open `/r/{token}` with `#key` stripped. Save `a7-l3-no-key.png`. Pass when the page explains the link is incomplete and disables submission.
- [ ] Lane 4. Open `/r/{token}/report` after only the seeker has consented. Save `a7-l4-waiting.png`. Pass when the waiting page shows the 7-day expiry line and zero tutor contact details.
- [ ] Lane 5. Run a `VERIFIED` room with tutor persona `unregistered-tutor`. Save `a7-l5-hold.png`. Pass when tutor sees the failed check privately and seeker sees a neutral hold naming zero checks.
- [ ] Lane 6. Inspect HTML source and browser network logs on `/r/{token}/report` and enclave `/s/{session_id}`. Save `a7-l6-source.txt`. Pass when no exact budget ceiling, exact tutor floor, or raw identity hits the app origin.
- [ ] Lane 7. Run the entire human consent and enclave flow at 375 px viewport. Save `a7-l7-mobile.png`. Pass when every screen fits with zero horizontal overflow.
- [ ] Lane 8. Open `/method` and verify formula transparency. Save `a7-l8-method.png`. Pass when all matching weights and the `open_edu_affiliated` zero-boost rule render clearly.
- [ ] Lane 9. Open an `EXPIRED` room URL. Save `a7-l9-expired.png`. Pass when the page explains expiry and refund status without leaking sealed data.
- [ ] Lane 10. Simulate `sessionStorage` loss on return from enclave redirect. Save `a7-l10-recovery.png`. Pass when the page shows a clean recovery prompt asking the user to reopen the original handoff link from their agent.

**Verify, perf.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Metric. Time from the second human's final consent click to the connected handoff card rendering on localhost. Trunk has no pages, so measure absolute p95 at the head only.
- [ ] Probe. Execute the two-page flow 20 times through `ego-browser` and record `performance.now()` around final submit.
- [ ] Baseline. Record first that trunk has no pages.
- [ ] Rule. Fail when p95 exceeds 1 second on localhost.

**Review gate.** The operator reviews before merge, because A7 introduces the entire human-facing web UI and enclave verification pages.

- [ ] Copy lane 1, lane 2, lane 5, and lane 7 screenshots into `docs/media/a7-review-flow.png`, `docs/media/a7-review-consent.png`, `docs/media/a7-review-hold.png`, and `docs/media/a7-review-mobile.png`.
- [ ] Record a 30 to 60 second video of the end-to-end two-agent plus two-human flow in a lane worktree. Save it as `docs/media/a7-review.mp4`.
- [ ] Post the screenshots and the video in chat. Stop at merge-ready. Wait for the operator's go.

**Merge.**

- [ ] Root's clean verdict at the exact head SHA.
- [ ] Review comments triaged per `~/.claude/skills/poteto-mode/references/bugbot-triage.md`.
- [ ] Rebased onto A6 (with A4 and A5 merged below) after the verdict, patch-id unchanged.
- [ ] The root appends A7 to the stack and the operator lands it bottom-up.

## Add funnel stats, rate limits, proxy trust, and production fail-closed checks (A8)

**Depends on.** A7.

**Files.**

- [ ] Create `migrations/0005_telemetry_indexes.sql`.
- [ ] Create `crates/app/src/cli/stats.rs`, `crates/app/src/cli/seed.rs`, `crates/app/src/http/funnel.rs`, `crates/app/src/http/limit.rs`, and `crates/app/templates/limited.html`.
- [ ] Edit `crates/app/src/config.rs`, `crates/app/src/http/mod.rs`, and `crates/app/src/main.rs`.
- [ ] Create `crates/app/tests/stats.rs` and `crates/app/tests/limit.rs`.

**Build.**

- [ ] Implement `tutor-agent stats --since <date>` reading only `room_events` and `payments` to print rooms created, agent-agreement rate, 7-day human-consent accept rate (excluding rooms still inside 7 days from the denominator), median hours to connection, and refund completion rate.
- [ ] Add `TrustedProxies` CIDR parsing, CSRF `origin_guard`, `Referrer-Policy: no-referrer`, HSTS for HTTPS `PUBLIC_ORIGIN`, and in-memory sliding-window `RateLimiter` (room creation per IP and per OAuth client, MCP tool bursts, enclave sessions per IP and per day, global `ENCLAVE_DAILY_CAP`), logging `rate limited route=<template>` with zero IP addresses or tokens.
- [ ] Implement `AGENT_ENV=production` fail-closed validation in `config.rs` refusing `PAYMENT_GATEWAY=fake`, `test_*` Toss keys, `ENCLAVE_ATTESTATION=local`, `http://` `PUBLIC_ORIGIN` or `ENCLAVE_ORIGIN`, and empty `TRUSTED_PROXIES`.
- [ ] Add covering funnel indexes in `0005_telemetry_indexes.sql` mirroring `verifyco/migrations/0006_perf_indexes.sql`.

**You see.**

- [ ] After seeding 3 rooms with 2 connected within 7 days, `tutor-agent stats` prints `accept_rate 0.67`, and exceeding the room-creation limit returns HTTP 429 or `/limited`.

**Verify, unit.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] `crates/app/tests/stats.rs` and `crates/app/tests/limit.rs` verify funnel math (including pending and late rooms), proxy header trust boundaries, rate-limit thresholds, and every production fail-closed guard. Run `scripts/check.sh`.

**Verify, live.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Ten lanes on `claude-opus-5-5-high` at the PR head, per the boot recipe.

- [ ] Lane 1. Regression lane against trunk. Trunk is A7 and has no stats or rate limits. Record that, then run 3 rooms (2 connected) and call `tutor-agent stats` at the head. Save `a8-l1-stats.txt`. Pass when output shows 3 created, 2 connected, and `accept_rate 0.67`.
- [ ] Lane 2. Burst `open_match_room` past the per-IP hourly cap. Save `a8-l2-ratelimit.txt`. Pass when request 11 returns 429 and server logs contain `rate limited` with no IP or token.
- [ ] Lane 3. Spoof `X-Forwarded-For` from an untrusted source IP. Save `a8-l3-proxy-spoof.txt`. Pass when spoofed header is ignored and rate limit still applies to the real peer IP.
- [ ] Lane 4. Start `tutor-agent serve` with `AGENT_ENV=production` and `ENCLAVE_ATTESTATION=local`. Save `a8-l4-fail-closed-attest.txt`. Pass when startup aborts non-zero naming `ENCLAVE_ATTESTATION`.
- [ ] Lane 5. Start `tutor-agent serve` with `AGENT_ENV=production` and `PAYMENT_GATEWAY=fake`. Save `a8-l5-fail-closed-pay.txt`. Pass when startup aborts non-zero naming `PAYMENT_GATEWAY`.
- [ ] Lane 6. Start `tutor-agent serve` with `AGENT_ENV=production` and empty `TRUSTED_PROXIES`. Save `a8-l6-fail-closed-proxy.txt`. Pass when startup aborts non-zero naming `TRUSTED_PROXIES`.
- [ ] Lane 7. Send a cross-origin POST to `/r/{token}/consent` without matching `Origin`. Save `a8-l7-csrf.txt`. Pass when `origin_guard` rejects with 403.
- [ ] Lane 8. Run `tutor-agent stats` on an empty database and with a future `--since` date. Save `a8-l8-empty-stats.txt`. Pass when zeros print cleanly with no division error.
- [ ] Lane 9. Trigger `/limited` in `ego-browser` at 375 px viewport. Save `a8-l9-limited.png`. Pass when user-friendly Korean cooldown message fits cleanly without overflow.
- [ ] Lane 10. Inspect `crates/app/src/cli/stats.rs` source. Save `a8-l10-stats-source.txt`. Pass when queries touch only `room_events` and `payments` and never `sealed_inputs`.

**Verify, perf.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Metric. `tutor-agent stats` runtime on 100,000 seeded rooms, plus `/api/health` overhead with middleware enabled compared against A7 trunk.
- [ ] Probe. Seed 100,000 rooms with `tutor-agent seed 100000` and run `time tutor-agent stats` 3 times. Interleave 50 `/api/health` requests at trunk and head.
- [ ] Baseline. Record trunk's `/api/health` p95 first and note that trunk has no `stats`.
- [ ] Rule. Fail when median `tutor-agent stats` exceeds 2 seconds or `/api/health` p95 regresses by more than 20% over trunk.

**Review gate.** The operator reviews before merge, because `/limited` adds a new user-facing error page.

- [ ] Copy lane 9 screenshot into `docs/media/a8-review-limited.png`.
- [ ] Record a 30 to 60 second video showing rate-limit recovery and `tutor-agent stats` output. Save it as `docs/media/a8-review.mp4`.
- [ ] Post the screenshots and the video in chat. Stop at merge-ready. Wait for the operator's go.

**Merge.**

- [ ] Root's clean verdict at the exact head SHA.
- [ ] Review comments triaged per `~/.claude/skills/poteto-mode/references/bugbot-triage.md`.
- [ ] Rebased onto A7 after the verdict, patch-id unchanged.
- [ ] The root appends A8 to the stack and the operator lands it bottom-up.

## Integrate the live Korean identity and tutor verification provider (A9)

**Depends on.** A7 and Gate G1 (operator provides written provider answers and sandbox credentials). Decisions 3, 4, and 7 apply here.

**Files.**

- [ ] Create `crates/enclave/src/provider/codef.rs`, `crates/enclave/src/provider/codef_products.rs`, and `docs/research-verification.md`.
- [ ] Edit `crates/enclave/src/provider/mod.rs`, `crates/enclave/Cargo.toml`, `crates/enclave-server/Cargo.toml`, `crates/app/src/config.rs`, and `fixtures/provider/**`.
- [ ] Create `crates/enclave/tests/provider_contract.rs`.

**Build.**

- [ ] Implement the live `CredentialProvider` adapter inside `crates/enclave/src/provider/` using `reqwest` with `rustls` (TLS terminates inside the enclave), supporting two-way 간편인증 identity confirmation plus the G1-confirmed public business or 개인과외교습자 registration checks.
- [ ] Zeroize all OAuth tokens, RSA buffers, and raw provider responses on drop via `zeroize`; never write responses to disk or stderr (decision 3).
- [ ] Update `VERIFIED_CHECKS` defaults in `config.rs` and `fixtures/provider/**` to match exactly what G1 confirmed works in sandbox (decision 7).
- [ ] Record G1 answers, product endpoints, call counts, and sandbox verification evidence in `docs/research-verification.md`.

**You see.**

- [ ] Running `tutor-enclave serve --provider codef-sandbox` and completing a verified room completes sandbox two-way 간편인증 and mints a signed `PartyToken` with zero raw payload logged or persisted.

**Verify, unit.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] `crates/enclave/tests/provider_contract.rs` verifies request framing, percent-decoded response parsing, timeout handling, and buffer zeroization against recorded sanitized sandbox fixtures. Run `scripts/check.sh`.

**Verify, live.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Ten lanes on `claude-opus-5-5-high` at the PR head, per the boot recipe (substituting `--provider codef-sandbox` for lanes 2 to 6).

- [ ] Lane 1. Regression lane against trunk. Run the fake-provider verified flow at trunk and head. Save `a9-l1-regression.txt`. Pass when fake flow stays green and matches trunk behavior.
- [ ] Lane 2. Run a live sandbox identity plus tutor-registration check through `tutor-enclave`. Save `a9-l2-sandbox-ok.txt`. Pass when `PartyToken` is minted with expected checks cleared.
- [ ] Lane 3. Trigger sandbox two-way continuation (`CF-03002`) and complete approval. Save `a9-l3-two-way.txt`. Pass when session advances cleanly without duplicate API calls.
- [ ] Lane 4. Trigger sandbox cancellation and timeout paths. Save `a9-l4-cancel-timeout.txt`. Pass when `AUTH_FAILED` records the exact reason and drops the session.
- [ ] Lane 5. Inspect enclave stdout, stderr, and disk during sandbox run. Save `a9-l5-zero-leak.txt`. Pass when zero identity fields, bearer tokens, or JSON payloads appear.
- [ ] Lane 6. Start `tutor-enclave` with `AGENT_ENV=production --provider codef-sandbox`. Save `a9-l6-prod-refuse.txt`. Pass when process refuses sandbox in production and exits non-zero.
- [ ] Lane 7. Verify `cargo tree -p enclave -p enclave-server` still contains zero `sqlx`, `tracing`, or `log`. Save `a9-l7-deps.txt`. Pass when zero matches appear.
- [ ] Lane 8. Verify `VERIFIED_CHECKS` in `config.rs` matches `docs/research-verification.md` and `fixtures/provider/**`. Save `a9-l8-check-sync.txt`. Pass when lists are identical.
- [ ] Lane 9. Run `git status --ignored` with `enclave.env` holding sandbox keys. Save `a9-l9-secrets-ignored.txt`. Pass when no credential file is tracked.
- [ ] Lane 10. Run a full verified room where seeker and tutor both pass sandbox checks and connect. Save `a9-l10-e2e.png`. Pass when `CONNECTED` report displays verified badges matching `VERIFIED_CHECKS`.

**Verify, perf.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Metric. End-to-end provider fetch latency in sandbox and fake-provider baseline compared to trunk.
- [ ] Probe. Run 10 sandbox fetches (head only) and 50 fake fetches interleaved between trunk and head.
- [ ] Baseline. Record trunk fake-provider p95 first and note that trunk has no sandbox provider.
- [ ] Rule. Fail when fake-provider p95 regresses more than 20% over trunk or sandbox fetch median exceeds 15 seconds.

**Review gate.** None. A9 is not review-gated.

**Merge.**

- [ ] Root's clean verdict at the exact head SHA.
- [ ] Review comments triaged per `~/.claude/skills/poteto-mode/references/bugbot-triage.md`.
- [ ] Rebased onto `main` after A7 merged and Gate G1 cleared, patch-id unchanged.
- [ ] The operator lands A9.

## Integrate Toss Payments for live trial deposits and idempotent refunds (A10)

**Depends on.** A6 and Gate G3 (operator provides Toss Payments test keys).

**Files.**

- [ ] Create `crates/app/src/payments/toss.rs` (adapted from `/Volumes/ORICO/verifyco/crates/app/src/payments/toss.rs`).
- [ ] Edit `crates/app/src/payments/mod.rs`, `crates/app/src/http/pay.rs`, `crates/app/templates/checkout.html`, and `crates/app/tests/payments.rs`.

**Build.**

- [ ] Implement `TossGateway` with `POST /v1/payments/confirm`, idempotent `POST /v1/payments/{paymentKey}/cancel` (`Idempotency-Key: refund-<payment_id>`), authoritative `GET /v1/payments/{paymentKey}` on webhook receipt, and `TOSS_CHECKOUT_CSP` strictly scoped to the checkout route.
- [ ] Enforce production fail-closed check refusing `test_*` Toss keys when `AGENT_ENV=production`.

**You see.**

- [ ] Completing a Toss sandbox card checkout on `/r/{token}/checkout` confirms the trial deposit and cancelling on expiry refunds cleanly in Toss test console.

**Verify, unit.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] `crates/app/tests/payments.rs` tests Toss request signing, idempotency header propagation, authoritative fetch on webhook, and `test_*` rejection in production against a local HTTP stub. Run `scripts/check.sh`.

**Verify, live.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Ten lanes on `claude-opus-5-5-high` at the PR head, per the boot recipe (with `PAYMENT_GATEWAY=toss` and Toss test keys in lanes 2 to 7).

- [ ] Lane 1. Regression lane against trunk. Run fake-gateway checkout and refund at trunk and head. Save `a10-l1-regression.txt`. Pass when fake flow behaves identically.
- [ ] Lane 2. Complete Toss test-key checkout in `ego-browser`. Save `a10-l2-toss-confirm.png`. Pass when room exits `PENDING_PAYMENT` and `payments.provider = 'toss'`.
- [ ] Lane 3. Expire the Toss-paid room and run the refund sweep. Save `a10-l3-toss-refund.txt`. Pass when Toss cancel returns 200 and payment status becomes `REFUNDED`.
- [ ] Lane 4. Re-run cancel with the same `Idempotency-Key`. Save `a10-l4-idempotent.txt`. Pass when no double-refund error occurs.
- [ ] Lane 5. Replay a Toss `PAYMENT_STATUS_CHANGED` webhook twice. Save `a10-l5-webhook.txt`. Pass when second call is ignored and authoritative `GET` ran once.
- [ ] Lane 6. Inspect CSP header on `/r/{token}/checkout` vs `/r/{token}/consent`. Save `a10-l6-csp.txt`. Pass when Toss script origins are allowed only on `/checkout`.
- [ ] Lane 7. Start with `AGENT_ENV=production` and `TOSS_SECRET_KEY=test_sk_...`. Save `a10-l7-prod-refuse.txt`. Pass when startup exits non-zero.
- [ ] Lane 8. Cancel checkout on Toss widget and land on `/r/{token}/checkout/fail`. Save `a10-l8-fail-page.png`. Pass when room stays `PENDING_PAYMENT` with a clean retry link.
- [ ] Lane 9. Verify `payments` table holds zero card or payer PII after Toss checkout. Save `a10-l9-no-pii.txt`. Pass when only `payment_key` and `amount_won` are stored.
- [ ] Lane 10. Screenshot Toss checkout page at 375 px mobile viewport. Save `a10-l10-mobile.png`. Pass when widget and deposit notice fit cleanly without horizontal scroll.

**Verify, perf.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Metric. `FakeGateway` webhook p95 (trunk vs head) and Toss confirm round-trip latency against local stub (head only).
- [ ] Probe. Interleave `tutor-agent bench pay --webhooks 500` at trunk and head, then run 100 confirms against local Toss stub.
- [ ] Baseline. Record trunk's `bench pay` p95 first.
- [ ] Rule. Fail when `bench pay` p95 regresses by more than 20% over trunk or local stub confirm p95 exceeds 25 ms.

**Review gate.** The operator reviews before merge, because `/r/{token}/checkout` embeds the live Toss Payments widget.

- [ ] Copy lane 2, lane 8, and lane 10 screenshots into `docs/media/a10-review-toss.png`, `docs/media/a10-review-fail.png`, and `docs/media/a10-review-mobile.png`.
- [ ] Record a 30 to 60 second video of the Toss test checkout and cancel flow. Save it as `docs/media/a10-review.mp4`.
- [ ] Post the screenshots and the video in chat. Stop at merge-ready. Wait for the operator's go.

**Merge.**

- [ ] Root's clean verdict at the exact head SHA.
- [ ] Review comments triaged per `~/.claude/skills/poteto-mode/references/bugbot-triage.md`.
- [ ] Rebased onto `main` after A6 merged and Gate G3 cleared, patch-id unchanged.
- [ ] The operator lands A10.

## Package Seoul deployment, DNS cutover, Caddy TLS, and Nitro Enclave hosting (A11)

**Depends on.** A8 and Gate G2 (operator approves hosting topology, provisions Seoul cloud account and KMS key, and confirms DNS control for `openedu4u.com`).

**Files.**

- [ ] Create `deploy/{Dockerfile.app,Dockerfile.enclave,compose.yml,Caddyfile,railway.toml,agent-openedu.service,agent-enclave.service,release.sh,production.env.example,staging.env.example,README.md}` adapted from `/Volumes/ORICO/verifyco/deploy/`.
- [ ] Create `crates/enclave/src/attestation.rs` and `crates/enclave-server/src/nitro.rs` (vsock listener + AWS NSM attestation + KMS PCR key release).
- [ ] Edit `.github/workflows/ci.yml` to run `deploy/release.sh --check` and build the atomic release tarball on `v*` tags.

**Build.**

- [ ] Configure `Caddyfile` and `compose.yml` to terminate automatic HTTPS for `agent.openedu4u.com` -> `app:3000` and `auth.agent.openedu4u.com` -> `enclave:4000` on private bridge `172.30.0.0/24` with `read_only: true`, `cap_drop: [ALL]`, `no-new-privileges:true`, and `logging: driver: none` on `enclave`.
- [ ] Implement AWS Nitro Enclaves vsock transport and NSM attestation verification against pinned PCR0/PCR1/PCR2 (`ENCLAVE_ATTESTATION=nitro`), keeping `openedu4u.com` GitHub Pages DNS completely separate (`agent` and `auth.agent` records only).
- [ ] Provide atomic deploy and rollback via `deploy/release.sh` (symlink swap under `/opt/agent-openedu/current`) and `deploy/README.md` runbook covering all three `verifyco` topologies (Railway + Supabase Seoul, Seoul VPS + Docker Compose + Caddy, and AWS EC2 Nitro + systemd).

**You see.**

- [ ] `./deploy/release.sh --check` passes locally and in CI, staging boots over HTTPS on `agent.openedu4u.com` and `auth.agent.openedu4u.com`, and `curl -fsS https://agent.openedu4u.com/api/health` prints `{"db":"ok"}`.

**Verify, unit.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] `crates/enclave/tests/attestation.rs` verifies PCR policy matching and mismatch rejection on canned NSM COSE documents. Run `scripts/check.sh && deploy/release.sh --check`.

**Verify, live.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Ten lanes on `claude-opus-5-5-high` at the PR head, per the boot recipe (plus staging cloud verification where Gate G2 allows).

- [ ] Lane 1. Regression lane against trunk. Run `scripts/check.sh` at trunk and head, and run `deploy/release.sh --check` at head. Save `a11-l1-regression.txt`. Pass when both exit 0.
- [ ] Lane 2. Build both `deploy/Dockerfile.app` and `deploy/Dockerfile.enclave` images. Save `a11-l2-docker-build.txt`. Pass when both images build cleanly as non-root users (`uid 10001` and `10002`).
- [ ] Lane 3. Boot `deploy/compose.yml` locally with staging env. Save `a11-l3-compose.txt`. Pass when `/api/health` returns 200 and `enclave` container runs with read-only rootfs and zero log driver.
- [ ] Lane 4. Verify `app.env` and `enclave.env` secret separation. Save `a11-l4-secrets.txt`. Pass when `DATABASE_URL` and `TOSS_*` exist only in `app.env` and provider keys exist only in `enclave.env`.
- [ ] Lane 5. Test `deploy/release.sh deploy` followed by `deploy/release.sh rollback` in a scratch directory. Save `a11-l5-rollback.txt`. Pass when symlink atomically swaps back to previous release.
- [ ] Lane 6. Verify Nitro PCR mismatch rejection in staging enclave attestation. Save `a11-l6-pcr-reject.txt`. Pass when app refuses startup on wrong pinned PCR0.
- [ ] Lane 7. Verify HTTPS and HSTS headers on staging `agent.openedu4u.com` and `auth.agent.openedu4u.com`. Save `a11-l7-tls.txt`. Pass when valid TLS certs and `Strict-Transport-Security` appear on both origins.
- [ ] Lane 8. Confirm `https://openedu4u.com/` and `https://openedu4u.com/openedu/` remain unaffected after DNS record addition for `agent.openedu4u.com`. Save `a11-l8-root-untouched.txt`. Pass when root apex and `/openedu/` still return 200 from GitHub Pages.
- [ ] Lane 9. Verify `/.well-known/agent-card.json` and `/.well-known/oauth-protected-resource` over HTTPS on `agent.openedu4u.com`. Save `a11-l9-well-known.txt`. Pass when origins match `https://agent.openedu4u.com`.
- [ ] Lane 10. Test KakaoTalk in-app browser redirect from `agent.openedu4u.com` to `auth.agent.openedu4u.com` and back on iOS and Android. Save `a11-l10-inapp.png`. Pass when `#key` recovery and `sessionStorage` preserve the room state across app switching.

**Verify, perf.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Metric. TLS-terminated `/api/health` and `/.well-known/agent-card.json` p95 latency on staging, plus Docker image build size. Trunk has no deploy manifests, so measure absolute values at head only.
- [ ] Probe. Run 50 HTTPS requests against staging `agent.openedu4u.com/api/health` and inspect `docker images` sizes.
- [ ] Baseline. Record first that trunk has no deploy manifests.
- [ ] Rule. Fail when staging `/api/health` p95 exceeds 150 ms from Seoul or either runtime image exceeds 150 MB.

**Review gate.** None. A11 is not review-gated.

**Merge.**

- [ ] Root's clean verdict at the exact head SHA.
- [ ] Review comments triaged per `~/.claude/skills/poteto-mode/references/bugbot-triage.md`.
- [ ] Rebased onto `main` after A8 merged and Gate G2 cleared, patch-id unchanged.
- [ ] The operator lands A11.

## Add lawyer-reviewed legal pages, Open Edu disclosure, and MCP directory manifests (A12)

**Depends on.** A8, A11, and Gate G4 (written legal opinion and approved Korean copy from counsel).

**Files.**

- [ ] Create `crates/app/src/http/legal.rs` and `crates/app/templates/{privacy,terms,refund}.html`.
- [ ] Edit `crates/app/templates/{base,consent,method}.html` and `crates/app/static/room.js`.
- [ ] Create `docs/directories/{playmcp.json,claude-connector.json,chatgpt-app.json,submission-checklist.md}`.
- [ ] Create `crates/app/tests/legal.rs`.

**Build.**

- [ ] Publish lawyer-reviewed `/privacy`, `/terms`, and `/refund` routes linked from every page footer, reading `RESULT_RETENTION_DAYS` and `VERIFIED_CHECKS` dynamically from `Config` so legal pages never drift from runtime behavior.
- [ ] Include statutory Korean notices reviewed in Gate G4 covering 학원법 개인과외교습자 compliance notice, 아청법 scope notice, Open Edu 사업자등록번호 (`130-38-15883`) operator disclosure, and refund terms for trial deposits.
- [ ] Add minimal dismissible first-party cookie notice (`oe_client` cookie only, zero third-party trackers on consent or enclave pages).
- [ ] Prepare submission manifests and screenshots for Kakao PlayMCP, Claude Connectors (Duet), and ChatGPT Apps in `docs/directories/`.

**You see.**

- [ ] Every web page links `/privacy`, `/terms`, `/refund`, and `/method` in its footer, `/privacy` reflects `RESULT_RETENTION_DAYS`, and all three directory manifests validate cleanly.

**Verify, unit.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] `crates/app/tests/legal.rs` verifies 200 responses on `/privacy`, `/terms`, `/refund`, `/method`, footer links in every template, config-driven retention days, and valid JSON in `docs/directories/*.json`. Run `scripts/check.sh`.

**Verify, live.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked. Ten lanes on `claude-opus-5-5-high` at the PR head, per the boot recipe.

- [ ] Lane 1. Regression lane against trunk. Request `/privacy`, `/terms`, and `/refund` at trunk and head, then run the connected room flow at head. Save `a12-l1-regression.png`. Pass when trunk returns 404, head returns 200, and flow stays green.
- [ ] Lane 2. Diff `/privacy`, `/terms`, and `/refund` rendered text against counsel's approved files. Save `a12-l2-legal-diff.txt`. Pass when texts match verbatim.
- [ ] Lane 3. Open `/` in a fresh browser, dismiss cookie notice, and reload. Save `a12-l3-cookie.png`. Pass when notice shows once and browser stores only `oe_client`.
- [ ] Lane 4. Screenshot `/r/{token}/consent` with final lawyer-reviewed consent wording. Save `a12-l4-consent.png`. Pass when wording matches counsel's text and `VERIFIED_CHECKS`.
- [ ] Lane 5. Visit every template route and verify footer links. Save `a12-l5-footer.png`. Pass when all four links render on every page.
- [ ] Lane 6. View `/privacy`, `/terms`, and `/refund` at 375 px mobile viewport. Save `a12-l6-mobile.png`. Pass when zero horizontal overflow occurs.
- [ ] Lane 7. Set `RESULT_RETENTION_DAYS=14` and reload `/privacy`. Save `a12-l7-retention.png`. Pass when `/privacy` displays 14 days dynamically.
- [ ] Lane 8. Audit CSP headers and processor list on `/privacy` against actual outbound service calls. Save `a12-l8-processors.txt`. Pass when lists match exactly and zero analytics or ad origins are permitted.
- [ ] Lane 9. Load `/privacy`, `/terms`, `/refund`, and `/method` with JavaScript disabled. Save `a12-l9-no-js.png`. Pass when every document renders in full.
- [ ] Lane 10. Validate `docs/directories/{playmcp,claude-connector,chatgpt-app}.json` against required OAuth, privacy URL, and tool annotation fields. Save `a12-l10-manifests.txt`. Pass when all three manifests pass schema validation.

**Verify, perf.** Tests alone are not sufficient verification. A PR is verified only when its unit, live, and perf boxes are all checked.

- [ ] Metric. `/` page byte size and time to first byte at trunk and head.
- [ ] Probe. Fetch `/` 50 times at trunk and head, interleaved, recording response bytes and TTFB.
- [ ] Baseline. Record trunk's size and TTFB p95 first.
- [ ] Rule. Fail when head TTFB p95 exceeds trunk by more than 20% or `/` grows by more than 10 KB.

**Review gate.** The operator reviews before merge, because every page gains legal footers, a cookie notice, and final consent wording.

- [ ] Copy lane 1, lane 4, and lane 6 screenshots into `docs/media/a12-review-legal.png`, `docs/media/a12-review-consent.png`, and `docs/media/a12-review-mobile.png`.
- [ ] Record a 30 to 60 second video walking through `/`, `/method`, `/privacy`, `/terms`, `/refund`, and `/r/{token}/consent`. Save it as `docs/media/a12-review.mp4`.
- [ ] Post the screenshots and the video in chat. Stop at merge-ready. Wait for the operator's go.

**Merge.**

- [ ] Root's clean verdict at the exact head SHA.
- [ ] Review comments triaged per `~/.claude/skills/poteto-mode/references/bugbot-triage.md`.
- [ ] Rebased onto `main` after A8, A11, and Gate G4 cleared, patch-id unchanged.
- [ ] The operator lands A12.

## Close the program

- [ ] Every box above is checked with its evidence.
- [ ] Reply to the operator with the report `autopilot-stack.md` names.
- [ ] Go live only when every item below holds. The operator runs this box.
  - [ ] Gate G0 holds, with Phase 0 pilot metrics measured via `tutor-agent stats`.
  - [ ] Gate G1 answers are recorded, A9 is merged, and production verification provider contract is signed.
  - [ ] Gate G2 Nitro PCRs are pinned in production, `agent.openedu4u.com` and `auth.agent.openedu4u.com` pass HTTPS health checks, and `openedu4u.com` GitHub Pages stays green.
  - [ ] Gate G3 Toss live keys are active after PG review (using A12's live legal pages).
  - [ ] Gate G4 lawyer-reviewed text is live in A12, and Kakao PlayMCP, Claude Connectors, and ChatGPT Apps submissions are filed.
  - [ ] Two real humans with two real private AI agents complete one live `VERIFIED` room end to end, verify mutual contact release, and confirm a second expired room refunds automatically.
- [ ] Optionally add one outbound link from `/Volumes/ORICO/open_edu/openedu/index.html` to `https://agent.openedu4u.com` in a separate `open_edu` PR once live.

## Appendix A. Prototype evidence

No prototype ran for this plan. Four questions stay unproven, and the owning PR named below settles each with evidence before moving forward.

- **Whether ₩20,000/hr coarse fee banding still lets agents negotiate useful trial fees while passing `no_inversion`.** A1's owner runs `no_inversion.rs` and reports the tightest band width that passes 10,000 pairs and repeated-room sweeps before A5 and A7 freeze copy.
- **Whether Claude Duet, ChatGPT Dots, and Kakao PlayMCP handle MCP `2026-07-28` URL-mode elicitation cleanly when `#key` sits in the URL fragment.** A5 and A7 check fragment preservation across clients; if any client strips fragments on elicitation links, A5 falls back to a short-lived single-use opaque session handoff token minted by the enclave so the room key never travels in an unencrypted query string.
- **Whether one Korean 간편인증 session can return both identity and tutor registration status (국세청 사업자등록 or 교육청 개인과외교습자) in one user approval.** Gate G1 answers in writing, and A9 lanes 2 and 3 measure it in sandbox.
- **Whether `sessionStorage` survives app switching between KakaoTalk in-app browser and PASS or Kakao 간편인증 on iOS and Android.** A7 lane 10 builds recovery UX, and A11 lane 10 tests real devices.

## Appendix B. Alternatives rejected

Per the architect skill's rule to design twice, we weighed structurally distinct alternatives for four load-bearing decisions.

**Architecture and repository placement.**

- **Chosen.** Dedicated four-crate Rust workspace (`agent-openedu`, mirroring `/Volumes/ORICO/verifyco`) deployed at `agent.openedu4u.com` and `auth.agent.openedu4u.com` with its own Seoul Postgres 17 database. Keeps `openedu4u.com` GitHub Pages and 학원실록's 18-migration Supabase project completely isolated, reuses `verifyco`'s proven pure-engine, enclave, sealed-room, and Toss payment patterns, and gives strong compile-time type and memory-zeroing guarantees.
- **Rejected.** Add Supabase Edge Functions inside `/Volumes/ORICO/open_edu`. Rejected because Deno Edge Functions cannot run AWS Nitro Enclaves with zero-disk memory zeroization, sharing the 학원실록 Supabase instance risks migration and Auth URL collisions (`https://openedu4u.com/%` constraints), and TypeScript lacks `zeroize` and `#![forbid(unsafe_code)]` guarantees.
- **Rejected.** Build a TypeScript Next.js monorepo with an LLM chatbot broker. Rejected because it breaks alignment with `/Volumes/ORICO/verifyco`'s Rust scheme and puts private rates and documents into an LLM prompt loop where leakage cannot be tested deterministically.

**Agent negotiation and long-run protocol topology.**

- **Chosen.** A2A v1.0 as the primary async task backbone (1-to-1 `RoomStatus` to `TaskState`, SSE streaming, HMAC-signed Push Notification webhooks, `blind-match/v1` A2A Extension, and federated Tutor Agent Card support) with Remote MCP (`POST /mcp`) as a thin personal-client adapter over the same A2A task engine. Matching a human tutor spans hours or days and eventually connects independent tutor agents hosted outside Open Edu; A2A handles multi-day async state transitions and federation natively while MCP lets Claude Duet, ChatGPT Dots, and Kakao PlayMCP connect on day one.
- **Rejected.** MCP-only tool server with client polling. Rejected because MCP is designed for vertical user-to-tool calls, not horizontal agent-to-agent federation or multi-day push wakeups between independent seeker and tutor agents.
- **Rejected.** Free-form LLM-to-LLM chat rooms between Seeker Agent and Tutor Agent. Rejected because prompt injection or persuasive prompting trivially extracts a seeker's maximum budget ceiling or a tutor's minimum rate floor, violating the core privacy promise.
- **Rejected.** Pure one-shot directory with static contact links. Rejected because it forces premature disclosure of phone numbers and exact schedules before compatibility and fee overlap are checked.

**Workspace crate topology.**

- **Chosen.** Keep the exact four-crate `verifyco` topology (`engine`, `enclave`, `enclave-server`, `app`) with MCP and A2A handlers inside `crates/app/src/agent/`. Keeps crate boundaries, build times, and `verifyco` CI and deploy scripts directly transferable.
- **Rejected.** Add a fifth `crates/protocol` crate up front. Rejected under the laziness protocol because only `crates/app` serves MCP and A2A wire endpoints; extracting a crate can wait until a second binary consumes those types.

**Verification enclave platform.**

- **Chosen.** Local zero-logging stand-in for A4 to A8, then AWS Nitro Enclaves in `ap-northeast-2` for A11 production, mirroring `verifyco/docs/plan-phase1.md` Appendix B. Gives hardware-enforced no-disk, no-network isolation with PCR attestation so even the operator cannot read raw tutor credentials or identity scrapes.
- **Rejected.** Plain application server storing encrypted PDFs of tutor IDs and diplomas in S3. Rejected because stored sensitive identity documents create permanent breach and 개인정보보호법 retention liability.

## Appendix C. Risks

- **Fragment stripping by MCP or A2A clients.** Some agent clients strip `#fragment` when opening elicitation URLs. Lands in A5 and A7. Owner watches Appendix A and uses an opaque enclave session handoff if a target client strips fragments.
- **Korean tutoring regulation (학원법 and 아청법).** K-12 private tutoring in Korea carries registration and background-check rules that adult business English does not. Lands in Gate G4 and A12. Appendix F Q2 asks the operator whether to launch with adult and corporate English first while legal review clears K-12.
- **Cold-start tutor supply.** Seeker Agents will bounce if `search_tutors` returns empty results. Lands in A2 and G0. Mitigation is seeding Open Edu's vetted native and bilingual tutors first, transparently tagged `open_edu_affiliated: true`.
- **Agent spam and automated scraping of tutor cards.** Bots could enumerate tutor cards or open flood rooms. Lands in A5 and A8. Mitigated by OAuth 2.1 client registration, per-client and per-IP sliding-window rate limits, and zero PII in `PublicTutorCard`.
- **Repeated-room budget probing.** A malicious Seeker Agent could open repeated rooms against the same tutor to binary-search their exact floor. Lands in A1 and A8. Mitigated by coarse ₩20,000/hr banding (`no_inversion.rs` repeated-room test) plus per-pair room cooldowns in A8.
- **Provider check gaps.** If Gate G1 shows 교육청 개인과외교습자 records have no automated 간편인증 API, A9 narrows `VERIFIED_CHECKS` to confirmed checks and A12 adjusts copy so no unverified claim appears (decision 7).
- **Trial deposit refund abuse or PG review delay.** Toss PG review requires A12 legal pages online first. Lands in Gate G3, A10, and A12. Keep `TRIAL_DEPOSIT_WON = 0` in Phase 0 until live PG approval clears.

## Appendix D. Links and reading list

The crates below inherit directly from `/Volumes/ORICO/verifyco/docs/plan.md` and `docs/plan-phase1.md` Appendix D (all previously vetted and passing `cargo deny check`). An owner who adds any new crate measures its stars, last push, and license via `gh api repos/<owner>/<name>` that day and appends a row here in the same PR.

| Repository | Use | Added in |
|---|---|---|
| `tokio-rs/axum` | HTTP server for web, MCP, A2A, and OAuth (`app`) | A0 |
| `tokio-rs/tokio` | Async runtime | A0 |
| `launchbadge/sqlx` | Postgres 17 queries and migrations (`tls-rustls-ring-webpki`) | A0 |
| `serde-rs/serde`, `serde-rs/json` | Serialization (`engine` uses `serde` only) | A0 |
| `clap-rs/clap` | `tutor-agent` and `tutor-enclave` CLI subcommands | A0 |
| `time-rs/time`, `uuid-rs/uuid` | Timestamps and UUIDv4 IDs | A0 |
| `dtolnay/thiserror` | Typed domain errors | A0 |
| `tokio-rs/tracing`, `tower-rs/tower-http` | App structured logging and static assets (banned in enclave) | A0 |
| `nextest-rs/nextest`, `mitsuhiko/insta`, `EmbarkStudios/cargo-deny` | Tests, snapshots, license and advisory gates | A0 |
| `RustCrypto/AEADs` | `aes-gcm` for `sealed_inputs` and `PartyToken` bodies | A3, A4 |
| `RustCrypto/hashes` | `sha2` for token hashes, `KeyId`, and PKCE S256 | A2, A3, A5 |
| `rust-random/rand` | Room keys, participant tokens, session IDs, nonces | A2, A3, A4 |
| `RustCrypto/utils` | `zeroize` for secrets, keys, and scrape buffers | A3, A4 |
| `dalek-cryptography/curve25519-dalek` | `ed25519-dalek` for `PartyToken`, `MatchToken`, and attestation signatures | A4 |
| `marshallpierce/rust-base64` | Base64url non-JWT token and PKCE encoding | A4, A5 |
| `hyperium/hyper`, `hyperium/hyper-util`, `hyperium/http-body` | Zero-logging HTTP/1.1 enclave server and pooled `HttpEnclave` client | A4 |
| `askama-rs/askama` | Compile-time HTML templates (`app` and `enclave-server`) | A6, A7 |
| `seanmonstar/reqwest`, `rustls/rustls` | Enclave HTTPS to verification provider and app HTTPS to Toss | A9, A10 |
| `aws/aws-nitro-enclaves-nsm-api` | Nitro NSM attestation inside enclave | A11 |
| `rust-vsock/tokio-vsock` | Nitro vsock listener and proxy | A11 |

- `/Volumes/ORICO/open_edu/docs/agent-openedu-brief.md` is the product brief (`docs/brief.md` in the new repo). Every owner reads it first.
- `/Volumes/ORICO/verifyco/AGENTS.md`, `/Volumes/ORICO/verifyco/docs/plan.md`, `/Volumes/ORICO/verifyco/docs/plan-phase1.md`, and `/Volumes/ORICO/verifyco/deploy/README.md` are the architectural blueprint.
- **Verify.co (Fairprove) Dec 2026 alignment.** Beyond the core 4-crate layout, this repository directly references `/Volumes/ORICO/verifyco` (`b575711`): `crates/enclave/src/statement.rs` (RAM-only `Zeroizing` PDF/OCR parser with single-revision integrity checks) for optional tutor credential PDF checks, `crates/app/src/http/a2a.rs` (`FORBIDDEN_AGENT_KEYS` and JSON-RPC 2.0 A2A pattern), `crates/app/src/http/kakao.rs`, and `deploy/` templates. `crates/enclave/src/provider/codef.rs` is kept strictly optional — **not required** for Phase 0 or standard Phase 1 verification.
- `/Volumes/ORICO/open_edu/openedu/assessment-data.js`, `teachers.html`, and `roadmap.html` own the FLCAS/WTC learner taxonomy, tutor archetypes, and tracks encoded in A1.
- A1, A3, A4, and A5 run `~/.claude/skills/architect/SKILL.md` first. A3, A4, A5, and A11 run `~/.claude/skills/interrogate/SKILL.md` before review.
- Every owner keeps a decision trail per `~/.claude/skills/show-me-your-work/SKILL.md`.

## Appendix E. Core types and the trust boundary

This is the contract that A1 to A5 implement. An owner who must change a shape records the deviation in the PR body.

**Crates.** `crates/engine` stays pure with `serde` only. `crates/enclave` holds `CredentialProvider`, `SessionStore`, `PartyToken`, `MatchToken`, and `EnclaveKeys`, with zero `sqlx`, `tracing`, or `log`. `crates/enclave-server` is the zero-logging `tutor-enclave` binary. `crates/app` owns Postgres, directory discovery, blind rooms, MCP and A2A protocol routes, payments, and human web templates, reaching the enclave strictly through `EnclaveClient`.

**Types.**

| Type | Crate and file | Holds |
|---|---|---|
| `Won`, `SlotMask`, `Modality`, `DistrictBand` | `engine`, `types.rs` | Integer hourly KRW, 168-slot weekly mask, lesson modality, coarse district |
| `LearnerProfile`, `TutorArchetype`, `GoalTrack` | `engine`, `taxonomy.rs` | FLCAS/WTC 5 dimensions and 8 learner types, Tutor Type A/B/C, 8 goal tracks |
| `SeekerConstraints`, `TutorConstraints`, `MatchReport`, `PublicTutorCard` | `engine`, `match_eval.rs` | Private sealed inputs vs banded public and shared outputs |
| `RoomPhase`, `RoomEvent`, `PendingCombine`, `HoldState` | `app`, `rooms/state.rs` | Pure room state machine and linear combine proof token |
| `RoomKey`, `ParticipantToken`, `Sealed` | `app`, `rooms/seal.rs` | Unstored 32-byte AES-256-GCM key and AAD-bound sealed ciphertext |
| `CredentialProvider`, `Secret<T>`, `PartyToken`, `MatchToken` | `enclave`, `provider/`, `token.rs` | Zeroized verification scrapes and non-JWT Ed25519 signed tokens |
| `EnclaveClient`, `HttpEnclave` | `app`, `enclave/mod.rs` | App's only boundary to `tutor-enclave` |

**What crosses each boundary.**

| From | To | What | Never |
|---|---|---|---|
| Seeker Agent or Tutor Agent | `agent.openedu4u.com` (`/mcp`, `/a2a`) | OAuth bearer token, coarse discovery queries, sealed constraints, structured slot proposals | Raw human ID numbers, bank or card details, unilateral human consent |
| `agent.openedu4u.com` | Seeker Agent or Tutor Agent | Ranked `PublicTutorCard`s, banded `MatchReport`, negotiation round state, out-of-band human consent URL | Counterparty exact budget ceiling, exact tutor rate floor, counterparty phone or Kakao ID before `CONNECTED` |
| Human Browser | `auth.agent.openedu4u.com` (Enclave) | Identity inputs, 간편인증 approval, tutor registration check trigger, private hold disclosure choice | Anything routed through `crates/app` |
| Enclave | Verification Provider | Identity and registration queries over TLS terminating inside the enclave | Unrelated personal records |
| Enclave | `agent.openedu4u.com` (`app`) | Signed `MatchToken` with banded report, private preview handles, and flagged check names only for the flagged party | Raw provider scrapes, ID numbers, exact unbanded fees |
| Nowhere | Disk or Log | `RoomKey`, raw `SeekerConstraints`, raw `TutorConstraints`, credential scrapes, OAuth secrets | Always (decision 3) |

## Appendix F. Questions for the operator

All six operator decisions were confirmed on 2026-12-18. Execution still waits for the operator's explicit go after reviewing the service walkthrough.

- **Q1. Confirmed (2026-12-18).** Create `estherrunstrict/agent-openedu` at `/Volumes/ORICO/agent-openedu`, matching `verifyco`.
- **Q2. Confirmed (2026-12-18).** Model both adult/corporate English and K-12 in `A1`, launch Phase 0 public pilot on adult and corporate English first, and unlock K-12 once Gate G4 clears 학원법 and 아청법 wording.
- **Q3. Confirmed (2026-12-18).** Phase 0 runs free (`TRIAL_DEPOSIT_WON = 0`) to measure G0 accept rate; Phase 1 uses a refundable seeker trial-booking deposit via Toss Payments (`A10`), refunded automatically on 7-day expiry or decline.
- **Q4. Confirmed (2026-12-18).** Phase 1 `VERIFIED` checks cover PASS or Kakao 간편인증 identity plus 국세청 사업자등록 상태 (and 교육청 개인과외교습자 registration once K-12 unlocks). Native-speaker visa and degree modules defer to Phase 2.
- **Q5. Confirmed (2026-12-18).** Phase 1 production uses AWS Seoul (`ap-northeast-2`) with Nitro Enclaves plus RDS or Supabase Seoul (`A11`). Phase 0 public pilot may use Option A (Railway + Supabase Seoul) or Option B (Seoul VPS + Docker Compose + Caddy) for `SELF_DECLARED` rooms only.
- **Q6. Confirmed (2026-12-18).** DNS records for `agent.openedu4u.com` and `auth.agent.openedu4u.com` will be added separately from the apex `openedu4u.com` GitHub Pages records.
