# Backend

The Rust API (`server/` library + standalone binary, exposed on Vercel via `api/index.rs`). The build spec is [TECHNICAL.md](../TECHNICAL.md). Next.js renders static assets and handles Supabase OAuth in the browser. Rust snaps areas, stores comments, tracks presence, and issues tokens. Redis for local development is `127.0.0.1:6379`.

The area id is `floor(latitude / step):floor(longitude / step)` (`step` is `AREA_STEP`, `0.001` by default). The browser never chooses it. A post, a token, and a comment list all use the area computed from the coordinates on that request.

Wire contract, shared with [the frontend list](../web/CHECKLIST.md):

```text
GET  /api/config
     { "step": 0.001 }

GET  /api/areas?south&west&north&east
     { "areas": [ { "area", "count", "south", "west" } ] }

GET  /api/areas/{area}/comments
     { "comments": [ { "id", "text", "area", "created_at" } ] }   oldest first

POST /api/heartbeat
     Authorization: Bearer <supabase access token>
     { "latitude": <number>, "longitude": <number> }
     -> { "area": "<area>", "token": "<area>" | null, "cleared": <bool>, "retry_after"?: <secs> }

POST /api/areas/{area}/comments
     Authorization: Bearer <supabase access token>
     { "text": "<text>" }
     -> the stored comment (201), or 4xx and no write
```

## Runtime & Deployment

- [x] Stateless Axum 0.8 router (`server::app`), wrapped with `vercel_runtime::axum::VercelLayer` in `api/index.rs` for Vercel Functions, and served by `axum::serve` in `server/src/main.rs` for local development or Docker.
- [x] No WebSockets, SSE streams, or background loops — functions finish in milliseconds so Vercel Fluid Compute pauses instances between requests.
- [x] Lazy Redis connection (`LazyStore`) so `GET /api/config` answers without opening Redis and sets CDN `Cache-Control` headers.
- [x] CORS allows configured origins (`CORS_ORIGINS`).
- [x] Config: `REDIS_URL`, `SUPABASE_JWKS_URL` (or derived from `SUPABASE_URL`), optional `JWT_HS_SECRET` for local tests, `SSO_PROVIDERS`, `TOKEN_RELEASE_SECS`, and `AREA_STEP`.

## Area

- [x] `cell(value) = floor(value / step)`, including negative coordinates. At `0.001`, `-0.0001` is cell `-1` (southwest `-0.001`) and `22.3194` is cell `22319` (southwest `22.319`).
- [x] Area id is `latCell:lngCell`. The block on the map is that corner, width and height `step`.
- [x] Tests for negative coordinates, exact boundaries, custom `AREA_STEP`, and antimeridian-crossing boxes.

## Auth

- [x] Check the Supabase JWT against the project JWKS (cached for 10 minutes on warm instances). `JWT_HS_SECRET` verifies HS256 tokens for local checks.
- [x] User id is `sub`. Redis keys use that id.
- [x] Provider comes from `app_metadata.provider`. Accept only providers listed in `SSO_PROVIDERS` (default `google,apple`).
- [x] `GET /api/config`, `GET /api/areas`, and `GET /api/areas/{area}/comments` stay public.
- [x] `POST /api/heartbeat` and `POST /api/areas/{area}/comments` require a valid Bearer token.

## Comments

- [x] `comment:{id}` is a string, `EX 86400`, JSON `{ "text", "area", "created_at" }`.
- [x] `area:{area}` is a sorted set. Member is the comment id. Score is `created_at` in unix seconds.
- [x] `POST` runs one atomic Lua script: verifies `token:{user}` and `presence:{user}` both equal `{area}`, stores `comment:{id}`, indexes `area:{area}`, `expire`, `count:{area}`, and `busy` (when count ≥ 2), deletes `token:{user}`, and sets `wait:{user}` for `TOKEN_RELEASE_SECS`.
- [x] A failed check writes nothing and does not delete the token.
- [x] Maximum text length is 280 characters.
- [x] `GET /api/areas/{area}/comments` runs `ZRANGE` and one `MGET` for all ids. Any missing or expired string is forgotten via `FORGET_SCRIPT` and omitted. Oldest first.
- [x] `GET /api/areas` returns cells in the viewport whose live count is 2 or more (`GEOSEARCH busy` + `MGET count:{area}`). A cell with one comment is absent.

## Presence & Tokens

- [x] `POST /api/heartbeat` runs one atomic Lua script (`HEARTBEAT_SCRIPT`): refreshes `presence:{user}` (`EX 45`) and `active`.
- [x] Two browsers signed in as the same user share `presence:{user}`, `wait:{user}`, and `token:{user}`.
- [x] Moving blocks deletes `token:{user}` (`cleared: true`) and starts a fresh `wait:{user}` cooldown for the new block.
- [x] Staying in the same block grants `token:{user}` (`EX 45`) once `wait:{user}` reaches `now`, and refreshes `token:{user}` TTL on subsequent heartbeats.
- [x] Stopping heartbeats (closing or hiding the tab) lets `presence:{user}`, `wait:{user}`, and `token:{user}` expire after 45 seconds via Redis TTL.

## Sweep

- [x] `GET /api/areas` runs `maybe_sweep(60)` (`SET sweep:lock 1 EX 60 NX`), draining due items from `expire` and pruning stale `active` scores at most once per 60 seconds across all instances.
- [x] Map count and list length stay consistent after expiry.

## Local run

- [x] Redis on `127.0.0.1:6379`. Tests use database 15 and flush only that database.
- [x] `cargo run` in `server/` listens on `127.0.0.1:8787` locally, or `0.0.0.0:$PORT` when `PORT` is set. See `.env.example`.
- [ ] Supabase project: confirm enabled OAuth providers match `SSO_PROVIDERS`.

## Checks

- [x] Public `GET` endpoints work with no session; `POST` endpoints require Bearer auth.
- [x] A token for area A is rejected for a post in area B, and the token is preserved.
- [x] After a successful post the token key is gone and a second post is rejected.
- [x] A comment older than 24 hours is absent from the list and from the count; a cell falling from 2 comments to 1 drops out of `GET /api/areas`.
- [x] Heartbeat lazily grants a token with a 45s TTL after cooldown and clears it when moving blocks.
