# Scaling visits

How the comment queries stay cheap and keep Vercel Fluid Provisioned Memory low when many blocks have notes and many people have the page open. The current Redis keys are listed in [README.md](README.md). This keeps the product rules intact: a comment lasts 24 hours, a block is filled at 2 or more live comments, and a present visitor holds one token.

## Stateless execution on Fluid Compute

Fluid Provisioned Memory is metered for the wall-clock time a function instance is actively handling at least one request. Long-lived connections (WebSockets and SSE streams) keep an instance active for the entire session, whereas short HTTP requests (~5–50 ms) allow a single warm instance to serve concurrent requests and pause immediately when idle.

1. **Single Rust Function binary (`api/index.rs`)**: All `/api/*` paths rewrite to one Axum router wrapped in `vercel_runtime::axum::VercelLayer`, sharing one warm `redis::aio::ConnectionManager` and one in-memory JWKS key cache.
2. **No Redis connection on `/api/config`**: [`LazyStore`](server/src/store.rs) defers connecting to Redis until an endpoint actually needs it, and `/api/config` sets `Cache-Control: public, max-age=60, s-maxage=300, stale-while-revalidate=600` so the CDN answers most startup reads without invoking the function.
3. **Zero idle background loops**: There is no `tokio::spawn` ticker. When nobody is visiting the map, zero functions run and zero Redis commands are sent.

## What each request touches

| Request | Redis work |
| --- | --- |
| `GET /api/config` | None (in-memory config + CDN `Cache-Control`) |
| `GET /api/areas` (map counts for this view) | `SET sweep:lock 1 EX 60 NX` (runs `sweep` only if lock acquired) + `GEOSEARCH busy` on the viewport + `MGET count:{area}` |
| `GET /api/areas/{area}/comments` | `ZRANGE area:{area} 0 -1` + one batched `MGET comment:{id}...` (2 round-trips total; lazily forgets any expired ids) |
| `POST /api/heartbeat` | One `EVAL` Lua script: refreshes `presence:{user}` (`EX 45`) and `active`, clears or refreshes `token:{user}` (`EX 45`), or grants `token:{user}` once `wait:{user}` (`EX 45`) reaches `now` |
| `POST /api/areas/{area}/comments` | One `EVAL` Lua script: checks `token:{user}` and `presence:{user}`, writes `comment:{id}` (`EX 86400`), indexes `area:{area}`, `expire`, `count:{area}`, and `busy`, spends `token:{user}`, and sets `wait:{user}` |

## Store keys

| Key | Type | TTL | Role |
| --- | --- | --- | --- |
| `comment:{id}` | string | 86400s | JSON `{ "text", "area", "created_at" }` |
| `presence:{user}` | string | 45s | `{area}` from latest heartbeat |
| `token:{user}` | string | 45s | `{area}` the visitor may post in; auto-expires if tab closes |
| `wait:{user}` | string | 45s | `{area}\|{unix_secs}` cooldown before next token grant |
| `active` | sorted set | none | member = `{user}`, score = heartbeat unix time; pruned during sweep |
| `area:{area}` | sorted set | none | member = `{id}`, score = `created_at` unix seconds |
| `expire` | sorted set | none | member = `{area}\|{id}`, score = unix time when `comment:{id}` expires |
| `count:{area}` | integer | none | live comments in that block |
| `busy` | geo set | none | member = `{area}`, position = cell center; present only while `count:{area}` ≥ 2 |
| `sweep:lock` | string | 60s | throttles lazy expiry sweeps across all function instances |

## Why lazy sweeps + TTLs replace the 1-second loop

- **Presence & tokens**: Because `presence:{user}`, `wait:{user}`, and `token:{user}` all carry a 45-second Redis TTL, a visitor who closes or hides the tab loses their presence and unspent token automatically without any server sweep.
- **Comment expiry**: `comment:{id}` expires on its own (`EX 86400`). If a reader opens a block before a sweep runs, `Store::comments` checks each comment in the `MGET` batch and runs `FORGET_SCRIPT` on any missing or aged item. For busy-cell counts on the map, `GET /api/areas` runs `Store::maybe_sweep(60)`: at most one request per minute acquires `sweep:lock` and drains `ZRANGEBYSCORE expire -inf now`.

## Still to improve at high scale

- **A crowded block**: `GET /api/areas/{area}/comments` uses a single `MGET`, which keeps Redis RTTs to 2, but still loads all live comments in that block from the last 24 hours. Cap how fast one block accepts posts and paginate the list if blocks grow past hundreds of live notes.
- **The basemap**: `tile.openstreetmap.org` is for light browsing. Move the basemap to a dedicated tile host before a large public launch while keeping OpenStreetMap attribution.
