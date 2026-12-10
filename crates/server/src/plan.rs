//! The trip planner's search (docs/trip-planner.md, phase 4): ways from one
//! terminal to another on a day's published sailings, changing boats only
//! at a terminal both sailings use. Pure: the caller gathers the sailings,
//! the arrive-by lead at each terminal, how late sailings have run and the
//! fares (phase 6 does, for `/plan`).
//!
//! A car stays aboard through a boat's stops, so a ride from one terminal
//! to any later stop of the same sailing is one ferry. Changing boats, it
//! drives off and joins the next sailing's line: a sailing can be caught
//! when the car is there by its departure less the arrive-by lead.
//!
//! The first sailing is one the car can be in line for from the time asked
//! (when it can be at the first terminal), by the same rule.
//!
//! The search tries, from each such first sailing, the
//! first few sailings catchable onward at each change (per route and next
//! stop): on a network this size that covers every sensible trip without
//! the bookkeeping of a RAPTOR. The options are the trips no other beats on
//! leaving later, arriving sooner, taking fewer ferries and having less
//! chance of a missed connection, the first few by departure.

use std::collections::HashMap;

pub use ferry_model::api::Mode;
use ferry_model::api::{
    Loading, PlanConnection as Connection, PlanLeg as Leg, PlanTrip, ScheduleDay,
};

use crate::advice::takes_reservations;

/// The most options offered, and ferries in one.
pub const MAX_OPTIONS: usize = 5;
pub const MAX_FERRIES: usize = 4;
/// The longest wait between boats worth offering.
const MAX_WAIT_MS: i64 = 4 * 3_600_000;
/// Sailings tried onward from a change, per route and next stop: the
/// first catchable, and the one after (more slack, the same arrival).
const ONWARD_TRIES: usize = 2;
/// Fewer past sailings than this to judge a connection by is flagged.
pub const FEW_OBSERVATIONS: u32 = 10;
const MINUTE_MS: i64 = 60_000;

/// A published sailing, as the planner sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct Ride {
    pub route: String,
    pub from: u32,
    pub departs_ms: i64,
    /// In the order the boat reaches them.
    pub stops: Vec<RideStop>,
    pub vessel: String,
    pub loading: Loading,
    /// The schedule's footnotes for it.
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RideStop {
    pub terminal: u32,
    pub arrives_ms: i64,
    /// WSF published no arrival time: it's from the usual crossing time.
    pub estimated: bool,
}

/// Every sailing in `days` (each route's id and one of its trip days).
/// An arrival time WSF leaves out is estimated from `crossing_min`, the
/// usual minutes between two terminals (either way, keyed by the lower id
/// first); a stop with neither is left out.
pub fn rides(days: &[(&str, &ScheduleDay)], crossing_min: &HashMap<(u32, u32), f64>) -> Vec<Ride> {
    let mut rides = Vec::new();
    for (route, day) in days {
        for terminal in &day.terminals {
            for d in &terminal.departures {
                let stops: Vec<RideStop> = (d.stops.iter())
                    .filter_map(|s| {
                        let pair = (
                            terminal.terminal.min(s.terminal),
                            terminal.terminal.max(s.terminal),
                        );
                        let (arrives_ms, estimated) = match s.arrives_ms {
                            Some(ms) => (ms, false),
                            None => {
                                let min = crossing_min.get(&pair)?;
                                (d.departs_ms + (min * MINUTE_MS as f64).round() as i64, true)
                            }
                        };
                        Some(RideStop {
                            terminal: s.terminal,
                            arrives_ms,
                            estimated,
                        })
                    })
                    .collect();
                if stops.is_empty() {
                    continue;
                }
                rides.push(Ride {
                    route: route.to_string(),
                    from: terminal.terminal,
                    departs_ms: d.departs_ms,
                    stops,
                    vessel: d.vessel.clone(),
                    loading: d.loading,
                    notes: (d.notes.iter())
                        .filter_map(|&i| terminal.notes.get(usize::from(i)).cloned())
                        .collect(),
                });
            }
        }
    }
    rides.sort_by_key(|r| r.departs_ms);
    rides
}

/// How sailings like one have run: how late each left (minutes, early if
/// negative), and how many didn't go.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Lateness {
    pub late_min: Vec<i32>,
    pub cancelled: u32,
}

impl Lateness {
    pub fn observations(&self) -> u32 {
        self.late_min.len() as u32 + self.cancelled
    }

