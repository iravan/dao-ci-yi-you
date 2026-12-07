# Hosting plan

Where the page and the comment API run, and what is still open. The build spec is [TECHNICAL.md](TECHNICAL.md).

## Now

One Vercel project from [vercel.json](vercel.json), with **Framework Preset** set to **Other** (`"framework": null`):

| Piece | Source | Build / Runtime | Public path |
| --- | --- | --- | --- |
| Static page | `web/` | Next.js static export (`web/out`) | `/` and static assets |
| Rust API | `api/index.rs` + `server/` | Official Vercel Rust Runtime (`vercel_runtime` 2.x + Axum, `maxDuration: 10`) | `/api/(.*)` → `/api/index` |

The page is at https://dao-ci-yi-you.vercel.app. Redis is Upstash through the Vercel Marketplace (`rediss://`), and Supabase is connected through the Marketplace too.

## Why stateless Vercel Functions

Vercel Fluid Compute bills **Fluid Provisioned Memory** in GB-hours for the wall-clock duration that a function instance has at least one request in-flight (including I/O wait), and pauses billing as soon as the instance goes idle.

Previously, deploying `server/` as a long-lived service with `/api/ws` (WebSocket), `/api/events` (SSE), and an in-process 1-second timer either failed to upgrade WebSockets on serverless routing or kept instances pinned open continuously, burning Fluid Provisioned Memory for every open browser tab.

The backend now uses short-lived stateless HTTP endpoints only:

| Piece | How it works on Vercel Functions |
| --- | --- |
| Sign-in, Supabase JWT | Checked via `Authorization: Bearer` against Supabase JWKS (cached in memory across warm invocations) |
| Config (`GET /api/config`) | Answered without opening Redis; `Cache-Control` lets the Vercel CDN cache it at the edge |
| Presence & token grant (`POST /api/heartbeat`) | 15-second HTTP heartbeat while the tab is visible; one Lua script refreshes `presence:{user}` (`EX 45`) and lazily grants `token:{user}` (`EX 45`) after `TOKEN_RELEASE_SECS` |
| Stale cleanup | Redis TTLs (`EX 45`) automatically expire `presence:{user}`, `wait:{user}`, and `token:{user}` when a tab closes or hides |
| Comment expiry sweep | Throttled lazy sweep (`SET sweep:lock 1 EX 60 NX`) on `GET /api/areas` runs at most once per minute across all instances and does zero work when the app is idle |
| Comment & map updates | Immediate update from `POST` response, plus visibility-aware polling (20s on an open sheet, 60s on the viewport) |

## Lowering Fluid Provisioned Memory in Dashboard

1. **Framework Preset**: Set to **Other** under **Project Settings → Build and Deployment → Framework Settings** (matching `"framework": null` in `vercel.json`).
2. **Function Memory / CPU**: Under **Project Settings → Functions → Function CPU**, keep the default **2 GB / 1 vCPU** (Fluid Compute ignores memory settings in `vercel.json`).
3. **Function Region**: Deploy functions in the region closest to your Upstash Redis database (for example `hkg1` or `sin1`) so Redis round-trips stay short and requests finish quickly.

## Alternative: Standalone container

`server/` still builds a standalone binary (`cargo run` in `server/`) and [server/Dockerfile](server/Dockerfile) still packages it for container hosts (Fly.io, Railway, Render, or local Docker) using the exact same stateless HTTP routes.

## Open

- Confirm enabled OAuth providers (Google, Apple, Facebook) in the Supabase project match `SSO_PROVIDERS` and `NEXT_PUBLIC_SSO_PROVIDERS`.
- Move the basemap off `tile.openstreetmap.org` to a production tile host before a high-traffic public launch, keeping OpenStreetMap attribution.
