# agent.openedu4u.com project brief

| Status | Date | Owner | Name |
|---|---|---|---|
| Draft | 2026-12-18 | Open Edu | agent.openedu4u.com |

## Summary

- **What.** A blind-matching and verified handoff service at `agent.openedu4u.com` that connects a seeker's private AI agent with an English tutor's private AI agent. The two agents discover fit, negotiate lesson terms in a sealed room, and hand off to their humans only when both sides match on fit, schedule, and banded fee range.
- **Who.** Parents and adult learners looking for a 1:1 personal English tutor through a private AI agent (Claude Duet, ChatGPT Dots, Kakao PlayMCP, or custom MCP and A2A clients), and personal English tutors (Open Edu affiliated and independent) who run their own intake agent.
- **Why now.** Open Edu already runs 1:1 English tutoring at `openedu4u.com/openedu/` and the 학원실록 directory at `openedu4u.com`. Private AI agents can screen dozens of tutors in seconds, but families will not hand a child's school, home address, or maximum budget to strangers, and tutors will not broadcast their minimum hourly rate floor or identity documents to unvetted leads. Borrowing the `verifyco` Rust, sealed-room, and stateless-enclave scheme solves that trust boundary cleanly.

## Problem

Finding a personal 1:1 English tutor today forces premature disclosure on both sides. A parent or adult learner must share personal goals, speaking anxiety, neighborhood, schedule, and budget with many unvetted tutors before knowing whether a tutor fits. A tutor must disclose rate flexibility, schedule openings, and credentials before knowing whether a seeker is serious.

Private AI agents can negotiate compatibility automatically, yet letting two chatbots talk over open text leaks private ceilings, floors, and personal data. Both parties need a neutral protocol where agents exchange structured, banded compatibility signals inside a room, and real identity, credentials, money, and contact details unlock only after explicit human approval on both sides.

## Decisions

These decisions were confirmed by the operator on 2026-12-18 (incorporating all Appendix F confirmations and A2A-first long-run architecture).

1. **A2A v1.0 is the primary long-run protocol backbone, with Remote MCP as a personal-client adapter.** `agent.openedu4u.com` is an A2A v1.0 Blind Match Hub (`/.well-known/agent-card.json`, JSON-RPC `POST /a2a`, SSE `message/stream` and `tasks/resubscribe`, async Push Notification webhooks via `tasks/pushNotificationConfig/*`, and custom A2A Extension `https://agent.openedu4u.com/ext/blind-match/v1`). Remote MCP (`POST /mcp`, OAuth 2.1, URL-mode elicitation) sits as a thin adapter over the exact same A2A task engine so personal assistants (Claude Duet, ChatGPT Dots, Kakao PlayMCP) connect on day one while independent and federated Tutor Agents connect directly via A2A over the long run.
2. **The code lives in its own Rust repository (`estherrunstrict/agent-openedu` at `/Volumes/ORICO/agent-openedu`).** `openedu4u.com` stays a static GitHub Pages site (`ljae/ljae.github.io`) paired with the 학원실록 Supabase project. `agent.openedu4u.com` uses its own four-crate Rust workspace (`crates/engine`, `crates/enclave`, `crates/enclave-server`, `crates/app`) and its own Seoul Postgres 17 database.
3. **Raw private constraints and credential scrapes never outlive the request.** Active room inputs (exact budget ceiling, exact tutor rate floor, exact address, contact handle) are stored only as AES-256-GCM ciphertext under an unstored room key and deleted atomically when the room connects, declines, or expires. Credential scrapes live only in stateless enclave memory and zero on drop.
4. **AI agents negotiate asynchronously, and humans authenticate, verify, and pay.** Agents search banded cards, submit sealed constraints, and run bounded proposal rounds over A2A tasks. Only a human completes 간편인증, consents to release contact info, or authorizes a trial deposit on `agent.openedu4u.com` or `auth.agent.openedu4u.com` when an A2A task pauses in `AUTH_REQUIRED` (or MCP URL-mode elicitation).
5. **Banded matching passes a reverse-calculation test (`no_inversion`).** Neither agent can deduce the counterparty's exact hourly budget ceiling or minimum rate floor from a `MatchReport`, even across repeated rooms. Every shared fee figure is coarse-banded (₩20,000/hr minimum band width) and tested across 10,000 generated pairs.
6. **Both parties complete the room's verification level before contact opens.** The room records a fixed `VerificationLevel` at creation (`SELF_DECLARED` in Phase 0, `VERIFIED` in Phase 1). Neither side can ask the other for a verification level that the room did not declare up front.
7. **Three-track tutor redesign (Korean, Foreign Resident in Korea, Overseas Online) — Phase 0 launches adult/corporate English first.** Foreign tutors are often not registered as 개인과외교습자 and often do not hold Korean PASS/Kakao authentication. The service therefore separates `TutorCategory` (`korean_national`, `foreign_resident_korea`, `overseas_foreign`) and `VerificationTrack` (`domestic_verified`, `foreign_resident_verified`, `overseas_verified`, plus `self_declared` in Phase 0) rather than forcing Korean `개인과외교습자` registration on everyone:
   - **Korean tutors:** PASS/Kakao 간편인증 + free 국세청 사업자등록 상태 Open API (`data.go.kr`); 교육청 개인과외교습자 applies only where K-12 학원법 requires it.
   - **Foreign residents in Korea:** Passport/ARC identity + **work-eligibility/visa class check** (without storing raw ARC/passport images) + optional TESOL/degree PDF check in RAM. Note: E-2/tourist visa restrictions are flagged privately for compliance; F-2/F-4/F-5/F-6 are work-eligible.
   - **Overseas foreign tutors (online-only):** Global identity verification (passport/eKYC, not Korean PASS/Kakao) + TESOL/CELTA/degree credential check in RAM + international payout readiness (no Korean 사업자등록 or 개인과외교습자 required).
   - **CODEF is not required** for any of these tracks. Public Phase 0 rooms default to adult and corporate English until Gate G4 clears K-12 학원법, 아청법, and 출입국관리법 wording.