    /// The chance a boat like these comes in more than `slack_min` late
    /// (taking it to arrive as late as it left) or doesn't go; None with
    /// nothing to go on.
    fn miss_chance(&self, slack_min: f64) -> Option<f64> {
        let late = (self.late_min.iter())
            .filter(|&&m| f64::from(m) > slack_min)
            .count();
        let seen = self.observations();
        (seen > 0).then(|| (late as f64 + f64::from(self.cancelled)) / f64::from(seen))
    }
}

/// What the search works from.
pub struct Inputs<'a> {
    /// The sailings, from `rides`.
    pub rides: &'a [Ride],
    /// How early (min) to be at a terminal for a sailing leaving then.
    pub lead_min: &'a dyn Fn(u32, i64) -> u32,
    /// How sailings like a ride have run.
    pub lateness: &'a dyn Fn(&Ride) -> Lateness,
    /// What the party pays from one terminal to another, sailing then.
    pub fare_cents: &'a dyn Fn(u32, u32, i64) -> Option<u32>,
}

/// Ways from `from` to `to` for a car at `from` from `ready_ms` on.
#[derive(Clone, Debug, PartialEq)]
pub struct Query {
    pub from: u32,
    pub to: u32,
    pub ready_ms: i64,
    pub mode: Mode,
    /// Terminals to pass on the way, in order: aboard or changing boats
    /// there.
    pub through: Vec<u32>,
}

/// One way to go.
#[derive(Clone, Debug, PartialEq)]
pub struct Trip {
    /// When to be at the first terminal.
    pub arrive_by_ms: i64,
    pub legs: Vec<Leg>,
    /// Each change of boat, after the leg of the same index.
    pub connections: Vec<Connection>,
    /// The chance of missing any connection; None where one has no record
    /// to go on.
    pub miss_chance: Option<f64>,
    /// None where a leg's fare isn't known.
    pub fare_cents: Option<u32>,
}

impl Trip {
    pub fn departs_ms(&self) -> i64 {
        self.legs[0].departs_ms
    }

    pub fn arrives_ms(&self) -> i64 {
        self.legs[self.legs.len() - 1].arrives_ms
    }

    /// Time ashore between boats.
    pub fn wait_ms(&self) -> i64 {
        (self.legs.windows(2))
            .map(|w| w[1].departs_ms - w[0].arrives_ms)
            .sum()
    }
    /// As served.
    pub fn to_api(&self) -> PlanTrip {
        PlanTrip {
            arrive_by_ms: self.arrive_by_ms,
            departs_ms: self.departs_ms(),
            arrives_ms: self.arrives_ms(),
            wait_ms: self.wait_ms(),
            miss_chance: self.miss_chance,
            fare_cents: self.fare_cents,
            legs: self.legs.clone(),
            connections: self.connections.clone(),
        }
    }
}

/// A ride taken, to its stop at index `alight`.
type Taken<'a> = (&'a Ride, usize);

/// The sailings a car can take, by the terminal they leave from, in time
/// order.
struct Network<'a> {
    from: HashMap<u32, Vec<&'a Ride>>,
}

impl<'a> Network<'a> {
    fn new(rides: &'a [Ride], mode: Mode) -> Self {
        let mut from: HashMap<u32, Vec<&Ride>> = HashMap::new();
        for ride in rides {
            let takes = match mode {
                Mode::Car => ride.loading != Loading::Passengers,
            };
            if takes {
                from.entry(ride.from).or_default().push(ride);
            }
        }
        for rides in from.values_mut() {
            rides.sort_by_key(|r| r.departs_ms);
        }
        Self { from }
    }

    fn leaving(&self, terminal: u32) -> &[&'a Ride] {
        self.from.get(&terminal).map_or(&[], Vec::as_slice)
    }

