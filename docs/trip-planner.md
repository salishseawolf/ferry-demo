# Trip planner

Plan ferry trips: see published schedules by date, chain ferry routes into
multi-hop trips that change boats at a terminal (for example Fauntleroy to
Vashon to Southworth, or Anacortes through the San Juans), and plan round
trips with a stay between the two directions. Between ferries a trip may
drive from one terminal to another (Bremerton to Seattle, drive to
Mukilteo, Mukilteo to Clinton), on drive times we route ourselves (phase
2).

## Decisions

- **Mode:** car first. Every table, query and response carries a `mode`
  field so walk-on can be added later.
- **Passengers:** default to a car with its driver only; a selector adds
  passengers by fare category.
- **No new API keys** (2026-12-09): anything in the plan that needs one is
  cancelled. Every drive-time service needs a key, so drive links (phase
  2) were cancelled, then brought back on 2026-12-10 routed by ourselves
  over OpenStreetMap (OSRM), which needs none. The fares API takes the WSF
  access code the server already uses, so phase 3 stays.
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
  each day answers "still loading" until the look-ahead reaches it. It
  publishes as it goes (each of the first 14 days, then every 14), since
  the whole run takes many minutes (fixed 2026-12-10: it published only at
  the end, so after a restart nothing past tomorrow could be planned for a
  long while).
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

Done 2026-12-10 (`crates/server/src/drives.rs`, `tools/drives/`), after
being cancelled on 2026-12-09 for want of a keyless drive-time service: we
route ourselves. The first table has 26 pairs (52 drives), from Seattle to
Fauntleroy at 19 minutes to Bainbridge Island to Point Defiance at 88.

- **Drive table:** `mise run drives:build` downloads Geofabrik's
  Washington extract (about 370 MB, kept out of git), runs the official
  OSRM image in podman over it, and writes the free-flow minutes between
  every pair of terminals, both ways, to `crates/server/data/drives.json`.
  Only pairs within 300 minutes are kept (90 until 2026-12-11), so every
  pair joined by road. It also lists the drives that cross the Tacoma
  Narrows Bridge eastbound (`narrows_east`, from each route's line through
  the bridge), which pay its toll: $5.50 for a car without a pass, at the
  booth (`drives::NARROWS_TOLL_CENTS`, since 2026-12-11; WSTC's rate since
  October 2022, $4.50 with a Good To Go! pass, $6.50 by mail), added to
  the trip's fare and named on the
  drive's step. The file carries the extract's
  date and "© OpenStreetMap contributors" (ODbL), and is committed, so
  neither the server nor the offline harness makes any outbound call for
  it. Rebuilt by hand when terminals or roads change.
- **Traffic padding:** free-flow times 1.4 at busy times (Pacific, by
  when the drive starts), 1.0 otherwise (changed 2026-12-10 from 1.6 and
  1.2), plus a flat 10 minutes to get off the boat and into the next
  line. Busy times are the ferry advice's
  (`calendar::busy`, since 2026-12-10; first weekdays 6:30 to 9:30 AM and
  3 to 7 PM only): weekday commutes 6 to 9 AM and 3 to 7 PM, Friday
  afternoons 1 to 8 PM, weekends 9 AM to 7 PM, and holidays with their
  long weekends all day. The factors are guesses, kept as constants: the
  recorder sees ferries, not roads, so dev data can't check them. Not
  modeled: which way traffic flows, which road, a drive running into a
  busy time, and the day's actual traffic.
- **Roads on the map** (2026-12-10): the same build asks OSRM for each
  pair's route (one way, from the lower id), merges the stretches pairs
  share by OpenStreetMap node, and keeps them exact (20 m) in
  `data/osrm/drive-roads-exact.json`, out of git. Then, for looks over
  accuracy, `tools/drives/generalize.py` (rerun alone with
  `GENERALIZE_ONLY=1 mise run drives:build`) merges roads within 2.5 km
  of each other: each road walked in 400 m steps snapped to shared
  anchors (main roads first, terminals and SeaTac pinned), anchors moved
  to the middle of what they caught, the lines simplified to 250 m and
  smoothed (Chaikin, 3 rounds). A point where roads meet always snaps to
  the same anchor, so drives stay joined, and each drive is trimmed of
  dead ends but its own two (overshoots by one-way streets near a
  terminal); the build fails unless every drive is one unbroken line
  between its ends. It writes `crates/server/data/drive-roads.json` (42
  lines, 732 points), with the lines each pair takes. The
  server serves them in `/network` (`roads`, `drives`); the map draws them
  faintly in ochre (0.75 px at 35%, chosen 2026-12-10 from four mockups
  so the ferries lead) under the ferry routes, on both maps, as the "Drive
  connections" layer (on by default, in the map settings), and lights a
  chosen way's drives with its legs. All 33 pairs for now; the user will
  pick out ones to drop.