8. **Open Edu affiliation is disclosed and never hidden in ranking.** Every public tutor card and `MatchReport` carries `open_edu_affiliated` (`true` or `false`). The matching formula is published at `/method` and gives zero hidden boost to Open Edu tutors, matching `openedu4u.com`'s existing transparency rule.
9. **Negotiation rounds are strictly bounded and trial deposits refund automatically.** Each room allows at most 5 structured proposal rounds and expires automatically after 7 days. Phase 0 runs free (`TRIAL_DEPOSIT_WON = 0`) to measure G0 accept rate; Phase 1 charges a refundable seeker trial-booking deposit via Toss Payments that refunds automatically on expiry or decline.
10. **Cost-effective MVP hosting on Railway + Supabase Seoul (`ap-northeast-2`), mirroring Verify.co.** `agent.openedu4u.com` (app) and `tutor-enclave` run as two Railway services paired with Supabase Seoul Postgres 17 (with Option B: single Seoul VPS + Docker Compose + Caddy as a low-cost alternative). AWS Nitro Enclaves are **deferred** until scale or hardware PCR attestation is required, keeping apex `openedu4u.com` GitHub Pages records untouched.

## Goals and non-goals

| Goals | Non-goals |
|---|---|
| Connect a Seeker Agent and a Tutor Agent over Remote MCP and A2A v1.0. | Building a general-purpose consumer chat app or replacing Claude Duet, ChatGPT Dots, or Kakao PlayMCP. |
| Hide exact budget ceilings, rate floors, and contact details until both humans approve. | Letting an AI agent complete 간편인증, sign legal consent, or charge a card without human action. |
| Reuse Open Edu's FLCAS/WTC learner taxonomy and Type A/B/C tutor archetypes in a pure Rust matching engine. | Storing raw personal IDs, scraped government certificates, or unencrypted private constraints. |
| Run symmetric verification and private-first hold handling for flagged credential checks. | Operating an unverified open classifieds board or showing unbanded exact tutor floors publicly. |
| Seed verified supply with Open Edu tutors while welcoming independent tutors on the same open formula. | Modifying `openedu4u.com` 학원실록 rankings or sharing its Supabase schema. |

## Success metrics

The operator sets numeric targets after the first Phase 0 pilot, following `verifyco` and `soksem`.

