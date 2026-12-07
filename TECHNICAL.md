# Technical design

This is how [DESIGN.md](DESIGN.md) is built. Next.js is the static page. A stateless Rust Vercel Function (`api/index.rs` sharing `server/`) owns areas, comments, presence, and tokens. Redis stores them. OpenStreetMap is the basemap under the grid.

## Stack

| Piece | Choice | Role |
| --- | --- | --- |
| Page | Next.js (static export) | Map, grid, comment list, token wait state |
| Sign-in | Supabase Auth | Apple, Google, and Facebook only |
| Map | MapLibre GL JS, client only | OpenStreetMap raster basemap plus the grid |
| API | Rust (`vercel_runtime` 2.x, Axum 0.8, Tokio) | Area snap, comments, HTTP heartbeat, lazy token grant |
| Store | Redis | Comments with a 24-hour life, presence, tokens |
| Expiry & TTL | Redis TTLs + lazy sweep | `presence:{user}`, `wait:{user}`, and `token:{user}` carry 45s TTLs; comment indexes are swept lazily at most once per 60 seconds |

The browser never decides the room id and never issues a token. Next.js does not write comments. It exports static HTML/JS, signs the user in through Supabase, and calls the Rust API over short-lived HTTP requests so Vercel Fluid Compute pauses function instances immediately between calls.

The public `tile.openstreetmap.org` images are the basemap for a light deployment, with `© OpenStreetMap contributors` on the map. They are already painted, and that service is for light browsing. A public launch moves the basemap to a tile host that allows the traffic. The grid is drawn by this app either way.

## Area id

The server snaps both coordinates. `step` is `AREA_STEP`, `0.001` by default and allowed between `0.0001` and `0.1`. The cell index uses floor division, which matches the positive remainder in the product design and stays stable for negative coordinates.

```text
cell(value) = floor(value / step)
area = cell(latitude) + ":" + cell(longitude)
```

The block's southwest corner on the map is `cell * step`. Its width and height are `step` degrees. A wider step means fewer, larger blocks, so more visitors share one conversation. A post, a token, and a comment list all use the `area` computed by Rust from the coordinates in that request.

The client may preview the cell for drawing, and it must use the same step. `GET /api/config` returns `{ "step" }` once at startup without connecting to Redis and carries `Cache-Control` headers for CDN caching; the page falls back to `NEXT_PUBLIC_AREA_STEP`, then `0.001`, until that answer arrives and on the static build with no API. Taps, the grid, the GPS block outline, and the block label all use the fetched value.

## Page

One Next.js route. The map component is loaded only in the browser, because MapLibre uses WebGL.

Without a Supabase session the route renders the map only. There is no comment control and no token notice. `GET /api/areas` and `GET /api/areas/{area}/comments` stay public.

On the initial GPS fix, on block changes, and every 15 seconds while the tab is visible, a signed-in page sends latitude and longitude to `POST /api/heartbeat`. The map outlines the cell Rust returns as the writable block. Panning does not change it. With no fix, no cell is outlined and the comment control stays closed.

The viewport asks Rust for counts:

```text
GET /api/areas?south&west&north&east
```

The response is the cells in that box whose live comment count is 2 or more. Each item is `area`, `count`, and the southwest corner. The page fills those cells. The count is a label anchored to the top edge of the cell, above the fill, so it sits on top of the area. A cell that is absent from the response is an ordinary grid line. While visible, the page refreshes viewport counts every 60 seconds. Tapping a cell loads its list (and refreshes every 20 seconds while open and visible). This tap works with or without a session:

```text
GET /api/areas/{area}/comments
```

The list is every unexpired comment for that area, oldest first. The count on top of the cell and the length of this list are the same set. A cell with one comment has a list and no number on the map.

## Comments

A comment is one Redis string and one member of the area's sorted set.

```text
comment:{id}                  string, EX 86400
                              { "text", "area", "created_at" }
area:{area}                   ZSET
                              member = comment id, score = created_at unix seconds
```

`POST /api/areas/{area}/comments` checks four things, then writes the comment and index keys in one Lua script. The Supabase JWT is valid and the provider is allowed (`SSO_PROVIDERS`). The user's latest coordinates snap to `{area}`. The user holds `token:{user}` and its value is that same `{area}`. The text is non-empty and at most 280 characters. The token key is deleted and `wait:{user}` is set for the next `TOKEN_RELEASE_SECS` cooldown in the same atomic step. A failed check writes nothing.

Reading a list runs `ZRANGE` and then a single `MGET` for all `comment:{id}` keys. A missing string means the 24-hour key expired. That id is removed from the sorted set and is not returned. The count for the map is the number of ids that still have a string. A cell is included in `GET /api/areas` only when that number is 2 or more.

`GET /api/areas` runs a throttled lazy sweep (`SET sweep:lock 1 EX 60 NX`) at most once every 60 seconds across all function instances, dropping due entries from `expire` so highlighted blocks disappear as comments age out with zero background process when idle.

## Sign-in

Supabase Auth is the only sign-in. In the Supabase project, Apple, Google, and Facebook (or the subset in `SSO_PROVIDERS` / `NEXT_PUBLIC_SSO_PROVIDERS`) are enabled. Email, phone, magic link, anonymous, and every other provider stay disabled.

The browser session keeps the Supabase access token. Reading the map and the comment lists does not require it. `POST /api/heartbeat` and `POST /api/areas/{area}/comments` do. Rust checks the JWT against the Supabase JWKS (caching keys in memory on warm function instances), reads `sub` as the user id, and rejects a token whose provider is not allowed.

Redis keys use that `sub`. Two browsers signed in as the same user share one `presence:{user}`, `wait:{user}`, and `token:{user}`.

## Presence and tokens

The signed-in page calls `POST /api/heartbeat` with `Authorization: Bearer <access_token>` and `{ "latitude", "longitude" }` on initial fix, when crossing into a new block, and every 15 seconds while the tab is visible. Rust snaps the area and runs one atomic Lua script in Redis:

```text
presence:{user}               string, EX 45, value = area
wait:{user}                   string, EX 45, value = "{area}|{ready_unix_secs}"
token:{user}                  string, EX 45, value = area
active                        ZSET
                              member = Supabase user id, score = unix seconds of this heartbeat
```

- If `token:{user}` already matches `area`, its 45-second TTL is refreshed and the token is returned.
- If `token:{user}` belongs to a different block, it is deleted (`cleared: true`) and `wait:{user}` starts a new `TOKEN_RELEASE_SECS` wait in the new block.
- If no token is held and `wait:{user}` for this block has reached `now`, `token:{user}` (`EX 45`) is written and `wait:{user}` is deleted.
- Otherwise `wait:{user}` is set/refreshed and `retry_after` tells the page how many seconds remain until the token is ready.
- If a visitor closes or hides the tab, heartbeats stop and `presence:{user}`, `wait:{user}`, and `token:{user}` expire automatically in Redis after 45 seconds.

The response is `{ "area", "token", "cleared", "retry_after" }`. When `token` transitions to a block id, the page runs the stamp animation and shows the token notice pointing to the GPS block.

The comment control is shown only when the open block is the GPS block and the page holds a token for it. Posting spends the token and starts a new `wait:{user}` window.

## Out of scope

A public profile and a history past 24 hours are out of scope. Sign-in is only the Supabase user id used for presence and token grants. The page does not write to OpenStreetMap.
