# Trip planner

Plan ferry trips: see published schedules by date, chain ferry routes into
multi-hop trips that change boats at a terminal (for example Fauntleroy to
Vashon to Southworth, or Anacortes through the San Juans), and plan round
trips with a stay between the two directions. Drives between terminals
(Kingston to Edmonds, drive to Mukilteo, Mukilteo to Clinton) are cancelled;
see "Drive-time service".

## Decisions

- **Mode:** car first. Every table, query and response carries a `mode`
  field so walk-on can be added later.
- **Passengers:** default to a car with its driver only; a selector adds
  passengers by fare category.
- **No new API keys** (2026-12-09): anything in the plan that needs one is
  cancelled. That cancels drive links (phase 2), since every drive-time
  service needs a key. The fares API takes the WSF access code the server
  already uses, so phase 3 stays.
- **Free APIs only.**
- **Search runs on the server** (`/api/v1/plan`).
- **Published schedules only:** no estimated schedules beyond WSF's
  published range for now.
- **Fares are in scope** (WSF fares API).
- Outbound requests carry only the tool name, no personal information.

## Phases

### 0. Finder data struct (tech debt)

Done 2026-12-09: a `Fetched` trait (`src/finder.rs`) implemented by
`FinderDocs` (`src/web/fetches.rs`), the details compared as values, and
`advise` taking an `Asked` sailing.

- Replace `Scope`'s lookup closures in `src/finder.rs` (`crossings`,
  `schedules`, `sailings`, `vessel_loads`, `route_loads`, `advice`) with one
  struct of fetched data that the web layer fills and the finder reads.
- Replace the details rebuild that compares `format!("{info:?}")` every
  frame with a version counter that goes up when any fetch lands.
- Give `advise` a small argument struct instead of eight arguments, since
  the planner will call it too.
- No visible change; the existing finder tests pass unchanged.

### 1. Published schedules by date

Done 2026-12-09:

- The poller fetches every day after the next up to the last WSF has
  published (`validdaterange`, capped at 200 days), once a trip day and
  whenever that last day moves; today and tomorrow reload as before. Simpler
  than the hourly refresh first planned for days 2 to 14: a change to a day
  ahead shows within a day, and hourly once it's tomorrow.
- The days ahead are kept in memory as assembled schedules; after a restart
  they answer "still loading" until the first look-ahead finishes.
- `/schedule?route=&date=` serves one trip day from today's to the last
  published, and every schedule notes that last day (`published_thru`).
  Days gone or not yet published get a 404 saying why.
- A route's details end with "Schedule for another day", a date field
  bounded to the published days; a day picked opens a page over the details
  with each terminal's sailings and footnotes, the boats marked as WSF's
  plan so far. Terminals' details don't offer it yet.
- The offline fake WSF answers `validdaterange` (21 days ahead by default,
  `FAKE_WSF_PUBLISHED_DAYS`), and `dev:smoke` checks the day page.

### 2. Drive links (cancelled)

Cancelled 2026-12-09: no new API keys, and every drive-time service needs
one. The planned openrouteservice fetch tool and the server's drive module
with peak factors by time band were written and removed uncommitted. A
keyless way back would be routing ourselves over OpenStreetMap data (for
example OSRM in a container on a Washington extract).

### 3. Fares

Done 2026-12-09 (`crates/server/src/fares.rs`):

- The fares API answers without the access code, though the server sends
  it as for every WSF request.
- One `farelineitemsverbose/{date}` answer (about 200 KB) holds every
  terminal pair's fares for a date. Rather than fetch every date to the last
  published (about 100 days), dates a week apart are sampled and each change
  between samples narrowed to its day: about 16 requests when nothing
  changes. A change undone within a week between samples would be missed.
  Kept in memory, loaded at start, and again when the last published date
  moves or the fares flush date does (at most every 6 hours).
- WSF collects each fare on one side of a crossing only (the other
  direction's items are 0), and its round-trip fares are always the two
  one-way fares added (checked on every pair and item, 2026-12-09). So only
  one-way fares are kept: a trip's fare is its legs' one-way fares added,
  each by its own date, which also prices a round trip spanning a change
  of season.
- `/fares?from=&to=&date=` serves a pair's items (passes and multi-ride
  cards left out) and a quote for the party: `vehicle` (`car` under 22 ft,
  the default, `small_car` under 14 ft, `motorcycle`), `senior_driver`, and
  `adults`, `seniors`, `youth` besides the driver. Longer vehicles
  (length-based fares) aren't offered yet.
- Between the San Juan islands WSF sells no passenger fares: passengers
  ride free there. A missing vehicle fare, or a passenger fare missing
  where others are sold, leaves the quote out rather than guessing.
- The offline fake WSF serves the saved answer for 60 days, vehicle fares
  up a quarter from 30 days ahead (`FAKE_WSF_FARE_DAYS`,
  `FAKE_WSF_FARE_CHANGE_DAYS`).

### 4. Planner core (`crates/server/src/plan.rs`)

Done 2026-12-09: pure and unit-tested; `/plan` (phase 6) is its first
user.