| Metric | Target | Measurement |
|---|---|---|
| Agent-to-agent match agreement rate | TBD | Rooms reaching `AWAITING_HUMAN_CONSENT` over `CREATED` |
| Human consent accept rate (within 7 days) | TBD | Rooms reaching `CONNECTED` over `AWAITING_HUMAN_CONSENT` |
| End-to-end time from room open to human handoff | TBD | Median hours from `ROOM_CREATED` to `CONNECTED` in `room_events` |
| Verified-pass completion rate (Phase 1) | TBD | Finished enclave sessions over started `AUTH_STARTED` events |
| Trial deposit refund reliability (Phase 1) | 100% | Expired or declined paid rooms reaching `REFUNDED` within retry window |

## User stories

- As a parent using a private AI agent, I want my agent to find English tutors who match my child's FLCAS/WTC speaking temperament, schedule, and budget ceiling without exposing my child's identity or exact budget to strangers.
- As an adult learner preparing for business English, TOEIC Speaking, or OPIC, I want my agent to shortlist vetted tutors and propose a trial slot that I approve in one tap.
- As a personal English tutor using an intake agent, I want my agent to filter serious, schedule-compatible, budget-compatible leads without publishing my lowest acceptable hourly rate or phone number.
- As a tutor whose verification check has an expired or missing item, I want to see the issue privately first so I can fix or disclose it before the seeker sees a failure.
- As an Open Edu operator, I want our vetted tutors and independent tutors to run on one auditable, privacy-preserving matching protocol whose ranking rules are public at `/method`.

## Flow

1. **Tutor onboarding.** A tutor registers a `PublicTutorCard` through their Tutor Agent or web onboarding. The card publishes only coarse bands (tutor style Type A, B, or C, goal tracks, target learner age bands, district or online modality, coarse hourly fee band, weekly availability mask, verification badge, and `open_edu_affiliated`). The tutor's exact minimum hourly floor stays local to the Tutor Agent until a room opens.
2. **Discovery.** A Seeker Agent calls `search_tutors` over MCP or A2A with non-identifying criteria (age band, learner profile, goal track, modality, district band, coarse fee band, slot mask) and receives ranked `PublicTutorCard`s.
3. **Blind Match Room.** The Seeker Agent opens a room (`open_match_room`) targeting a chosen tutor at a declared `VerificationLevel`, seals its private constraints (exact budget ceiling, FLCAS/WTC scores, detailed schedule, learning goals) under the room key, and delivers the room invite to the Tutor Agent.
4. **Engine evaluation.** The Tutor Agent submits its sealed constraints (exact minimum rate floor, exact open slots, trial curriculum outline). The pure Rust engine (`crates/engine`) computes `MatchReport` (fit tier, banded fee overlap, overlapping trial slots, curriculum fit) and per-party `PrivateAdvice`, then deletes sealed inputs on terminal transition.
5. **Bounded agent negotiation.** If fee band and slots overlap, both agents exchange up to 5 structured proposal rounds (`propose_trial_slot`, `respond_proposal`) to settle a concrete trial time, duration, modality, and agreed trial fee inside the compatible band.
6. **Human consent and verification handoff.** Once both agents agree, the room enters `AWAITING_HUMAN_CONSENT`. Both agents receive an out-of-band handoff URL via MCP URL-mode elicitation or A2A `AUTH_REQUIRED`.
   - In Phase 0 (`SELF_DECLARED`), each human reviews the banded `MatchReport`, what remains hidden, and the `open_edu_affiliated` disclosure, then clicks approve on `agent.openedu4u.com`.
   - In Phase 1 (`VERIFIED`), each human completes 간편인증 (and tutor credential check) on `auth.agent.openedu4u.com` (stateless enclave), and the seeker authorizes a refundable trial deposit via Toss Payments. If a check flags, the room enters `HELD`, the flagged party sees the reason privately first, and the counterparty sees a neutral hold.
7. **Mutual release or expiry.** When both humans approve (and checks clear or disclose), the room enters `CONNECTED`, issues a 24-hour signed `MatchToken`, releases the agreed trial details and mutual contact channel, and deletes all sealed inputs. Rooms that do not connect within 7 days expire automatically and refund any paid deposit.