    /// The sailings worth trying from `terminal` for a car there at
    /// `ready_ms`: per route and next stop, the first `ONWARD_TRIES` it can
    /// get in line for.
    fn onward(
        &self,
        terminal: u32,
        ready_ms: i64,
        lead_min: &dyn Fn(u32, i64) -> u32,
    ) -> Vec<&'a Ride> {
        let mut tried: HashMap<(&str, u32), usize> = HashMap::new();
        let mut out = Vec::new();
        for &ride in self.leaving(terminal) {
            if ride.departs_ms - ready_ms > MAX_WAIT_MS {
                break;
            }
            let lead_ms = i64::from(lead_min(terminal, ride.departs_ms)) * MINUTE_MS;
            if ride.departs_ms - lead_ms < ready_ms {
                continue;
            }
            let n = tried
                .entry((&ride.route, ride.stops[0].terminal))
                .or_default();
            if *n < ONWARD_TRIES {
                *n += 1;
                out.push(ride);
            }
        }
        out
    }

    /// The next sailing after `ride` on its route from the same terminal to
    /// the same next stop.
    fn next_after(&self, ride: &Ride) -> Option<i64> {
        (self.leaving(ride.from).iter())
            .find(|r| {
                r.departs_ms > ride.departs_ms
                    && r.route == ride.route
                    && r.stops[0].terminal == ride.stops[0].terminal
            })
            .map(|r| r.departs_ms)
    }
}

/// The ways to go (see the top of this file), first leaving first.
pub fn plan(inputs: &Inputs, query: &Query) -> Vec<Trip> {
    let mut best = options(inputs, query);
    best.truncate(MAX_OPTIONS);
    best
}

/// Every way to go no other beats, first leaving first.
fn options(inputs: &Inputs, query: &Query) -> Vec<Trip> {
    let network = Network::new(inputs.rides, query.mode);
    let mut found: Vec<Vec<Taken>> = Vec::new();
    let mut path: Vec<Taken> = Vec::new();
    let mut visited = vec![query.from];
    for &ride in network.leaving(query.from) {
        let lead_ms = i64::from((inputs.lead_min)(query.from, ride.departs_ms)) * MINUTE_MS;
        if ride.departs_ms - lead_ms >= query.ready_ms {
            walk(
                &network,
                inputs,
                query.to,
                ride,
                &mut path,
                &mut visited,
                &mut found,
            );
        }
    }
    found.retain(|p| passes(p, &query.through));
    let trips: Vec<Trip> = found.iter().map(|p| trip(&network, inputs, p)).collect();
    let mut best: Vec<Trip> = Vec::new();
    for (i, t) in trips.iter().enumerate() {
        let beaten = (trips.iter().enumerate())
            .any(|(j, other)| j != i && beats(other, t) && (!beats(t, other) || j < i));
        if !beaten {
            best.push(t.clone());
        }
    }
    best.sort_by_key(|t| (t.departs_ms(), t.arrives_ms(), t.legs.len()));
    best
}

/// Whether `path` reaches each of `through` in turn: where a boat is
/// boarded, and every stop it makes up to where the car drives off.
fn passes(path: &[Taken], through: &[u32]) -> bool {
    let mut left = through.iter().peekable();
    for &(ride, alight) in path {
        let reached =
            std::iter::once(ride.from).chain(ride.stops[..=alight].iter().map(|s| s.terminal));
        for terminal in reached {
            if left.peek() == Some(&&terminal) {
                left.next();
            }
        }
    }
    left.peek().is_none()
}

/// Follows `ride` to each of its stops not yet passed: a trip where it's
/// `to`, and on from the others while ferries are left.
fn walk<'a>(
    network: &Network<'a>,
    inputs: &Inputs,
    to: u32,
    ride: &'a Ride,
    path: &mut Vec<Taken<'a>>,
    visited: &mut Vec<u32>,
    found: &mut Vec<Vec<Taken<'a>>>,
) {
    let depth = visited.len();
    for (i, stop) in ride.stops.iter().enumerate() {
        if visited.contains(&stop.terminal) {
            break;
        }
        visited.push(stop.terminal);
        path.push((ride, i));
        if stop.terminal == to {
            found.push(path.clone());
        } else if path.len() < MAX_FERRIES {
            for next in network.onward(stop.terminal, stop.arrives_ms, inputs.lead_min) {
                walk(network, inputs, to, next, path, visited, found);
            }
        }
        path.pop();
    }
    visited.truncate(depth);
}

