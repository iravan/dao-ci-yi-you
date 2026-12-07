# Frontend

The page in this folder. The build spec is [TECHNICAL.md](../TECHNICAL.md). The area id is `floor(latitude / step):floor(longitude / step)` (`step` comes from `GET /api/config`, `0.001` by default). Rust computes it for every post, token, and comment list. The copy in `lib/area.ts` is only for drawing.

The page calls the Rust Vercel Function under `/api` and Supabase when `NEXT_PUBLIC_SUPABASE_URL` and `NEXT_PUBLIC_SUPABASE_ANON_KEY` are set. `NEXT_PUBLIC_API_URL` defaults to `/api`, which is the same origin on Vercel; set it to an absolute address when the API lives elsewhere (such as `http://127.0.0.1:8787/api` locally), or to empty to keep the page read-only. Without those, the map still opens and a tap shows an empty 24-hour list.

## Map

- [x] One Next.js route, map filled to the viewport, MapLibre loaded only in the browser. Its module worker is served at `/maplibre-gl-worker.mjs`, because the bundler does not place that file next to the library chunk.
- [x] OpenStreetMap raster tiles, with `© OpenStreetMap contributors` on the map.
- [x] Flat map: no pitch, no rotate.
- [x] Grid lines at `step` degrees (`GET /api/config`, default `0.001`). Southwest corner of a cell is `cell * step`.
- [x] Grid is omitted when a viewport axis covers more than 80 cells, or when the view crosses the antimeridian. A short hint asks for a closer zoom.
- [x] Tap a cell to select it. Panning does not change the selected cell or the writable cell.
- [x] The writable cell is a solid outline. A selected cell that is not the writable one is a dashed outline.
- [x] A cell with 2 or more live comments is filled, and its count sits on the top edge, above the fill. A cell with one comment or none has no count and no fill.
- [x] `GET /api/areas?south&west&north&east` on move end, every 60 seconds while visible, and after a successful post. Draw only the cells in that response. A cell absent from the response is an ordinary grid line.
- [ ] Move the basemap off `tile.openstreetmap.org` before a public launch. Keep the same attribution line for OpenStreetMap data.

## Comments

- [x] The sheet lists comments oldest first. Empty copy is the 24-hour window, not a permanent empty room.
- [x] The count on a cell and the length of its list are the same set. The sample place has a 1-comment cell with no number, and cells of 2 and 3.
- [x] `GET /api/areas/{area}/comments` on tap (and polled every 20 seconds while open and visible), for everyone, signed in or not.
- [x] Show a loading state and a failure state. Do not keep a list from the previously opened cell.
- [x] The sample list is only used in demo mode (`/demo` or `?demo=1`). Live comments come from Rust.

## Sign-in

- [x] Provider buttons from `NEXT_PUBLIC_SSO_PROVIDERS` (subset of Apple, Google, Facebook; default Google and Apple). No email, phone, or other provider.
- [x] Supabase Auth on those providers only. `NEXT_PUBLIC_SUPABASE_URL` and `NEXT_PUBLIC_SUPABASE_ANON_KEY`.
- [x] Signed out: map, grid, counts, read-only sheet, and the sign-in buttons. No comment control, no token notice, no heartbeat, no writable outline.
- [x] Signed in: keep the Supabase access token for `POST /api/heartbeat` and `POST /api/areas/{area}/comments`.
- [x] Sign out stops heartbeat timers, clears the GPS fix and token notice, and returns to the signed-out page.
- [x] The real page has no preview control. Demo mode is `/demo` or `?demo=1`, and it is off by default.

## Position, presence, token

- [x] Writable outline, wait line, token notice, and composer exist as states. Demo mode walks them.
- [x] The notice names the current GPS block (its southwest corner) and stays up while another block is open. Activating it opens that GPS block.
- [x] The composer is mounted only when the open block is the GPS block and a token is held for it. Posting returns the sheet to the wait state.
- [x] Ask for a GPS fix only after sign-in (`watchPosition`). No fix: no outline, sheet stays read-only.
- [x] Send `POST /api/heartbeat` with `Authorization: Bearer <supabase access token>` and `{ "latitude": <number>, "longitude": <number> }` on initial fix, when moving into a different block, and every 15 seconds while visible (or sooner when `retry_after` indicates a pending token grant).
- [x] Pause heartbeats and polling when the tab is hidden or the page closes, so function instances stay idle and Redis TTLs expire stale presence/tokens after 45 seconds.
- [x] Update `writable` (`reply.area`) and `tokenArea` (`reply.token`) from the heartbeat response; play the stamp animation and show the notice when a token arrives, and clear it when `reply.token` is `null`.

## Posting

- [x] `POST /api/areas/{area}/comments` with `Authorization: Bearer <access token>` and `{ "text": "<text>" }`. `area` is the GPS block the server last computed, not a cell chosen on the map.
- [x] Reject an empty draft in the form. The maximum length is 280 characters, the same limit Rust enforces.
- [x] On success, append the stored comment from the response, clear the composer, refresh viewport counts, and return to waiting. On failure, keep the draft and show the localized error.
- [x] Next.js does not write comments and does not issue tokens.

## Checks

- [x] `22.3194, 114.1698` previews as `22319:114169` at `0.001` step, southwest `22.319°N  114.169°E`.
- [x] `-0.0001` previews as cell `-1`, southwest `-0.001`.
- [x] Signed-out tap reads a list and never shows the composer.
- [x] Holding a token while reading another block keeps the composer closed and the notice pointed at the GPS block.
- [x] After a successful post, the wait state is back and the new comment is in the list.