- **Search:** at a change, the car either stays at the terminal it landed
  at, as before, or drives to another terminal in the table. A sailing
  there is caught when landing, plus the padded drive, is no later than
  its departure less that terminal's arrive-by lead. At most 2 drives a
  trip, and only between ferries: the first boat leaves From and the last
  lands at To. With all else equal, fewer drives beats more. The chance
  of a missed connection after a drive comes from the ferry's lateness
  alone; the padding stands for the road.
- **API:** a `PlanConnection` says whether it's a drive, with the
  terminal driven to and the padded minutes, and whether a busy time
  padded it (`rush`).
- **Client:** a Drive step, "Drive to Mukilteo, about 50 min (busy
  time)", to the nearest 5 minutes, and the drives counted in the
  summary; fares are the ferries'. The map lights both terminals of a
  drive, no road drawn.
- **Tests:** planner unit tests with a hand-built drive, the padding by
  time band, the offline harness serving the same table, and `dev:smoke`
  planning a trip that needs a drive at every size and map mode.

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
- **Queries:** depart after a time, and since 2026-12-10 arrive by one
  too (phase 6).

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
  day's start), `arrive_by` (when to be at `to`, as `back_by` is given:
  every way there lands by then, and the last few to leave are offered,
  last first;
  a round trip's `back_by` comes after it), `mode=car`, the party as for `/fares`, and for a round trip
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
- **Snapshots** (2026-12-10, `crates/server/src/snapshot.rs`, table
  `state_snapshots`): the schedules, the days ahead, the fares, the
  history summary and the advice leads are each saved as they're loaded
  (the days ahead once the look-ahead is through), and all read back at
  start, before anything is served (days gone by dropped), so a restart or
  deploy doesn't leave plans without them; the loaders then refresh as
  ever. Until the fares, history and leads are all here (on a first start,
  with nothing saved), `/plan` answers 503 "still loading" and the page
  asks again every 3 seconds. A card shows a muted "—" for a fare not
  known.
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
- **Where:** From and To (swap button between them) and up to 4 stops,
  each with a stay at least (pass through, 30 min to 24 h) and a remove
  button. Each terminal is typed, with suggestions by the finder's fuzzy
  match ("kngs" finds Kingston; every terminal with nothing typed): arrow
  keys and Enter or a click pick one, Escape or leaving mid-word puts back
  the one chosen, and a name typed in full is taken
  (`src/web/terminal_fields.rs`). A terminal clicked on the map fills From,
  or To once From is set. The trip's title follows ("Fauntleroy →
  Southworth → Vashon Island").
- **Choices:** the day (bounded by today and the last published) beside
  coming back (one way, straight back by the first way, after a stay, or
  back by a time; straight back since 2026-12-10, `stay_min=0`); then, side by side with "or" between, one or the other of
  "Arrive at the start terminal" (now by default) and "Arrive at the
  destination terminal" (setting one clears the other), with a ⇄ button
  between that moves the time to the other end. Each time (and "Back at
  the start by") is typed, forgivingly ("9", "930", "9:30p", "2130"; a
  bare 12 is noon; `trip::read_time`), beside an AM/PM split-flap that
  flips when pressed (folding as a departures board's does; instant with
  reduced motion). Coming back is
  one way, after a stay of at least N hours, or back by a time (straight
  home, not back through the stops); its hours or time go on the row
  after. "Who's going" is folded into a line (vehicle,
  senior driver, passengers), open once it's other than a car and driver.
  They're kept across trips and modes.
- **The address** follows the trip: pressing Plan, or choosing a way,
  puts its link in the address bar (replacing the page's entry, no
  reload). Once the map's been moved and the trip folded away, the "Plan
  a trip" heading brings it back.
- **Copy link** (beside Plan; `src/web/sharing.rs`): copies a link to the
  choices so far, or once planned to the plan with its way to go chosen,
  and puts it in the address bar too (for where the clipboard isn't
  allowed): `#trip?` and `/plan`'s query (`TripForm::query`), with
  `&plan=1` for a plan, and `&way=N` once a way is chosen by hand
  (since 2026-12-11; without it, the way chosen at first is chosen
  again, so a link reopened after a change, such as unchecking Prefer
  ferries, picks afresh). A page opened with one plans it again,
  naming the trip once the terminals load; a day gone by then gets the
  server's "Trips are planned from today" instead.