/// The trip a path of rides makes.
fn trip(network: &Network, inputs: &Inputs, path: &[Taken]) -> Trip {
    let legs: Vec<Leg> = (path.iter())
        .map(|&(ride, alight)| {
            let stop = &ride.stops[alight];
            Leg {
                route: ride.route.clone(),
                from: ride.from,
                to: stop.terminal,
                departs_ms: ride.departs_ms,
                arrives_ms: stop.arrives_ms,
                arrival_estimated: stop.estimated,
                vessel: ride.vessel.clone(),
                reservations: takes_reservations(ride.from),
                notes: ride.notes.clone(),
                fare_cents: (inputs.fare_cents)(ride.from, stop.terminal, ride.departs_ms),
            }
        })
        .collect();
    let connections: Vec<Connection> = (path.windows(2))
        .map(|w| {
            let ((incoming, alight), (next, _)) = (w[0], w[1]);
            let arrives_ms = incoming.stops[alight].arrives_ms;
            let lead_ms = i64::from((inputs.lead_min)(next.from, next.departs_ms)) * MINUTE_MS;
            let arrive_by_ms = next.departs_ms - lead_ms;
            let slack_min = (arrive_by_ms - arrives_ms) / MINUTE_MS;
            let lateness = (inputs.lateness)(incoming);
            Connection {
                terminal: next.from,
                arrive_by_ms,
                slack_min,
                miss_chance: lateness.miss_chance(slack_min as f64),
                observations: lateness.observations(),
                few_observations: lateness.observations() < FEW_OBSERVATIONS,
                next_departs_ms: network.next_after(next),
            }
        })
        .collect();
    let miss_chance = (connections.iter())
        .map(|c| c.miss_chance.map(|p| 1.0 - p))
        .product::<Option<f64>>()
        .map(|made| 1.0 - made);
    let first = path[0].0;
    Trip {
        arrive_by_ms: first.departs_ms
            - i64::from((inputs.lead_min)(first.from, first.departs_ms)) * MINUTE_MS,
        fare_cents: legs.iter().map(|l| l.fare_cents).sum(),
        legs,
        connections,
        miss_chance,
    }
}

/// Whether `a` is at least as good as `b` on every count: leaving later,
/// arriving sooner, fewer ferries, less chance of a miss (an unknown
/// chance counts as the worst).
fn beats(a: &Trip, b: &Trip) -> bool {
    let risk = |t: &Trip| t.miss_chance.unwrap_or(f64::INFINITY);
    a.departs_ms() >= b.departs_ms()
        && a.arrives_ms() <= b.arrives_ms()
        && a.legs.len() <= b.legs.len()
        && risk(a) <= risk(b)
}

/// How long to stay at the far end of a round trip: at least so many
/// minutes, or as long as there is to be back by then.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Stay {
    AtLeastMin(u32),
    BackByMs(i64),
}

/// A terminal to call at on the way, and how long to stay (minutes); 0
/// to pass through it, aboard or changing boats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Visit {
    pub terminal: u32,
    pub stay_min: u32,
}

/// A way to go by way of the stops asked for, and maybe back.
#[derive(Clone, Debug, PartialEq)]
pub struct Journey {
    /// The way there: a trip to each stop stayed at in turn, then to the
    /// end.
    pub there: Vec<Trip>,
    /// The time at each stop stayed at, from driving off to being in line
    /// to go on.
    pub stop_stays_ms: Vec<i64>,
    /// The way back, with a stay at the end.
    pub back: Option<Trip>,
    pub stay_ms: Option<i64>,
    /// The chance of missing any connection on the way.
    pub miss_chance: Option<f64>,
    /// Every leg's fare: WSF's round-trip fare is the two one-way fares.
    pub fare_cents: Option<u32>,
}