- **Search:** from each sailing leaving the first terminal at or after the
  time asked, follow each boat to its stops and change boats there, trying
  the first two catchable sailings per route and next stop, at most 4
  ferries and 4 hours between boats. Exhaustive over sensible trips
  rather than a RAPTOR: the network is small (a dense five-island mesh
  plans in under a millisecond). A car stays aboard through a boat's
  stops (one ferry), never passes a terminal twice, and takes no sailing
  that loads passengers only.
- **Transfer rule (car):** a sailing can be caught when the incoming boat
  arrives by its departure less the arrive-by lead at that terminal. The
  first sailing is the one leaving at or after the time asked; the trip
  says when to be there for it.
- **Options:** those no other beats on leaving later, arriving sooner,
  fewer ferries and less chance of a miss (an unknown chance counts as the
  worst), the first 5 by departure. Each carries its wait ashore and fare
  (legs' one-way fares added, unknown if any is).
- **Risk per connection:** how late sailings like the incoming one left,
  taken as how late it arrives, and how many didn't go, against the slack:
  the chance of a miss, how many sailings that's from (under 10 flagged
  as few), and the next boat the same way. A trip's chance is that of
  missing any connection.
- **Flags:** a leg boarding where WSF takes reservations, its schedule
  footnotes, an arrival estimated from the usual crossing time (WSF
  leaves some out; a stop with neither is left out).
- **Left for phase 6, which gathers the inputs:** the lead at each
  terminal (today's advice, WSF's guidance for other days, which needs
  `advice::guidance` made public), each incoming sailing's lateness from
  the history (by route, terminal and time of day), usual crossing times
  (`stats::crossings`), fares, and how full drive-up usually is on
  reservation routes.
- **Queries:** depart-after only; arrive-by ("last boat home") later.

### 5. Round trips

Done 2026-12-09 (`plan::round_trips`, pure and unit-tested like phase 4):

- For each way there `plan` offers, a way back: with "at least N
  minutes", the first back after the stay; with "back by T", the last
  back arriving by then (the less risky of two leaving alike). A way there
  with no way back is dropped, so up to 5 round trips.
- The stay runs from driving off at the far end to being in line to come
  back (the return's arrive-by time).
- Each pair carries the chance of missing a connection either way and
  the two ways' fares added (WSF's round-trip fare, see phase 3).
- Overnight stays work when the sailings given span the days: phase 6
  loads each day the stay may reach (a stay is capped there).

### 6. API

Done 2026-12-09: `GET /api/v1/plan` (`crates/server/src/planning.rs`).