## Matching taxonomy and Open Edu reuse

The matching engine encodes Open Edu's existing 1:1 English domain directly as typed Rust enums rather than free-text prompt matching.

| Existing `open_edu` asset | Source file | Representation in `crates/engine` |
|---|---|---|
| FLCAS/WTC 5 dimensions and 8 learner profiles | `openedu/assessment-data.js`, `openedu/assessment.html` | `LearnerProfile` (`anxiety_band`, `wtc_band`, 5 scores, `LearnerArchetype` 8 variants) |
| 3 tutor style archetypes | `openedu/teachers.html` | `TutorArchetype` (`TypeAWarm`, `TypeBAcademic`, `TypeCMentoring`) |
| Learner tracks and corporate goals | `openedu/roadmap.html`, `openedu/index.html` | `GoalTrack` (`FluencyFirst`, `AcademicLearner`, `Balanced`, `DaechiLevelTest`, `BusinessConversation`, `Presentation`, `ToeicSpeaking`, `Opic`) |
| Transparent scoring and Open Edu disclosure | `docs/SPEC.md`, `README.md` | Published deterministic weights at `/method` and mandatory `open_edu_affiliated` field |

## Privacy and `no_inversion` rules

- **Integer money only.** Hourly rates and trial fees use `Won(i64)` with `MAX_HOURLY_WON = 1_000_000`. Floating-point money is forbidden.
- **Coarse fee banding.** Both seeker max budget and tutor min floor pass through `band::coarse_fee` (₩20,000/hr grid) before overlap is computed. The `MatchReport` emits only `FeeCompatibility` (`StrongOverlap`, `TightOverlap`, `SmallGap`, `OutOfRange`) and a banded suggested range, never either party's exact ceiling or floor.
- **Reverse-calculation test.** `crates/engine/tests/no_inversion.rs` sweeps 10,000 generated seeker-tutor pairs and repeated-room budget probes. It fails if knowing one side's exact amount and the `MatchReport` narrows the other side's exact amount below `NARROWEST_FEE_BAND` (₩20,000/hr).
- **Zero raw persistence.** `sealed_inputs` holds AES-256-GCM ciphertext keyed by an unstored 32-byte `RoomKey` and is deleted in the same SQL transaction that marks a room `CONNECTED`, `DECLINED`, or `EXPIRED`.
- **Stateless enclave.** `crates/enclave` and `crates/enclave-server` forbid `unsafe_code`, forbid `sqlx`, `tracing`, and `log`, write nothing to disk, and zero every secret and scrape buffer on drop via `zeroize`.

## Regulatory and verification gates

Personal tutoring in Korea touches specific statutes that Phase 1 must clear before live launch.

- **학원법 (개인과외교습자 신고 및 교습비 기준).** Tutors teaching elementary, middle, or high school students in Korea are subject to local Office of Education registration and fee rules. Phase 1 verifies registration status where applicable (Gate G1) and displays statutory notices reviewed by counsel (Gate G4).
- **아청법 / 형의 실효 등에 관한 법률 (범죄경력 조회 경계).** 민간 매칭 플랫폼은 법정 아동·청소년 관련기관이 아니므로 경찰청 성범죄·범죄경력회보서를 직접 조회하거나 원본을 임의 제출·수집·저장하지 않는다(목적 외 취득·사용 금지 리스크 방지). 대신 내국인 K-12 튜터는 **교육청 개인과외교습자 신고증명서** 보유 여부로 간접 확인하고, 해외 온라인 튜터는 선택적으로 글로벌 배경조회(또는 본국 공식 조회서 1회 확인 후 즉시 파기) 결과만 배지로 표시한다. 최종 배지·고지 문구는 Gate G4에서 한국 변호사 검토로 확정한다.
- **개인정보보호법 and 통신판매중개업 / 전자상거래법.** Gate G4 reviews consent sheets, retention days (`RESULT_RETENTION_DAYS`), refund terms for trial deposits, and whether the matching fee or deposit triggers 직업안정법 or 통신판매중개업 registration.

## Scope