- **Plan button:** nothing is planned until it's pressed (it's greyed out
  until From and To are chosen). Changing a choice afterwards clears the
  ways to go, and the map's lit way, until Plan is pressed again, so
  they're never for other choices than those shown. Before any plan, the
  day field starts at today's trip day, worked out in the browser. Pressed
  again after a failed fetch, Plan asks again at once. A plan the server
  is still loading schedules for says so and is asked for again every 3
  seconds; another refusal shows the server's reason ("WSF hasn't
  published schedules for … yet").
- **Cards** (redone 2026-12-10, less text): when it sets out and, large,
  when it arrives at the destination; a round trip's three times left to
  right, labeled "In line" (or "Leave" from SeaTac), "Arrive" and "Back",
  the arrival largest, then the first, then the return; the duration
  (setting out to arriving) over the fare, and under it "Cheapest" on
  the way that costs least of all those shown, cards and other ways
  (since 2026-12-11, was "Cheaper" against the cards; ties share it, none
  where all cost the same, an unknown fare never least; by road its toll
  or nothing), the card tinted and the fare in a green chip with
  fireworks round it; where driving takes it, "Cheapest ferry" (outlined)
  on the ferry way that costs least; a row of badges
  ("Tight connection" where a miss is
  likely; and among all the ways shown, "Quickest", "Fewest ferries",
  "Less driving", "Less waiting" and "Surest connection", each to the
  best where not all are alike, times beating another by 10 minutes and
  sharing within 5, `trip::badges`), and a timeline to scale: ferries ink with a boat,
  drives ochre with a car, waits pale with a clock (each icon dropped
  from a slice too narrow for it), a stay a marked notch. Only the chosen card shows its
  steps, which end at "At Vashon Island 9:40 AM"; a round trip's are
  split by a highlighted "3 h at Vashon Island · coming back" band. Drives
  are one line, and only a likely miss, and the next boat then, are said
  of a change.