- **Query:** `from`, `to` (WSF ids), `date` (a trip day, today's by
  default), `after` (`09:30` Pacific on that day; now for today, else the
  day's start), `mode=car`, the party as for `/fares`, and for a round trip
  `stay_min` (up to 3 days) or `back_by` (`18:00` on the day, or
  `2026-12-26T18:00`, up to 3 days on). `after` is when the car can be
  at the first terminal: the first sailing is one it can be in line for by
  then, the same rule as a change of boat (decided 2026-12-09; it first
  bounded the departure, which offered sailings whose "be there" time had
  passed). The answer echoes it as `ready_ms`.
- **Stops** (added with plan mode): `via=22:60,20`, each a terminal and
  the minutes to stay (0 or none to pass through), at most 4, none the same
  as the one before. A stop with a stay splits the way there into parts:
  `plan::journeys` takes each way to the first such stop `plan` offers,
  then from each stop, once the stay is up, the way that arrives first. A
  pass-through stop must lie on the part's way, aboard or changing boats
  (the search's paths are filtered for it).
- **Answer:** `Plan`, its `options` each a way there (`there`, one trip per
  part, with `stop_stays_ms`), and with a stay a way back, with legs,
  connections, risk, fares and the stay.
- **Today's default** `after` is now to the minute, so a minute's asks
  share one memoized plan.
- **Sailings:** the published schedules for the trip day and the next (or,
  with a stay, each day it may reach); 503 while the first day is loading,
  404 `not_published` for a day gone or not yet published.
- **Leads:** the advice's arrive-by lead for each sailing it covers (today
  and tomorrow, kept as it's published every minute), WSF's guidance for
  other days (busy times and holidays as the advice takes them).
- **History,** summed up hourly in memory: each sailing that was to leave in
  the last 56 days, by terminal pair, with its time of day and how late it
  left (`trips`), or that WSF cancelled (`sailing_space`); sailings "like"
  one leave within 15 minutes of its time of day, any day of the week.
  Usual crossing times are the last 30 days' medians.
- **Memoized** per normalized query for its max-age: a minute for today
  (the advice moves), 10 minutes for other days.
- **Memo cap:** at most 2,000 statistics and plans are kept at once; past
  it, the one going stale soonest goes. Many distinct queries (one client
  or many) can't grow memory past that.
- **Rate limit: to set on the cluster side before the UI ships it.**
  Proposed 2026-12-09: 60 a minute per client IP with bursts of 30, as a
  Traefik `rateLimit` middleware on `/api/v1/plan` only, keyed on the real
  client IP (`X-Forwarded-For` at the right depth if anything sits in
  front of Traefik). A plan takes well under a millisecond of search plus
  copying the day's schedules, and repeats are memoized, so the risk is
  many distinct queries rather than any one.

### 7. UI

Done 2026-12-09 (`src/trip.rs`, pure and unit-tested; the finder renders
and wires it). Reworked the same day from typed "From → To" to a mode
switch with fields, and stops on the way:

- **Plan mode:** a route button beside the map settings switches the
  finder from searching to planning (pressed while planning); a "Plan a
  trip" heading takes the search field's place, so the field keeps nearly
  its full width when searching. Pressed again, it's back to searching.
- **Where:** From and To pick from the terminals by name (swap button
  between them); up to 4 stops, each with a stay at least (pass through, 30
  min to 24 h) and a remove button. While From or To is open, a terminal
  clicked on the map fills it. The trip's title follows ("Fauntleroy →
  Southworth → Vashon Island").
- **Choices:** the day (bounded by today and the last published), when the
  car can be at the first terminal (now by default), coming back (one way,
  after a stay of at least N hours, or back by a time; straight home, not
  back through the stops), and "Who's going" folded into a line (vehicle,
  senior driver, passengers), open once it's other than a car and driver.
  They're kept across trips and modes.
- **Ways to go** as cards: times (with the day where it's not the one
  asked), ferries, time between boats, fare for the party, the chance of a
  missed connection in words (marked where it matters), then "Be at X by",
  each ferry with its boat, reservations and footnotes, each change with
  its spare time, record and the next boat if missed, each stop's time
  there and "Back in line at X by"; a round trip adds the stay and the way
  back.
- **Map:** the chosen way's legs and terminals lit, everything else faded;
  the map flies to them once the plan arrives, and on choosing another.
- **Phones:** all of it in the bottom sheet, as other details are.
- `dev:smoke` checks the route button, From and To naming the trip, ways
  to go for tomorrow, choosing another, a stop with a stay, a round trip,
  and back to searching, at every size and map mode.

### Testing

- Unit tests for search, transfer rule, risk and round-trip pairing on
  hand-built timetables.
- Extend the offline harness (`tools/dev/offline/fake_wsf.py`) with
  far-ahead schedules and fares.
- API tests first, then one browser pass per phase.

## Order

0, 1, 3, 4, 5, 6, 7 (2 cancelled). Phases 1 and 3 gather the schedules and
fares that phase 4's search needs.

## Drive-time service

Status: spike done 2026-12-09. First decision: option 2 below,
OpenRouteService free-flow times stored once per link, times our own peak
factors. Then cancelled the same day: every service below needs an API key.

What the spike had to answer for each candidate:

- Free use without a paid plan, and its request limits.
- Whether the terms allow storing results and deriving statistics.
- Traffic-aware timings (current or typical by time of day).
- Coverage of every drive link, including the Kitsap and Olympic peninsula
  and Whidbey Island links, not only Seattle-area freeways.

### Candidates

| Service | Free use | Storing results | Traffic | Covers our links |
|---|---|---|---|---|
| TomTom Routing | 2,500 non-tile requests a day | No: caching only as long as the response's cache headers allow, never to serve several users; no derived databases | Yes, live and historical (`departAt`) | Yes |
| HERE Routing | Free monthly allowance (figures vary by source; card on file) | No: results at most 30 days outside HERE's platform | Yes | Yes |
| Mapbox Directions | About 100,000 requests a month | No: current product terms forbid caching or storing Directions and Navigation results | Yes (`driving-traffic`) | Yes |
| Google Routes | 5,000 traffic-aware requests a month (Pro SKU; billing account required) | No: only coordinates for 30 days and place IDs may be kept | Yes | Yes, but ruled out even live: terms 3.2.3(e) forbid using it "with or near a non-Google Map", and the app is our own map |
| WSDOT Travel Times | Free, same access code as WSF | Terms not found; public agency data | Yes, current and average | No: Seattle-area freeway corridors only (Seattle to Lynnwood or Everett, Bellevue, Federal Way, SeaTac...), nothing on SR 104, SR 525, SR 305, SR 3, SR 16 or the islands |
| OpenRouteService | Free daily allowance | Yes (OpenStreetMap data, ODbL with credit) | No, free-flow only | Yes |

Clause references come partly from developers' readings of the terms (the
TomTom and HERE pages render with script and couldn't be read directly);
check the current text before relying on any one of them.

### Finding

No free service both has traffic-aware timings for our links and lets us
store them. Recording timings over time, as decided, would break the terms
of every commercial service. Options:

1. **Ask at plan time, store nothing.** TomTom with `departAt` gives a
   time-of-day aware estimate (its historical traffic shows rush hour)
   without us keeping anything. Costs: a request per drive leg per plan
   within 2,500 a day, plan results with drive times can't be memoized
   across users, a secret key, and TomTom attribution.
2. **Free-flow baseline plus our own rush-hour factor.** OpenRouteService
   times stored once per link (allowed under the ODbL), scaled by a peak
   factor we set per link and time band. Fully ours, but the rush hour
   figures are guesses.
3. **Both:** option 2 as the always-available fallback, option 1 when the
   daily allowance lasts.
