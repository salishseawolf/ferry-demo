# Trip planner

Plan ferry trips: see published schedules by date, chain ferry routes into
multi-hop trips with drives between terminals (for example Kingston to
Edmonds, drive to Mukilteo, Mukilteo to Clinton), and plan round trips with
a stay between the two directions.

## Decisions

- **Mode:** car first. Every table, query and response carries a `mode`
  field so walk-on can be added later.
- **Passengers:** default to a car with its driver only; a selector adds
  passengers by fare category.
- **Drive times:** free-flow times from OpenRouteService, fetched once per
  link and stored, multiplied by our own peak factors per link and time of
  day so rush hour shows. Chosen 2026-12-09 after the spike found no free
  traffic-aware service whose terms allow storing timings (see "Drive-time
  service").
- **Free APIs only:** the drive-time service must be usable at no cost, and
  its terms must allow storing results.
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

### 2. Drive links

- A list of drive links: terminal pairs on the same landmass (Edmonds and
  Mukilteo, Kingston and Bainbridge, Southworth and Bremerton, Clinton and
  Coupeville, and so on), each with a `mode` (car only for now).
- A mise task fetches each link's free-flow time and distance from
  OpenRouteService's driving profile, avoiding ferries, and writes them to a
  data file in the repo, like the OSM route lines (`tools/routes`). It runs
  only when links are added or roads change, so the server has no runtime
  dependency on ORS and no ORS key in the cluster.
- The ORS key comes from 1Password at run time; requests carry only the
  tool name.
- Credit OpenStreetMap and openrouteservice in the app, next to the existing
  OSM credit.
- Peak factors per link and time band (for example weekday morning peak,
  midday, evening peak, night, weekend), set by us in the same data file.
  A link's drive time is its free-flow time times the factor for the band
  it's driven in.
- The server loads the file as reference data, like the network.

### 3. Fares

- Poll WSF's fares API (fare line items per terminal pair, trip date, one
  way or round trip) per fare season; refresh when its flush date moves.
- Inputs: vehicle class (default a standard car under 22 ft, driver
  included) and extra passengers by category.
- Use WSF's own round-trip pricing rather than modeling where fares are
  collected.

### 4. Planner core (`crates/server/src/plan.rs`)

- Pure and unit-tested: a RAPTOR-style search over the day's sailings and
  the drive links, one round per extra ferry.
- **Transfer rule (car):** a sailing can be caught when arrival at its
  terminal is no later than departure minus the arrive-by lead from advice.
  Drive time is the link's free-flow time times its peak factor for the
  time band being driven.
- **Options:** the best set trading off arrival time, number of ferries,
  total waiting and risk, about five at most.
- **Risk per connection:** from history, the incoming leg's delay
  distribution and cancellation rate against the slack ("missed about 1 in
  12; next boat 40 min later").
- **Flags:** reservation routes (with how full drive-up usually is),
  sailings with notices, few observations.
- **Queries:** depart-after first; the shapes leave room for arrive-by
  ("last boat home") later.

### 5. Round trips

- Outbound, a stay ("at least N hours" or "back by T"), then return.
- Paired options with time at the destination and the combined round-trip
  fare.

### 6. API

- `GET /api/v1/plan?from=&to=&date=&depart_after=&mode=car&vehicle=&passengers=&stay_min=|back_by=`
- Memoized per normalized query, like the stats documents.
- This endpoint costs more than the others: settle its rate limit with the
  cluster side before release.

### 7. UI

- Typing two terminals in the search bar ("From → To") switches to
  planning.
- An options list, each option a compact timeline (ferry, drive, wait) with
  fare, risk and flags.
- Choosing one lights its legs on the map with the existing highlighting,
  plus dashed drive links.
- Phones: options in the bottom sheet.

### Testing

- Unit tests for search, transfer rule, risk and round-trip pairing on
  hand-built timetables.
- Extend the offline harness (`tools/dev/offline/fake_wsf.py`) with
  far-ahead schedules, fares and a fake drive service.
- API tests first, then one browser pass per phase.

## Order

0, 1, 2, 3, 4, 5, 6, 7. Phases 1 to 3 gather the schedules, drive times
and fares that phase 4's search needs.

## Drive-time service

Status: spike done 2026-12-09. Decision: option 2 below, OpenRouteService
free-flow times stored once per link, times our own peak factors.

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