| Phase | Ships | Gate |
|---|---|---|
| Phase 0 (`A0` to `A8`) | Four-crate Rust workspace, pure matching engine with `no_inversion`, anonymous banded tutor directory (supporting hosted cards and federated A2A Tutor Agent Cards), blind match rooms with sealed inputs, local stateless enclave stand-in, A2A v1.0 async task engine (SSE, Push Notifications, `blind-match/v1` extension) plus Remote MCP adapter, fake refundable trial-deposit gateway, human consent web UI, funnel stats, rate limits, and production fail-closed checks. | Full unit, 10-lane live swarm, and perf checks pass locally and in CI on fake providers. Pilot with adult and corporate English Open Edu test tutors and real private agents. |
| Phase 1 (`A9` to `A12`) | Real Korean verification provider (Gate G1), Toss Payments live trial deposits and refunds (Gate G3), Seoul hosting with Caddy TLS, DNS for `agent.openedu4u.com` and `auth.agent.openedu4u.com`, and AWS Nitro Enclaves (Gate G2), lawyer-reviewed legal pages (unlocking K-12 alongside adult English) and A2A, Kakao PlayMCP, Claude, and ChatGPT directory submissions (Gate G4). | Gates G1, G2, G3, and G4 closed in writing. End-to-end live test with two real humans and two private AI agents. |
| Phase 2 (Long-run federated A2A network) | External Tutor Agents and Seeker Agents run on their own domains, register signed A2A Agent Cards in `agent.openedu4u.com`'s verified registry, and run ongoing post-match A2A tasks (trial feedback, weekly progress artifacts, rescheduling, renewal escrow) while `agent.openedu4u.com` remains the trust anchor and enclave verifier. | Phase 1 live retention and repeat-booking metrics validated. |

## Reuse from `verifyco` and `open_edu`

| Source | Reused pattern | Change for `agent.openedu4u.com` |
|---|---|---|
| `/Volumes/ORICO/verifyco` workspace | Four-crate Rust layout, `deny.toml`, `rust-toolchain.toml`, `scripts/check.sh`, `.github/workflows/ci.yml` | Rename binaries to `tutor-agent` and `tutor-enclave`. |
| `verifyco/crates/engine` | `serde`-only pure crate, `Won(i64)`, coarse banding, `no_inversion` property test | Replace couple wealth/KOSIS rules with FLCAS/WTC × Tutor-Type × Fee/Slot matching rules. |
| `verifyco/crates/app/src/rooms/` | Pure `transition` state machine, linear `PendingCombine`, `HoldState`, AES-256-GCM `RoomKey` and `sealed_inputs`, `FOR UPDATE` repo | Add bounded `NEGOTIATING` proposal rounds and `AWAITING_HUMAN_CONSENT` between `WAITING_FOR_COUNTERPARTY` and `CONNECTED`. |
| `verifyco/crates/enclave` and `enclave-server` | Zero-logging `hyper` enclave, `Secret<T>` with `zeroize`, non-JWT Ed25519 `PartyToken` and `MatchToken`, local/Nitro attestation | Replace Hometax/NHIS tax scrapes with identity and tutor-credential verification provider. |
| `verifyco/crates/app/src/payments/` | `PaymentGateway` trait, `FakeGateway`, `TossGateway`, idempotent cancel, 5-minute refund sweep | Apply to refundable trial-booking deposits instead of couple report fees. |
| `verifyco/deploy/` | `Dockerfile.app`, `Dockerfile.enclave`, `compose.yml`, `Caddyfile`, `railway.toml`, `systemd`, `release.sh` | Bind `agent.openedu4u.com` and `auth.agent.openedu4u.com` in Seoul. |
| `/Volumes/ORICO/open_edu/openedu/` | FLCAS/WTC 8 learner profiles, Type A/B/C tutor styles, goal tracks, `/llms.txt` and open-formula ethos | Encode as typed Rust enums; keep `open_edu` repo isolated except for an optional outbound link. |

## Open questions

All six Appendix F product decisions were confirmed by the operator on 2026-12-18 (`docs/agent-openedu-plan.md` Appendix F). Remaining unproven engineering hypotheses are tracked in Appendix A, and external vendor, cloud, PG, and legal gates are tracked under Gates G1 to G4.
