# 到此一遊

Map comments. The page is a Next.js static export, the API is a stateless Rust Vercel Function (`api/index.rs` backed by `server/`), and the stored comments live in Redis. Sign-in is Supabase Auth: the page holds the session, and the API checks the token.

| Piece | What it is | Where |
| --- | --- | --- |
| Frontend | Next.js 16, React 19, Tailwind CSS 4 | `web/` |
| Backend | Rust (`vercel_runtime` 2.x + Axum 0.8) | `api/index.rs`, `server/` |
| Database | Redis (comments, presence, posting tokens) | `REDIS_URL` |
| Sign-in | Supabase Auth (OAuth session and JWKS) | browser and `server/` |

```mermaid
flowchart LR
  Web["Frontend<br/>Next.js 16 · React 19"]
  Api["Backend<br/>Rust Vercel Function"]
  Db[("Database<br/>Redis")]
  Auth["Supabase Auth"]

  Web -->|"HTTP /api"| Api
  Web -->|"OAuth sign-in<br/>session JWT"| Auth
  Api -->|"Bearer JWT<br/>checked against JWKS"| Auth
  Api -->|"read and write<br/>REDIS_URL"| Db
```

On Vercel, `vercel.json` builds the static site into `web/out`, deploys `api/index.rs` as a single Rust Vercel Function (`maxDuration: 10`), and rewrites `/api/(.*)` to `/api/index`. Every API endpoint is a short-lived stateless HTTP request/response (no WebSockets, no SSE streams, no background ticker) so Fluid Compute pauses instances between requests and keeps Fluid Provisioned Memory low. Locally the page calls `NEXT_PUBLIC_API_URL` (for example `http://127.0.0.1:8787/api`) and `cargo run` inside `server/` listens on port 8787. See [web/README.md](web/README.md) for how to run each part.

## Grid size

The map is cut into square blocks of `AREA_STEP` degrees, `0.001` by default (about 110 metres). Raise it for fewer, larger blocks: `0.01` is about 1.1 km, so a whole neighborhood shares one conversation. `AREA_STEP` must stay between `0.0001` and `0.1`, and the server refuses to start otherwise.

The server owns the value. `GET /api/config` returns `{ "step": 0.01 }` (with `Cache-Control` for CDN caching), and the page draws the grid, snaps taps, and previews the GPS block with that number. Until the API answers, and on the static demo build with no API, the page uses `NEXT_PUBLIC_AREA_STEP`, then `0.001`. Leave `NEXT_PUBLIC_AREA_STEP` unset on a hosted build: the API value is the one that counts, and the build-time copy can only misplace the first paint.

Changing `AREA_STEP` starts a new grid. Comments, presence, and tokens are keyed by the old block ids, so notes written before the change stop appearing. They still expire on schedule. Flush the Redis database if the orphaned keys should go at once.

## Redis

One Redis database, `REDIS_URL`. Nothing is created ahead of time. The first write creates each key. `{user}` is the Supabase user id (`sub`). `{area}` is `floor(latitude / AREA_STEP):floor(longitude / AREA_STEP)`. `{id}` is a new UUID.

| Key | Type | Value | Redis TTL | Lifecycle |
| --- | --- | --- | --- | --- |
| `comment:{id}` | string | JSON `{ "text", "area", "created_at" }` | 86400 seconds | The index is removed when a throttled sweep sees this id is due, or when a list read finds the string missing or older than 24 hours. |
| `presence:{user}` | string | `{area}` from the latest heartbeat | 45 seconds | Refreshed on every heartbeat. |
| `token:{user}` | string | `{area}` the token is for | 45 seconds | Refreshed on heartbeat in the same block; deleted on post or block change; auto-expires if heartbeats stop. |
| `wait:{user}` | string | `{area}\|{unix_secs}` cooldown before next token | 45 seconds | Set on first heartbeat, block change, or post; cleared once the token is granted; auto-expires if heartbeats stop. |
| `active` | sorted set | member = `{user}`, score = heartbeat unix seconds | none | Stale members older than 45 seconds are pruned on sweep. |
| `area:{area}` | sorted set | member = comment id, score = `created_at` unix seconds | none | `DEL`eted when `count:{area}` falls to 0. |
| `expire` | sorted set | member = `{area}\|{id}`, score = expiry unix time | none | `ZREM`ed when that comment is dropped. |
| `count:{area}` | integer | live comments in the block | none | `DEL`eted when it falls to 0. |
| `busy` | geo set | member = `{area}`, position = cell center | none | `ZREM`ed when the count falls below 2. |
| `sweep:lock` | string | `"1"` | 60 seconds | Rate-limits lazy sweeps across concurrent function instances. |