- **Ways to go:** the first two as cards, the rest under "Show N more"
  (open while one of them is chosen). Then **Other ways** (2026-12-10),
  from `/plan`'s `alternates`: for one-way trips without stops, up to 3
  ways by other ferries than the cards', which unlike them may also drive
  from the start terminal to another or from the last landing to the end
  (Bremerton to Seattle: by Bainbridge, or by Southworth and Fauntleroy).
  Each is the first to arrive by its ferries (with an arrive-by, the last
  to set out), within 90 minutes of the best way of all (setting out
  being when to be in line, or to leave for a first drive), and none
  another way outdoes (setting out as late, arriving as soon, for no
  more, by no more ferries, with no more driving: so not Bremerton to SeaTac by Point
  Defiance, Vashon and Southworth, nor by Bainbridge for the same fare
  when the Bremerton boat gets there sooner). With an
  arrive-by, the nearest late too: by each set of ferries (the cards'
  too, a later boat) the first to arrive after the time, at most 90
  minutes late, and only if it sets out at least 10 minutes later than
  any way on time (else it's no help); the nearest
  one after those on time, or with none on time, up to 3 under "Other
  ways, arriving late". Each has a Late badge (its title says by how
  much), its arrival in warning tape. Inversely, with `after` asked (not
  today's now or the day's start) and no arrive-by, those that set out
  early: by each set of ferries (the cards' too) the last to set out
  before the time, at most 90 minutes before (and not before now), and
  only if it arrives at least 10 minutes sooner than any way on time, likewise one
  after those on time or up to 3 under "Other ways, leaving early", each
  with a Leave early badge and its setting out in a blue chip. Each is headed "By
  Bainbridge Island". Last, **By road** (2026-12-11), where the drive
  table joins the two ends (within 300 minutes free-flow, so not from the
  islands): driving all the way, padded for traffic but
  with no boat to get off, arriving by the arrive-by time, or setting
  out at the time asked (or now; else as the first card does, to
  compare). In `/plan` it's a trip with no legs, its `start_drive` end
  to end; its card says "No ferry" for the fare, or its toll, and it
  may be the cheapest (see the cards' badges). Other ways it outdoes aren't offered: taking no longer
  (it can set out whenever they do), for no more, and with no more time
  at the wheel (Anacortes to Seattle by Southworth). A **Prefer ferries
  over driving** checkbox (on by default; the app's alone, kept in a
  shared link as `ferries_first=false`, not asked of the server) lists
  the ways as the server gives them; unchecked, driving all the way moves
  to the front of the cards ("By road"), so chosen at first, where it does
  best of the ways on time, not those leaving early or arriving late
  (arriving soonest, or by an arrive-by, setting out last;
  `trip::arranged`, read by the cards and the map alike). Choosing one lights it
  on the map, and a shared link keeps it (its index follows the
  cards').
- **Ways to go** as cards: times (with the day where it's not the one
  asked), ferries, time between boats, fare for the party, the chance of a
  missed connection in words (marked where it matters), then "Be at X by",
  each ferry with its boat, reservations and footnotes, each drive between
  terminals (phase 2), each change with
  its spare time, record and the next boat if missed, each stop's time
  there and "Back in line at X by"; a round trip adds the stay and the way
  back.
- **Map:** the chosen way's legs and terminals lit, everything else faded;
  the map flies to them once the plan arrives, and on choosing another.
- **Phones:** all of it in the bottom sheet, as other details are.
- `dev:smoke` checks the route button, From and To naming the trip,
  nothing planned before Plan, ways to go for tomorrow, choosing another, a stop with a stay, a round trip,
  and back to searching, at every size and map mode.

### 8. To and from SeaTac

Done 2026-12-10. A switch on the From row and on the To row (Terminal or
SeaTac) starts or ends the trip at SeaTac Airport instead of a terminal,
one end or the other, never both (switching one end to SeaTac switches
the other back); everything else (stops, times, coming back, who's going)
is planned as for terminals. Swap flips the airport to the other end.

- **Place:** SeaTac is `ferry_model::api::SEATAC` (1000, clear of WSF's
  terminal ids), a trip's `from` or `to` (`/plan?to=1000`), never both
  nor a stop. The drive table
  (phase 2) has the drives between it and each terminal within 300 minutes
  (to its departures drive), padded as other drives are.
- **Search:** the last boat may land at any terminal with a drive to the
  airport, then that drive; arrival (and `arrive_by`) is at the airport.
  From it, or on the way back from it, a trip starts with a drive to the
  first terminal, padded for when it sets out; "Leave the airport" is the
  earliest to set out, and a card's times start then. The way back goes
  home to the starting terminal, or to the airport. No drives
  to the airport between boats, and no trip that's only a drive.
- **Stay at the airport:** straight back (a drop-off) or 1 to 12 hours, by the
  user's choice (seeing someone off, or meeting them); "back by" as for
  terminals.
- **Cards:** "Drive to SeaTac Airport, about 25 min, there by 10:05 AM" at
  the end; coming back, "Leave SeaTac Airport by…" and the drive to the
  terminal first. The summary counts these drives too.
- **Form:** an end at SeaTac is a fixed box, a map click fills only the
  other, the end time reads "Arrive at the airport", and the
  stay's hours run 1 to 12 (a longer stay is cut to 12). Switching back
  keeps the terminal chosen before.
- **Map:** an airplane icon on a disc marks SeaTac (`src/web/airport.rs`,
  `#airport`), an HTML overlay placed each frame like the notice dots, so
  it shows over the GPU and the flat map alike. It's sized like the
  terminal anchors, named as they are ("SeaTac Airport", placed clear of
  other names), fades with them, is lit on a trip there, and is included,
  with room for its name, when the map flies to such a trip. The map key
  lists it.
- `dev:smoke` plans Vashon Island to SeaTac (Fauntleroy's boat, then the
  drive) and a drop-off there, and checks the icon is shown and lit, at
  every size and map mode.

### Testing

- Unit tests for search, transfer rule, risk and round-trip pairing on
  hand-built timetables.
- Extend the offline harness (`tools/dev/offline/fake_wsf.py`) with
  far-ahead schedules and fares.
- API tests first, then one browser pass per phase.

## Order

0, 1, 3, 4, 5, 6, 7, then 2 (cancelled, then brought back), then 8; all
done. Phases 1 and 3 gather the schedules and
fares that phase 4's search needs.

## Drive-time service

Status: spike done 2026-12-09. First decision: option 2 below,
OpenRouteService free-flow times stored once per link, times our own peak
factors. Then cancelled the same day: every service below needs an API key.
Superseded 2026-12-10 by routing ourselves with OSRM (phase 2).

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