/// Ways from `query.from` to `query.to` by way of `stops`, and with `back`,
/// home again (straight, not through the stops): one for each way to the
/// first stop stayed at (or the end) that `plan` offers and that goes on
/// all the way. From a stop, it goes on once the stay is up, by the way
/// that arrives first. Coming back, it's the first way after staying at
/// least so long, or the last way back by the time given. A stay lasts
/// until the car must be in line to go on. `inputs` has the sailings of
/// every day the journey may span.
pub fn journeys(
    inputs: &Inputs,
    query: &Query,
    stops: &[Visit],
    back: Option<Stay>,
) -> Vec<Journey> {
    // Each part of the way there: where it ends, what it passes on the
    // way, and the stay there.
    let mut parts: Vec<(u32, Vec<u32>, u32)> = Vec::new();
    let mut through = Vec::new();
    for stop in stops {
        if stop.stay_min == 0 {
            through.push(stop.terminal);
        } else {
            parts.push((stop.terminal, std::mem::take(&mut through), stop.stay_min));
        }
    }
    parts.push((query.to, through, 0));
    let part_query = |i: usize, ready_ms: i64| Query {
        from: if i == 0 { query.from } else { parts[i - 1].0 },
        to: parts[i].0,
        ready_ms,
        mode: query.mode,
        through: parts[i].1.clone(),
    };
    let risk = |t: &Trip| t.miss_chance.unwrap_or(f64::INFINITY);
    (plan(inputs, &part_query(0, query.ready_ms)).into_iter())
        .filter_map(|first| {
            let mut there = vec![first];
            let mut stop_stays_ms = Vec::new();
            for i in 1..parts.len() {
                let arrived_ms = there[i - 1].arrives_ms();
                let ready_ms = arrived_ms + i64::from(parts[i - 1].2) * MINUTE_MS;
                let next = (options(inputs, &part_query(i, ready_ms)).into_iter())
                    .min_by_key(|t| (t.arrives_ms(), t.legs.len(), t.departs_ms()))?;
                stop_stays_ms.push(next.arrive_by_ms - arrived_ms);
                there.push(next);
            }
            let ashore_ms = there[there.len() - 1].arrives_ms();
            let back = match back {
                None => None,
                Some(stay) => {
                    let back_query = Query {
                        from: query.to,
                        to: query.from,
                        ready_ms: ashore_ms,
                        mode: query.mode,
                        through: Vec::new(),
                    };
                    let mut backs = options(inputs, &back_query).into_iter();
                    Some(match stay {
                        Stay::AtLeastMin(min) => {
                            let until_ms = ashore_ms + i64::from(min) * MINUTE_MS;
                            backs.find(|b| b.arrive_by_ms >= until_ms)
                        }
                        Stay::BackByMs(by_ms) => (backs.filter(|b| b.arrives_ms() <= by_ms))
                            .max_by(|a, b| {
                                (a.arrive_by_ms.cmp(&b.arrive_by_ms))
                                    .then_with(|| risk(b).total_cmp(&risk(a)))
                            }),
                    }?)
                }
            };
            let all = || there.iter().chain(&back);
            let miss_chance = (all())
                .map(|t| t.miss_chance.map(|p| 1.0 - p))
                .product::<Option<f64>>()
                .map(|made| 1.0 - made);
            Some(Journey {
                stay_ms: back.as_ref().map(|b| b.arrive_by_ms - ashore_ms),
                fare_cents: all().map(|t| t.fare_cents).sum(),
                miss_chance,
                stop_stays_ms,
                there,
                back,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferry_model::api::{Departure, Stop, TerminalDepartures};

    /// Minutes into the day, as ms.
    fn at(clock: &str) -> i64 {
        let (h, m) = clock.split_once(':').unwrap();
        (h.parse::<i64>().unwrap() * 60 + m.parse::<i64>().unwrap()) * MINUTE_MS
    }

    fn ride(route: &str, from: u32, departs: &str, stops: &[(u32, &str)]) -> Ride {
        Ride {
            route: route.into(),
            from,
            departs_ms: at(departs),
            stops: (stops.iter())
                .map(|&(terminal, arrives)| RideStop {
                    terminal,
                    arrives_ms: at(arrives),
                    estimated: false,
                })
                .collect(),
            vessel: "Kitsap".into(),
            loading: Loading::Both,
            notes: Vec::new(),
        }
    }

    /// Plans with a 20-minute lead everywhere, no record of lateness
    /// unless `late` gives one by departure, and a $10 fare per leg.
    fn plan_with(
        rides: &[Ride],
        from: u32,
        to: u32,
        after: &str,
        late: &HashMap<i64, Lateness>,
    ) -> Vec<Trip> {
        let lateness = |r: &Ride| late.get(&r.departs_ms).cloned().unwrap_or_default();
        let inputs = Inputs {
            rides,
            lead_min: &|_, _| 20,
            lateness: &lateness,
            fare_cents: &|_, _, _| Some(1000),
        };
        let query = Query {
            from,
            to,
            ready_ms: at(after),
            mode: Mode::Car,
            through: Vec::new(),
        };
        plan(&inputs, &query)
    }

    /// Each trip's legs as (from, departs, to) and its arrival.
    fn shape(trips: &[Trip]) -> Vec<String> {
        let clock = |ms: i64| format!("{}:{:02}", ms / 3_600_000, ms / MINUTE_MS % 60);
        (trips.iter())
            .map(|t| {
                let legs: Vec<String> = (t.legs.iter())
                    .map(|l| format!("{} {}>{}", l.from, clock(l.departs_ms), l.to))
                    .collect();
                format!("{} ={}", legs.join(" "), clock(t.arrives_ms()))
            })
            .collect()
    }

    #[test]
    fn offers_the_next_sailings_in_order() {
        let rides: Vec<Ride> = (8..16)
            .map(|h| ride("a", 1, &format!("{h}:00"), &[(2, &format!("{h}:30"))]))
            .collect();
        let trips = plan_with(&rides, 1, 2, "9:30", &HashMap::new());
        assert_eq!(
            shape(&trips),
            [
                "1 10:00>2 =10:30",
                "1 11:00>2 =11:30",
                "1 12:00>2 =12:30",
                "1 13:00>2 =13:30",
                "1 14:00>2 =14:30"
            ]
        );
        let first = &trips[0];
        assert_eq!(first.arrive_by_ms, at("9:40"));
        assert_eq!(
            (first.miss_chance, first.fare_cents),
            (Some(0.0), Some(1000))
        );
        // There at 9:45: too late to be in line for the 10:00.
        let late = plan_with(&rides, 1, 2, "9:45", &HashMap::new());
        assert_eq!(late[0].departs_ms(), at("11:00"));
    }

    #[test]
    fn changes_boats_with_time_to_get_in_line() {
        let rides = [
            ride("a", 1, "9:00", &[(2, "9:30")]),
            // Too soon: in line by 9:25.
            ride("b", 2, "9:45", &[(3, "10:15")]),
            ride("b", 2, "10:00", &[(3, "10:30")]),
            ride("b", 2, "11:00", &[(3, "11:30")]),
            // Back where it came from: no use.
            ride("a", 2, "9:50", &[(1, "10:20")]),
        ];
        let trips = plan_with(&rides, 1, 3, "8:00", &HashMap::new());
        assert_eq!(shape(&trips), ["1 9:00>2 2 10:00>3 =10:30"]);
        let change = &trips[0].connections[0];
        assert_eq!((change.terminal, change.slack_min), (2, 10));
        assert_eq!(change.arrive_by_ms, at("9:40"));
        assert_eq!(change.next_departs_ms, Some(at("11:00")));
        assert_eq!(trips[0].wait_ms(), 30 * MINUTE_MS);
        assert_eq!(trips[0].fare_cents, Some(2000));
        // No record of how boat a runs: the chance of a miss isn't known.
        assert_eq!((change.miss_chance, change.observations), (None, 0));
        assert_eq!(trips[0].miss_chance, None);
    }

    #[test]
    fn stays_aboard_through_a_stop() {
        let rides = [
            ride("a", 1, "9:00", &[(2, "9:30"), (3, "10:00")]),
            ride("b", 2, "9:55", &[(3, "10:20")]),
        ];
        let trips = plan_with(&rides, 1, 3, "8:00", &HashMap::new());
        assert_eq!(shape(&trips), ["1 9:00>3 =10:00"]);
        assert!(trips[0].connections.is_empty());
    }

    #[test]
    fn takes_no_sailing_that_loads_passengers_only() {
        let mut walk_on = ride("a", 1, "9:00", &[(2, "9:30")]);
        walk_on.loading = Loading::Passengers;
        let rides = [walk_on, ride("a", 1, "10:00", &[(2, "10:30")])];
        let trips = plan_with(&rides, 1, 2, "8:00", &HashMap::new());
        assert_eq!(shape(&trips), ["1 10:00>2 =10:30"]);
    }

    #[test]
    fn weighs_a_tight_connection_against_leaving_earlier_or_later() {
        let rides = [
            ride("a", 1, "8:00", &[(2, "8:30")]),
            ride("a", 1, "9:00", &[(2, "9:30")]),
            ride("b", 2, "10:00", &[(3, "10:30")]),
            ride("b", 2, "11:00", &[(3, "11:30")]),
        ];
        // Boat a at 9:00 has run up to half an hour late: 10 minutes'
        // slack misses 2 times in 5, and one didn't go.
        let tight = Lateness {
            late_min: vec![0, 0, 5, 15, 30],
            cancelled: 1,
        };
        let late = HashMap::from([
            (at("9:00"), tight),
            (
                at("8:00"),
                Lateness {
                    late_min: vec![0; 12],
                    cancelled: 0,
                },
            ),
        ]);
        let trips = plan_with(&rides, 1, 3, "7:00", &late);
        assert_eq!(
            shape(&trips),
            [
                "1 8:00>2 2 10:00>3 =10:30",
                "1 9:00>2 2 10:00>3 =10:30",
                "1 9:00>2 2 11:00>3 =11:30"
            ]
        );
        let chance = |t: &Trip| t.miss_chance.map(|p| (p * 100.0).round());
        assert_eq!(chance(&trips[0]), Some(0.0));
        assert_eq!(chance(&trips[1]), Some(50.0));
        assert_eq!(trips[1].connections[0].observations, 6);
        assert_eq!(chance(&trips[2]), Some(17.0));
        // Leaving at 8:00 for the 11:00 is beaten every way.
        assert!(
            !shape(&trips)
                .iter()
                .any(|s| s.starts_with("1 8:00>2 2 11:00"))
        );
    }

    #[test]
    fn goes_round_no_loops() {
        let rides = [
            ride("a", 1, "9:00", &[(2, "9:30")]),
            ride("a", 2, "10:00", &[(1, "10:30")]),
            ride("b", 1, "11:00", &[(3, "11:30")]),
        ];
        let trips = plan_with(&rides, 1, 3, "8:00", &HashMap::new());
        assert_eq!(shape(&trips), ["1 11:00>3 =11:30"]);
    }

    #[test]
    fn reads_rides_from_schedules_estimating_missing_arrivals() {
        let departure = |departs: &str, stops: Vec<Stop>, loading| Departure {
            departs_ms: at(departs),
            vessel_id: Some(1),
            vessel: "Cathlamet".into(),
            stops,
            loading,
            notes: vec![0],
        };
        let day = ScheduleDay {
            trip_date: "2026-12-10".into(),
            season: "Winter 2026".into(),
            pdf_url: None,
            terminals: vec![TerminalDepartures {
                terminal: 9,
                departures: vec![
                    departure(
                        "9:00",
                        vec![
                            Stop {
                                terminal: 22,
                                arrives_ms: None,
                            },
                            Stop {
                                terminal: 20,
                                arrives_ms: Some(at("9:45")),
                            },
                        ],
                        Loading::Both,
                    ),
                    // No arrival, no usual crossing time: no use.
                    departure(
                        "10:00",
                        vec![Stop {
                            terminal: 7,
                            arrives_ms: None,
                        }],
                        Loading::Both,
                    ),
                ],
                notes: vec!["Via Vashon".into()],
            }],
        };
        let crossing = HashMap::from([((9, 22), 20.0)]);
        let rides = rides(&[("fauntleroy-vashon-southworth", &day)], &crossing);
        assert_eq!(rides.len(), 1);
        let stops: Vec<(u32, i64, bool)> = (rides[0].stops.iter())
            .map(|s| (s.terminal, s.arrives_ms, s.estimated))
            .collect();
        assert_eq!(stops, [(22, at("9:20"), true), (20, at("9:45"), false)]);
        assert_eq!(rides[0].notes, ["Via Vashon"]);
        let trips = plan_with(&rides, 9, 22, "8:00", &HashMap::new());
        assert!(trips[0].legs[0].arrival_estimated);
        assert!(!trips[0].legs[0].reservations);
    }

    /// Boats from 1 to 2 on the hour, each hour of `hours`, and
    /// back at a quarter past, each half an hour.
    fn shuttle(hours: std::ops::RangeInclusive<i64>) -> Vec<Ride> {
        hours
            .flat_map(|h| {
                [
                    ride("a", 1, &format!("{h}:00"), &[(2, &format!("{h}:30"))]),
                    ride("a", 2, &format!("{h}:15"), &[(1, &format!("{h}:45"))]),
                ]
            })
            .collect()
    }

    /// Each round trip as when it leaves, when it comes back, and its stay
    /// (min).
    fn round_with(rides: &[Ride], after: &str, stay: Stay) -> Vec<String> {
        let inputs = Inputs {
            rides,
            lead_min: &|_, _| 20,
            lateness: &|_| Lateness::default(),
            fare_cents: &|_, _, _| Some(1000),
        };
        let query = Query {
            from: 1,
            to: 2,
            ready_ms: at(after),
            mode: Mode::Car,
            through: Vec::new(),
        };
        let clock = |ms: i64| format!("{}:{:02}", ms / 3_600_000, ms / MINUTE_MS % 60);
        let found = journeys(&inputs, &query, &[], Some(stay));
        for r in &found {
            assert_eq!(r.fare_cents, Some(2000));
            assert_eq!(r.miss_chance, Some(0.0));
        }
        (found.iter())
            .map(|r| {
                let back = r.back.as_ref().unwrap();
                let (out, back) = (r.there[0].departs_ms(), back.departs_ms());
                format!(
                    "{} {} {}",
                    clock(out),
                    clock(back),
                    r.stay_ms.unwrap() / MINUTE_MS
                )
            })
            .collect()
    }

    /// Journeys from 1 to 3 by way of `stops`, each as its parts'
    /// departures and its stays (min).
    fn journey_with(rides: &[Ride], stops: &[Visit]) -> Vec<String> {
        let inputs = Inputs {
            rides,
            lead_min: &|_, _| 20,
            lateness: &|_| Lateness::default(),
            fare_cents: &|_, _, _| Some(1000),
        };
        let query = Query {
            from: 1,
            to: 3,
            ready_ms: at("7:40"),
            mode: Mode::Car,
            through: Vec::new(),
        };
        let clock = |ms: i64| format!("{}:{:02}", ms / 3_600_000, ms / MINUTE_MS % 60);
        (journeys(&inputs, &query, stops, None).iter())
            .map(|j| {
                let parts: Vec<String> = j.there.iter().map(|t| clock(t.departs_ms())).collect();
                let stays: Vec<String> = (j.stop_stays_ms.iter())
                    .map(|ms| (ms / MINUTE_MS).to_string())
                    .collect();
                format!("{} stays {}", parts.join(" "), stays.join(" "))
            })
            .collect()
    }

    #[test]
    fn stays_at_a_stop_on_the_way() {
        let rides: Vec<Ride> = (8..=14)
            .flat_map(|h| {
                [
                    ride("a", 1, &format!("{h}:00"), &[(2, &format!("{h}:30"))]),
                    ride("b", 2, &format!("{h}:00"), &[(3, &format!("{h}:30"))]),
                ]
            })
            .collect();
        // In at 8:30, an hour at 2, in line by 9:40 for the 10:00.
        let stay = Visit {
            terminal: 2,
            stay_min: 60,
        };
        let found = journey_with(&rides, &[stay]);
        assert_eq!(found[0], "8:00 10:00 stays 70");
        assert_eq!(found.len(), 5);
    }

    #[test]
    fn passes_through_a_stop_aboard() {
        let rides = [
            ride("a", 1, "8:00", &[(2, "8:30"), (3, "9:00")]),
            ride("b", 1, "8:10", &[(3, "8:40")]),
        ];
        // Straight there is quicker; by way of 2, it's the boat that calls.
        assert_eq!(journey_with(&rides, &[]), ["8:10 stays "]);
        let through = Visit {
            terminal: 2,
            stay_min: 0,
        };
        assert_eq!(journey_with(&rides, &[through]), ["8:00 stays "]);
    }

    #[test]
    fn comes_back_after_staying_at_least_so_long() {
        // In at 8:30, ashore two hours, in line by 10:55 for the 11:15.
        assert_eq!(
            round_with(&shuttle(8..=15), "7:40", Stay::AtLeastMin(120)),
            [
                "8:00 11:15 145",
                "9:00 12:15 145",
                "10:00 13:15 145",
                "11:00 14:15 145",
                "12:00 15:15 145"
            ]
        );
    }

    #[test]
    fn stays_as_long_as_there_is_to_be_back_in_time() {
        assert_eq!(
            round_with(&shuttle(8..=15), "7:40", Stay::BackByMs(at("14:00"))),
            [
                "8:00 13:15 265",
                "9:00 13:15 205",
                "10:00 13:15 145",
                "11:00 13:15 85",
                "12:00 13:15 25"
            ]
        );
        // From 12:00 on there's no boat back by 13:00.
        assert_eq!(
            round_with(&shuttle(8..=15), "10:40", Stay::BackByMs(at("13:00"))),
            ["11:00 12:15 25"]
        );
    }

    #[test]
    fn stays_overnight() {
        // The next day's boats leave 24 hours on.
        let mut rides = shuttle(8..=15);
        rides.extend(shuttle(32..=39));
        let found = round_with(&rides, "7:40", Stay::AtLeastMin(18 * 60));
        assert_eq!(found[0], "8:00 32:15 1405");
    }
}