Anyone can read a block. `GET /api/areas/{area}/comments` does not check sign-in. The token is only for posting.

**Config.** `GET /api/config` returns `{ "step": 0.001 }` without opening Redis, and sends `Cache-Control` headers for edge caching.

**Heartbeat & token grant.** `POST /api/heartbeat` (Bearer JWT, `{ "latitude", "longitude" }`) runs one atomic Lua script in Redis: refreshes `presence:{user}` (EX 45) and `active`, clears `token:{user}` if the visitor moved blocks, refreshes `token:{user}` TTL if held for this block, or grants `token:{user}` (EX 45) once `TOKEN_RELEASE_SECS` has elapsed in `wait:{user}`. Replies `{ "area", "token", "cleared", "retry_after" }`.

**Post.** One script, signed in, token required. The text must be non-empty and at most 280 characters. `GET token:{user}` and `GET presence:{user}` must both be this `{area}`. Then `SET comment:{id}` with `EX 86400`, `ZADD area:{area}` (score = unix seconds, member = `{id}`), `DEL token:{user}`, `SET wait:{user}` for `TOKEN_RELEASE_SECS`, `ZADD expire` at `now + 86400`, and `INCR count:{area}`. When the count reaches 2, `GEOADD busy`.

**List.** `ZRANGE area:{area} 0 -1` followed by one `MGET` for all `comment:{id}` strings. A missing string, or JSON older than 24 hours, is removed with the same script as expiry. The response is `{ "comments": [ { "id", "text", "area", "created_at" } ] }`.

**Map counts & lazy sweep.** `GET /api/areas` acquires `SET sweep:lock 1 EX 60 NX` (running `ZRANGEBYSCORE expire -inf now` at most once per 60 seconds across all instances, with zero work when idle), then runs `GEOSEARCH busy` on the viewport expanded by one cell and `MGET count:{area}`. A block is in `busy` only while its count is at least 2.

## How it works

The map is split into blocks of `AREA_STEP` degrees (about a city block at the `0.001` default). Anyone can read a block. A signed-in visitor can write on the block they are standing in, and only while they hold a token. A comment is at most 280 characters and lasts 24 hours. A block with two or more live comments is marked busy.

### Browse and read

```mermaid
flowchart TD
  Open[Open the map] --> Tiles[MapLibre draws OpenStreetMap tiles]
  Tiles --> Move[Pan or zoom]
  Move --> Grid{View is 80 blocks or fewer on each side?}
  Grid -->|yes| Lines[Draw the block grid]
  Grid -->|no| Hint[Show the zoom hint]
  Move --> Counts["GET /api/areas for this view"]
  Counts --> Busy[Shade each block with 2 or more comments and show the count]
  Lines --> Tap[Tap the map]
  Hint --> Tap
  Busy --> Tap
  Tap --> Sheet[Open that block's sheet]
  Sheet --> List["GET /api/areas/{block}/comments"]
  List --> Read[Show comments from the last 24 hours, oldest first]
  Read --> Close[Close the sheet or press Escape]
```

With no API address, as on the GitHub Pages build, the map and the sheet still open. The list stays empty and nothing is posted.

### Sign in and stay on a block

```mermaid
flowchart TD
  Providers["Sign-in providers from SSO_PROVIDERS. Now: Google and Apple"] --> OAuth[Supabase OAuth]
  OAuth --> Session[Browser keeps the session]
  Session --> Fly[First GPS fix flies the map there]
  Fly --> Beat["POST /api/heartbeat with Bearer JWT and GPS every 15s while visible"]
  Beat --> Check{JWT audience is authenticated and provider is allowed?}
  Check -->|no| Reject[401 / 403]
  Check -->|yes| Presence["Refresh presence (45s TTL) and grant token after TOKEN_RELEASE_SECS"]
  Presence --> Outline[Outline that block as yours]
  Beat --> Hidden[A hidden tab pauses all polling and heartbeats]
  Presence --> Drift{GPS moves to another block?}
  Drift -->|yes| ClearHeld[Drop the token and restart wait]
  Presence --> Stale{No heartbeat for 45 seconds?}
  Stale -->|yes| Drop[Redis TTL expires presence, wait, and token]
  Session --> Out[Sign out clears the fix, the sheet, and the timer]
```

### Demo

`/demo`, or `?demo=1` on any page, walks the same screens without Supabase, GPS, or the API. The sample notes sit in the block under the map center and the two blocks north and east of it. A demo post stays in the browser and returns the control to waiting.
