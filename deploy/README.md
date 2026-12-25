# Deployment (`agent.openedu4u.com`)

Scope is strictly `agent.openedu4u.com` and `auth.agent.openedu4u.com`. Apex `openedu4u.com` (GitHub Pages) is never modified.

## Option A: Railway + Supabase Seoul (Recommended Low-Cost MVP — same as Verify.co)

1. Create a **Supabase Seoul (`ap-northeast-2`)** Postgres 17 project and copy the Session Pooler TLS URL (`?sslmode=require`).
2. Run migrations and seed once from your machine:
   ```sh
   DATABASE_URL="postgres://...?sslmode=require" tutor-agent migrate
   DATABASE_URL="postgres://...?sslmode=require" tutor-agent seed --file fixtures/directory/tutors-seed.json
   ```
3. Create two Railway services from this repo:
   - **App (`tutor-agent`):** uses `deploy/railway.toml` (`deploy/Dockerfile.app`). Set variables from `deploy/staging.env.example`. Point `ENCLAVE_URL` at the private Railway URL (`http://tutor-enclave.railway.internal:4000`).
   - **Enclave (`tutor-enclave`):** uses `deploy/railway.enclave.toml` (`deploy/Dockerfile.enclave`). Runs stateless with zero DB access and zero disk logs.
4. Connect DNS `agent.openedu4u.com` → Railway App custom domain and verify:
   ```sh
   curl -fsS https://agent.openedu4u.com/api/health
   # {"db":"ok"}
   ```

## Option B: Seoul VPS + Docker Compose + Caddy

Run `docker compose -f deploy/compose.yml up -d --build` for a single low-cost Seoul VPS with automatic HTTPS via Caddy.

## Phase 2 (Optional Upgrade): AWS Nitro Enclaves

Move `tutor-enclave` to AWS Seoul (`ap-northeast-2`) Nitro Enclaves only when scale, enterprise security, or hardware PCR attestation requires it.
