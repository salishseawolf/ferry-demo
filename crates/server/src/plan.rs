//! The trip planner's search (docs/trip-planner.md, phase 4): ways from one
//! terminal to another on a day's published sailings, changing boats only
//! at a terminal both sailings use. Pure: the caller gathers the sailings,
//! the arrive-by lead at each terminal, how late sailings have run and the
//! fares (phase 6 does, for `/plan`).
//!
//! A car stays aboard through a boat's stops, so a ride from one terminal
//! to any later stop of the same sailing is one ferry. Changing boats, it
//! drives off and joins the next sailing's line, there or, a drive away
//! (phase 2), at another terminal: a sailing can be caught when the car is
//! there by its departure less the arrive-by lead.
//!
//! The first sailing is one the car can be in line for from the time asked
//! (when it can be at the first terminal), by the same rule.
//!
//! A trip may end at a place that isn't a terminal (SeaTac, phase 8): off
//! the last boat at any terminal with a drive to it, then that drive. And
//! the way back starts there, with a drive to the first terminal.
//!
//! The search tries, from each such first sailing, the
//! first few sailings catchable onward at each change (per route and next
//! stop): on a network this size that covers every sensible trip without
//! the bookkeeping of a RAPTOR. The options are the trips no other beats on
//! leaving later, arriving sooner, taking fewer ferries and drives and
//! having less chance of a missed connection, the first few by departure.

use std::collections::HashMap;

pub use ferry_model::api::Mode;
use ferry_model::api::{
    Loading, PlanConnection as Connection, PlanDrive, PlanLeg as Leg, PlanTrip, ScheduleDay,
    is_place,
};

use crate::advice::takes_reservations;
use crate::drives::Drive;

/// The most options offered, and ferries in one.
pub const MAX_OPTIONS: usize = 5;
pub const MAX_FERRIES: usize = 4;
/// The most drives between boats in one.
pub const MAX_DRIVES: usize = 2;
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
    /// The drives from a terminal (or place) to others (terminals and
    /// places), starting then.
    pub drives: &'a dyn Fn(u32, i64) -> Vec<(u32, Drive)>,
}

/// Ways from `from` to `to` for a car at `from` from `ready_ms` on. Either
/// may be a place (`is_place`) rather than a terminal.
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
    /// From a place to the first terminal, and from the last to a place.
    pub start_drive: Option<PlanDrive>,
    pub end_drive: Option<PlanDrive>,
}

impl Trip {
    pub fn departs_ms(&self) -> i64 {
        self.legs[0].departs_ms
    }

    /// At the end: off the last boat, or at the place driven to then.
    pub fn arrives_ms(&self) -> i64 {
        let off_ms = self.legs[self.legs.len() - 1].arrives_ms;
        off_ms + self.end_drive.as_ref().map_or(0, |d| d.ms)
    }

    /// When to set out: from a place, to drive to the first terminal; or
    /// to be at the first terminal.
    pub fn sets_out_ms(&self) -> i64 {
        self.arrive_by_ms - self.start_drive.as_ref().map_or(0, |d| d.ms)
    }

    /// When it leaves, for comparing: the first boat, or from a place,
    /// setting out.
    fn leaves_ms(&self) -> i64 {
        match self.start_drive {
            Some(_) => self.sets_out_ms(),
            None => self.departs_ms(),
        }
    }

    /// Time at the wheel: to the first terminal, between boats and from
    /// the last.
    pub fn drive_ms(&self) -> i64 {
        (self.connections.iter())
            .filter_map(|c| c.drive.as_ref())
            .chain(&self.start_drive)
            .chain(&self.end_drive)
            .map(|d| d.ms)
            .sum()
    }

    /// The drives between boats.
    pub fn drives(&self) -> usize {
        self.connections
            .iter()
            .filter(|c| c.drive.is_some())
            .count()
    }

    /// Time ashore between boats, driving included.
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
            start_drive: self.start_drive.clone(),
            end_drive: self.end_drive.clone(),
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
    best_of(&all_trips(inputs, query, false))
}

/// The trips no other beats, first leaving first.
fn best_of(trips: &[Trip]) -> Vec<Trip> {
    let mut best: Vec<Trip> = Vec::new();
    for (i, t) in trips.iter().enumerate() {
        let beaten = (trips.iter().enumerate())
            .any(|(j, other)| j != i && beats(other, t) && (!beats(t, other) || j < i));
        if !beaten {
            best.push(t.clone());
        }
    }
    best.sort_by_key(|t| (t.leaves_ms(), t.arrives_ms(), t.legs.len()));
    best
}

/// The most other ways offered (`alternates`, but for one late or early
/// after them), and how much later than the soonest way they may arrive
/// (or with an arrive-by, how much sooner than the last they may set out;
/// late, how late they may arrive; early, how early they may set out).
pub const MAX_ALTERNATES: usize = 3;
pub const ALTERNATE_SLACK_MS: i64 = 90 * MINUTE_MS;
/// How much a way late must let one set out later than any on time, or
/// one early arrive sooner, to be worth offering.
const HELPS_BY_MS: i64 = 10 * MINUTE_MS;

/// Other ways from `query.from` to `query.to` than by the ferries of
/// `taken` (each a way's legs, as from and to): by other ferries, and
/// driving from the start to another terminal, or from the last landing
/// to the end, if that helps (Bremerton to Seattle by Bainbridge). For each
/// other set of ferries, the way that arrives first, or with
/// `arrive_by_ms`, the last to set out that's there by then; the first few
/// to arrive (or the last to set out), within `ALTERNATE_SLACK_MS` of the
/// best way of all. Setting out is when to be in line, or to leave the
/// start for a drive, so a way that drives first isn't measured from its
/// boat against one that isn't. With `arrive_by_ms`, the ways that come
/// nearest, late, too: for each set of ferries (`taken`'s too, a later
/// boat of the same) the first to arrive after it, within
/// `ALTERNATE_SLACK_MS`, and only if it sets out `HELPS_BY_MS` later than
/// any way on time; the nearest after those on time, or the first few,
/// if none is. Without, and with `early_from_ms`, likewise those that set
/// out early, from then: for each set of ferries the last to set out
/// before `query.ready_ms`, and only if it arrives `HELPS_BY_MS` sooner
/// than any way on time. Only ways `worth` it are tried (driving all the
/// way doesn't outdo them, say).
pub fn alternates(
    inputs: &Inputs,
    query: &Query,
    taken: &[Vec<(u32, u32)>],
    arrive_by_ms: Option<i64>,
    early_from_ms: Option<i64>,
    worth: &dyn Fn(&Trip) -> bool,
) -> Vec<Trip> {
    let Some(by) = arrive_by_ms else {
        let from_ms = early_from_ms.map_or(query.ready_ms, |ms| ms.min(query.ready_ms));
        let early_query = Query {
            ready_ms: from_ms,
            ..query.clone()
        };
        let (on_time, early): (Vec<Trip>, Vec<Trip>) = (all_trips(inputs, &early_query, true)
            .into_iter())
        .filter(|t| worth(t))
        .partition(|t| t.sets_out_ms() >= query.ready_ms);
        let (on_time, early) = (undone(on_time), undone(early));
        // Arriving sooner is better.
        let rank = |t: &Trip| (t.arrives_ms(), -t.sets_out_ms());
        let best = on_time.iter().map(|t| rank(t).0).min();
        // Early, setting out nearest the time is better; and only if it
        // arrives sooner than any way that doesn't.
        let soonest = on_time.iter().map(Trip::arrives_ms).min();
        let ways = by_other_ferries(on_time, taken, rank, best);
        let early = (early.into_iter())
            .filter(|t| soonest.is_none_or(|ms| t.arrives_ms() <= ms - HELPS_BY_MS))
            .collect();
        let rank = |t: &Trip| (-t.sets_out_ms(), t.arrives_ms());
        let early = by_other_ferries(early, &[], rank, Some(-query.ready_ms));
        return with_nearest(ways, early);
    };
    let trips = all_trips(inputs, query, true)
        .into_iter()
        .filter(|t| worth(t));
    let (on_time, late): (Vec<Trip>, Vec<Trip>) = trips.partition(|t| t.arrives_ms() <= by);
    let (on_time, late) = (undone(on_time), undone(late));
    // By the time, setting out later is better.
    let rank = |t: &Trip| (-t.sets_out_ms(), t.arrives_ms());
    let best = on_time.iter().map(|t| rank(t).0).min();
    // Late, arriving nearest the time is better; and only if it sets out
    // later than any way that doesn't.
    let last = on_time.iter().map(Trip::sets_out_ms).max();
    let late = (late.into_iter())
        .filter(|t| last.is_none_or(|ms| t.sets_out_ms() >= ms + HELPS_BY_MS))
        .collect();
    let ways = by_other_ferries(on_time, taken, rank, best);
    let rank = |t: &Trip| (t.arrives_ms(), -t.sets_out_ms());
    let late = by_other_ferries(late, &[], rank, Some(by));
    with_nearest(ways, late)
}

/// Of `trips`, those no other outdoes: setting out as late or later,
/// arriving as soon or sooner, for no more, by no more ferries, with no
/// more driving, and better on one of them. So none that leaves earlier
/// and gets there later for nothing (Bremerton to SeaTac by Point
/// Defiance, Vashon and Southworth, when the Bremerton boat goes).
fn undone(trips: Vec<Trip>) -> Vec<Trip> {
    // An unknown fare is no saving.
    let fare = |t: &Trip| t.fare_cents.unwrap_or(u32::MAX);
    let key = |t: &Trip| {
        let k = (-t.sets_out_ms(), t.arrives_ms(), fare(t), t.legs.len());
        (k, t.drive_ms())
    };
    let outdoes = |a: &Trip, b: &Trip| {
        let ((a, a_drive), (b, b_drive)) = (key(a), key(b));
        (a, a_drive) != (b, b_drive)
            && a.0 <= b.0
            && a.1 <= b.1
            && a.2 <= b.2
            && a.3 <= b.3
            && a_drive <= b_drive
    };
    let keep: Vec<bool> = (trips.iter())
        .map(|t| !trips.iter().any(|other| outdoes(other, t)))
        .collect();
    (trips.into_iter().zip(keep))
        .filter_map(|(t, keep)| keep.then_some(t))
        .collect()
}

/// `ways` on time, and after them the nearest of `off` time (late or
/// early, nearest first), or with none on time, the first few.
fn with_nearest(mut ways: Vec<Trip>, off: Vec<Trip>) -> Vec<Trip> {
    let room = if ways.is_empty() { MAX_ALTERNATES } else { 1 };
    ways.extend(off.into_iter().take(room));
    ways
}

/// Of `trips`, by ferries other than `taken`'s (any, without), the best (least `rank`)
/// by each set of ferries, best first, ranked within
/// `ALTERNATE_SLACK_MS` of `best` (none without it).
fn by_other_ferries(
    trips: Vec<Trip>,
    taken: &[Vec<(u32, u32)>],
    rank: impl Fn(&Trip) -> (i64, i64),
    best: Option<i64>,
) -> Vec<Trip> {
    let Some(best) = best else {
        return Vec::new();
    };
    let mut by_ferries: HashMap<Vec<(u32, u32)>, Trip> = HashMap::new();
    for t in trips {
        if rank(&t).0 - best > ALTERNATE_SLACK_MS {
            continue;
        }
        let ferries: Vec<(u32, u32)> = t.legs.iter().map(|l| (l.from, l.to)).collect();
        if taken.contains(&ferries) {
            continue;
        }
        let better = by_ferries.get(&ferries).is_none_or(|b| rank(&t) < rank(b));
        if better {
            by_ferries.insert(ferries, t);
        }
    }
    let mut ways: Vec<Trip> = by_ferries.into_values().collect();
    ways.sort_by_key(|t| rank(t));
    ways.truncate(MAX_ALTERNATES);
    ways
}

/// Every way from `query.from` to `query.to` the search finds. From a
/// place, the first boat leaves a terminal a drive away; to one, the last
/// lands at a terminal with a drive to it. With `drive_ends`, likewise
/// from and to terminals: a drive to another terminal first, or from the
/// last landing.
fn all_trips(inputs: &Inputs, query: &Query, drive_ends: bool) -> Vec<Trip> {
    let network = Network::new(inputs.rides, query.mode);
    let mut found: Vec<Vec<Taken>> = Vec::new();
    let mut path: Vec<Taken> = Vec::new();
    // The terminals a drive from an end reaches, but the other end.
    let reach = |end: u32, other: u32| -> Vec<u32> {
        ((inputs.drives)(end, query.ready_ms).into_iter())
            .map(|(t, _)| t)
            .filter(|&t| !is_place(t) && t != other)
            .collect()
    };
    let ends_of = |end: u32, other: u32| {
        if is_place(end) {
            reach(end, other)
        } else if drive_ends {
            std::iter::once(end).chain(reach(end, other)).collect()
        } else {
            vec![end]
        }
    };
    let starts = ends_of(query.from, query.to);
    let ends = ends_of(query.to, query.from);
    for start in starts {
        let mut visited = vec![query.from, start];
        visited.dedup();
        for &ride in network.leaving(start) {
            let lead_ms = i64::from((inputs.lead_min)(start, ride.departs_ms)) * MINUTE_MS;
            let arrive_by_ms = ride.departs_ms - lead_ms;
            let sets_out_ms = if start != query.from {
                let Some(drive) = start_drive(inputs, query.from, start, arrive_by_ms) else {
                    continue;
                };
                arrive_by_ms - drive.ms
            } else {
                arrive_by_ms
            };
            if sets_out_ms >= query.ready_ms {
                walk(
                    &network,
                    inputs,
                    &ends,
                    ride,
                    MAX_DRIVES,
                    &mut path,
                    &mut visited,
                    &mut found,
                );
            }
        }
    }
    found.retain(|p| passes(p, &query.through));
    (found.iter())
        .filter_map(|p| trip(&network, inputs, query, p))
        .collect()
}

/// The drive from `place` (or terminal) to `terminal` to be there by `arrive_by_ms`:
/// padded for when it sets out, which depends on the drive itself, so
/// worked out from a first guess at the time it's due.
fn start_drive(inputs: &Inputs, place: u32, terminal: u32, arrive_by_ms: i64) -> Option<Drive> {
    let drive_at = |start_ms: i64| {
        ((inputs.drives)(place, start_ms).into_iter())
            .find(|&(t, _)| t == terminal)
            .map(|(_, d)| d)
    };
    let guess = drive_at(arrive_by_ms)?;
    drive_at(arrive_by_ms - guess.ms)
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
/// one of `ends`, and on from the others while ferries are left, there or,
/// while `drives_left`, from a terminal a drive away (never one of `ends`,
/// where the last boat lands, nor a place).
#[allow(clippy::too_many_arguments)]
fn walk<'a>(
    network: &Network<'a>,
    inputs: &Inputs,
    ends: &[u32],
    ride: &'a Ride,
    drives_left: usize,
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
        if ends.contains(&stop.terminal) {
            found.push(path.clone());
        } else if path.len() < MAX_FERRIES {
            for next in network.onward(stop.terminal, stop.arrives_ms, inputs.lead_min) {
                walk(
                    network,
                    inputs,
                    ends,
                    next,
                    drives_left,
                    path,
                    visited,
                    found,
                );
            }
            if drives_left > 0 {
                for (there, drive) in (inputs.drives)(stop.terminal, stop.arrives_ms) {
                    if ends.contains(&there) || is_place(there) || visited.contains(&there) {
                        continue;
                    }
                    visited.push(there);
                    let ready_ms = stop.arrives_ms + drive.ms;
                    for next in network.onward(there, ready_ms, inputs.lead_min) {
                        walk(
                            network,
                            inputs,
                            ends,
                            next,
                            drives_left - 1,
                            path,
                            visited,
                            found,
                        );
                    }
                    visited.pop();
                }
            }
        }
        path.pop();
    }
    visited.truncate(depth);
}

/// The trip a path of rides makes for `query`, with the drives from and
/// to a place at its ends; None if one of those can't be had.
fn trip(network: &Network, inputs: &Inputs, query: &Query, path: &[Taken]) -> Option<Trip> {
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
            let landed = &incoming.stops[alight];
            // Landed elsewhere: the drive over, as the search found it.
            let drive = (landed.terminal != next.from)
                .then(|| {
                    let drives = (inputs.drives)(landed.terminal, landed.arrives_ms);
                    let (_, drive) = drives.into_iter().find(|&(t, _)| t == next.from)?;
                    Some(PlanDrive {
                        from: landed.terminal,
                        to: next.from,
                        ms: drive.ms,
                        rush: drive.rush,
                        toll_cents: drive.toll_cents,
                    })
                })
                .flatten();
            let arrives_ms = landed.arrives_ms + drive.as_ref().map_or(0, |d| d.ms);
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
                drive,
            }
        })
        .collect();
    let miss_chance = (connections.iter())
        .map(|c| c.miss_chance.map(|p| 1.0 - p))
        .product::<Option<f64>>()
        .map(|made| 1.0 - made);
    let first = path[0].0;
    let arrive_by_ms =
        first.departs_ms - i64::from((inputs.lead_min)(first.from, first.departs_ms)) * MINUTE_MS;
    let start_drive = match first.from != query.from {
        false => None,
        true => {
            let drive = start_drive(inputs, query.from, first.from, arrive_by_ms)?;
            Some(PlanDrive {
                from: query.from,
                to: first.from,
                ms: drive.ms,
                rush: drive.rush,
                toll_cents: drive.toll_cents,
            })
        }
    };
    let (last, alight) = path[path.len() - 1];
    let off = &last.stops[alight];
    let end_drive = match off.terminal != query.to {
        false => None,
        true => {
            let drives = (inputs.drives)(off.terminal, off.arrives_ms);
            let (_, drive) = drives.into_iter().find(|&(t, _)| t == query.to)?;
            Some(PlanDrive {
                from: off.terminal,
                to: query.to,
                ms: drive.ms,
                rush: drive.rush,
                toll_cents: drive.toll_cents,
            })
        }
    };
    // The ferries' fares, and the drives' tolls.
    let tolls: u32 = (connections.iter())
        .filter_map(|c| c.drive.as_ref())
        .chain(&start_drive)
        .chain(&end_drive)
        .map(|d| d.toll_cents)
        .sum();
    let fares: Option<u32> = legs.iter().map(|l| l.fare_cents).sum();
    Some(Trip {
        arrive_by_ms,
        fare_cents: fares.map(|f| f + tolls),
        legs,
        connections,
        miss_chance,
        start_drive,
        end_drive,
    })
}

/// Whether `a` is at least as good as `b` on every count: leaving later,
/// arriving sooner, fewer ferries and drives, less chance of a miss (an
/// unknown chance counts as the worst).
fn beats(a: &Trip, b: &Trip) -> bool {
    let risk = |t: &Trip| t.miss_chance.unwrap_or(f64::INFINITY);
    a.leaves_ms() >= b.leaves_ms()
        && a.arrives_ms() <= b.arrives_ms()
        && a.legs.len() <= b.legs.len()
        && a.drives() <= b.drives()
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
/// until the car must be in line to go on. With `arrive_by_ms`, every way
/// there that lands by then is tried, and the last few to leave are
/// offered, last first (landing nearest the time). `inputs` has the
/// sailings of every day the journey may span.
pub fn journeys(
    inputs: &Inputs,
    query: &Query,
    stops: &[Visit],
    back: Option<Stay>,
    arrive_by_ms: Option<i64>,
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
    let firsts = match arrive_by_ms {
        None => plan(inputs, &part_query(0, query.ready_ms)),
        Some(_) => options(inputs, &part_query(0, query.ready_ms)),
    };
    let mut found: Vec<Journey> = (firsts.into_iter())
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
            if arrive_by_ms.is_some_and(|by| ashore_ms > by) {
                return None;
            }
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
                            backs.find(|b| b.sets_out_ms() >= until_ms)
                        }
                        Stay::BackByMs(by_ms) => (backs.filter(|b| b.arrives_ms() <= by_ms))
                            .max_by(|a, b| {
                                (a.sets_out_ms().cmp(&b.sets_out_ms()))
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
                stay_ms: back.as_ref().map(|b| b.sets_out_ms() - ashore_ms),
                fare_cents: all().map(|t| t.fare_cents).sum(),
                miss_chance,
                stop_stays_ms,
                there,
                back,
            })
        })
        .collect();
    if arrive_by_ms.is_some() {
        found.drain(..found.len().saturating_sub(MAX_OPTIONS));
        found.reverse();
    }
    found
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
            drives: &|_, _| Vec::new(),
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
    fn drives_between_terminals_to_change_boats() {
        // 1 to 2 by boat, a 30-minute drive from 2 to 3, then 3 to 4.
        let rides = [
            ride("a", 1, "9:00", &[(2, "9:30")]),
            // In line by 9:50: too soon after a 9:30 landing and the drive.
            ride("b", 3, "10:10", &[(4, "10:40")]),
            ride("b", 3, "10:30", &[(4, "11:00")]),
            // And by boat alone, later.
            ride("c", 2, "12:00", &[(4, "12:30")]),
        ];
        let drives = |terminal: u32, _: i64| match terminal {
            2 => vec![
                (
                    3,
                    Drive {
                        ms: 30 * MINUTE_MS,
                        rush: true,
                        toll_cents: 0,
                    },
                ),
                (
                    4,
                    Drive {
                        ms: MINUTE_MS,
                        rush: false,
                        toll_cents: 0,
                    },
                ),
            ],
            _ => Vec::new(),
        };
        let inputs = Inputs {
            rides: &rides,
            lead_min: &|_, _| 20,
            lateness: &|_| Lateness::default(),
            fare_cents: &|_, _, _| Some(1000),
            drives: &drives,
        };
        let query = |from| Query {
            from,
            to: 4,
            ready_ms: at("8:00"),
            mode: Mode::Car,
            through: Vec::new(),
        };
        let trips = plan(&inputs, &query(1));
        // Not driving to 4, the end: the last boat lands there.
        assert_eq!(
            shape(&trips),
            ["1 9:00>2 3 10:30>4 =11:00", "1 9:00>2 2 12:00>4 =12:30"]
        );
        let drive = trips[0].connections[0].drive.clone().unwrap();
        assert_eq!(
            (drive.from, drive.ms, drive.rush),
            (2, 30 * MINUTE_MS, true)
        );
        assert_eq!(trips[0].connections[0].terminal, 3);
        // In line by 10:10, from 10:00 off the drive.
        assert_eq!(trips[0].connections[0].slack_min, 10);
        assert_eq!(trips[0].drives(), 1);
        assert_eq!(trips[1].drives(), 0);
        // No drive at the start: from 2, only the boat.
        assert_eq!(shape(&plan(&inputs, &query(2))), ["2 12:00>4 =12:30"]);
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

    #[test]
    fn counts_tolls_in_the_fare() {
        use ferry_model::api::SEATAC;
        // From 1 by boat to 2, then a tolled drive to the airport.
        let rides = [ride("a", 1, "9:00", &[(2, "9:30")])];
        let drives = |from: u32, _: i64| {
            let d = |toll_cents| Drive {
                ms: 30 * MINUTE_MS,
                rush: false,
                toll_cents,
            };
            match from {
                2 => vec![(SEATAC, d(450))],
                SEATAC => vec![(2, d(0))],
                _ => Vec::new(),
            }
        };
        let inputs = Inputs {
            rides: &rides,
            lead_min: &|_, _| 20,
            lateness: &|_| Lateness::default(),
            fare_cents: &|_, _, _| Some(1000),
            drives: &drives,
        };
        let query = Query {
            from: 1,
            to: SEATAC,
            ready_ms: at("8:00"),
            mode: Mode::Car,
            through: Vec::new(),
        };
        let trips = plan(&inputs, &query);
        assert_eq!(trips[0].fare_cents, Some(1450));
        assert_eq!(trips[0].end_drive.as_ref().unwrap().toll_cents, 450);
    }

    #[test]
    fn offers_no_way_another_outdoes() {
        // From 1, a boat to 2; or an hour's drive to 3 for a boat that
        // sets out as soon and gets there later: no help, but for less.
        let rides = [
            ride("a", 1, "11:00", &[(2, "11:56")]),
            ride("b", 3, "12:00", &[(2, "12:20")]),
        ];
        let drives = |from: u32, _: i64| match from {
            1 => vec![(
                3,
                Drive {
                    ms: 60 * MINUTE_MS,
                    rush: false,
                    toll_cents: 0,
                },
            )],
            _ => Vec::new(),
        };
        let query = Query {
            from: 1,
            to: 2,
            ready_ms: at("10:00"),
            mode: Mode::Car,
            through: Vec::new(),
        };
        let others = |b_cents: u32| {
            let fare_cents =
                move |from: u32, _: u32, _: i64| Some(if from == 3 { b_cents } else { 1000 });
            let inputs = Inputs {
                rides: &rides,
                lead_min: &|_, _| 20,
                lateness: &|_| Lateness::default(),
                fare_cents: &fare_cents,
                drives: &drives,
            };
            alternates(&inputs, &query, &[vec![(1, 2)]], None, None, &|_| true).len()
        };
        assert_eq!(others(1000), 0);
        assert_eq!(others(800), 1);
    }

    #[test]
    fn offers_other_ways_early_too() {
        // From 1, boats to 2; or an hour's drive to 3, and boats from
        // there, seldom, but cheaper.
        let rides = [
            ride("a", 1, "11:00", &[(2, "11:56")]),
            ride("b", 3, "8:30", &[(2, "8:50")]),
            ride("b", 3, "9:50", &[(2, "10:10")]),
            ride("b", 3, "12:00", &[(2, "12:20")]),
        ];
        let drives = |from: u32, _: i64| match from {
            1 => vec![(
                3,
                Drive {
                    ms: 60 * MINUTE_MS,
                    rush: false,
                    toll_cents: 0,
                },
            )],
            _ => Vec::new(),
        };
        let inputs = Inputs {
            rides: &rides,
            lead_min: &|_, _| 20,
            lateness: &|_| Lateness::default(),
            fare_cents: &|from, _, _| Some(if from == 3 { 800 } else { 1000 }),
            drives: &drives,
        };
        let other = |after: &str, early: bool| {
            let query = Query {
                from: 1,
                to: 2,
                ready_ms: at(after),
                mode: Mode::Car,
                through: Vec::new(),
            };
            let from_ms = early.then(|| at(after) - ALTERNATE_SLACK_MS);
            (alternates(&inputs, &query, &[vec![(1, 2)]], None, from_ms, &|_| true).iter())
                .map(|t| (t.departs_ms(), t.sets_out_ms()))
                .collect::<Vec<_>>()
        };
        // After 10:00: the 12:00 by 3, setting out at 10:40; then the
        // 9:50, setting out at 8:30, early; not the 8:30, earlier still.
        assert_eq!(
            other("10:00", true),
            [(at("12:00"), at("10:40")), (at("9:50"), at("8:30"))]
        );
        // Not asked to set out at a time: none early.
        assert_eq!(other("10:00", false), [(at("12:00"), at("10:40"))]);
        // After 12:10, none on time: early, the 11:00 boat from 1 (the
        // cards' ferry, but a boat they don't offer), and the 12:00 by 3,
        // both setting out at 10:40, the boat from 1 arriving sooner.
        assert_eq!(
            other("12:10", true),
            [(at("11:00"), at("10:40")), (at("12:00"), at("10:40"))]
        );
    }

    /// Each round trip as when it leaves, when it comes back, and its stay
    /// (min).
    #[test]
    fn ends_at_the_airport_and_comes_back_from_it() {
        use ferry_model::api::SEATAC;
        // From 1, boats to 2 (a 40-minute drive to the airport) and to 3
        // (10 minutes), and back.
        let rides = [
            ride("a", 1, "9:00", &[(2, "9:30")]),
            ride("b", 1, "9:05", &[(3, "9:50")]),
            ride("a", 2, "15:00", &[(1, "15:30")]),
            ride("b", 3, "15:00", &[(1, "15:45")]),
        ];
        // Fixed drives, so the arithmetic shows: 2 and 3 to the airport
        // and back; 2 to 3 between boats isn't offered to a place.
        let drives = |from: u32, _: i64| {
            let d = |min: i64| Drive {
                ms: min * MINUTE_MS,
                rush: false,
                toll_cents: 0,
            };
            match from {
                2 => vec![(SEATAC, d(40)), (3, d(15))],
                3 => vec![(SEATAC, d(10))],
                SEATAC => vec![(2, d(40)), (3, d(10))],
                _ => Vec::new(),
            }
        };
        let inputs = Inputs {
            rides: &rides,
            lead_min: &|_, _| 20,
            lateness: &|_| Lateness::default(),
            fare_cents: &|_, _, _| Some(1000),
            drives: &drives,
        };
        let query = Query {
            from: 1,
            to: SEATAC,
            ready_ms: at("8:00"),
            mode: Mode::Car,
            through: Vec::new(),
        };
        // By 2 at 9:30 then 40 minutes: 10:10. By 3: 10:00, leaving later
        // too, so it beats the other.
        let trips = plan(&inputs, &query);
        assert_eq!(trips.len(), 1);
        let t = &trips[0];
        assert_eq!((t.legs[0].to, t.arrives_ms()), (3, at("10:00")));
        let end = t.end_drive.clone().unwrap();
        assert_eq!((end.from, end.ms), (3, 10 * MINUTE_MS));
        assert_eq!(t.to_api().arrives_ms, at("10:00"));
        // Back, after at least four hours at the airport (from 10:00): the
        // 15:00 from 2 sets out at 14:00 (in line by 14:40, a 40-minute
        // drive), just in time; the one from 3 at 14:30 (10 minutes).
        let back_after = |min: u32| {
            let found = journeys(&inputs, &query, &[], Some(Stay::AtLeastMin(min)), None);
            let back = found[0].back.clone().unwrap();
            (back.legs[0].from, back.sets_out_ms(), found[0].stay_ms)
        };
        assert_eq!(back_after(4 * 60), (2, at("14:00"), Some(at("4:00"))));
        assert_eq!(back_after(4 * 60 + 10), (3, at("14:30"), Some(at("4:30"))));
        let found = journeys(&inputs, &query, &[], Some(Stay::AtLeastMin(0)), None);
        let back = found[0].back.as_ref().unwrap();
        assert_eq!(back.start_drive.as_ref().map(|d| d.from), Some(SEATAC));
        // Setting out from the airport (by 12:00) for 1: by 2, leaving at
        // 14:00 and there at 15:30; or by 3, leaving at 14:30 and there at
        // 15:45. Neither beats the other.
        let from_airport = Query {
            from: SEATAC,
            to: 1,
            ready_ms: at("12:00"),
            mode: Mode::Car,
            through: Vec::new(),
        };
        let ways: Vec<(u32, i64, i64)> = (plan(&inputs, &from_airport).iter())
            .map(|t| (t.legs[0].from, t.sets_out_ms(), t.arrives_ms()))
            .collect();
        assert_eq!(
            ways,
            [(2, at("14:00"), at("15:30")), (3, at("14:30"), at("15:45"))]
        );
        // A drop-off: straight back, the first way from the airport.
        assert_eq!(back.sets_out_ms(), at("14:00"));
    }

    #[test]
    fn arrives_by_the_time_asked() {
        // Hourly from 6:00, 30 minutes across.
        let rides: Vec<Ride> = (6..22)
            .map(|h| ride("a", 1, &format!("{h}:00"), &[(2, &format!("{h}:30"))]))
            .collect();
        let inputs = Inputs {
            rides: &rides,
            lead_min: &|_, _| 20,
            lateness: &|_| Lateness::default(),
            fare_cents: &|_, _, _| Some(1000),
            drives: &|_, _| Vec::new(),
        };
        let query = Query {
            from: 1,
            to: 2,
            ready_ms: at("3:00"),
            mode: Mode::Car,
            through: Vec::new(),
        };
        let departs = |by: &str| {
            (journeys(&inputs, &query, &[], None, Some(at(by))).iter())
                .map(|j| j.there[0].departs_ms() / 3_600_000)
                .collect::<Vec<_>>()
        };
        // The last five that land by 14:45, last first: the 14:00's at
        // 14:30.
        assert_eq!(departs("14:45"), [14, 13, 12, 11, 10]);
        // By 14:29, not the 14:00.
        assert_eq!(departs("14:29"), [13, 12, 11, 10, 9]);
        assert_eq!(departs("7:00"), [6]);
        assert!(departs("6:10").is_empty());
    }

    #[test]
    fn offers_other_ways_late_too() {
        // From 1, boats to 2; or an hour's drive to 3, and boats from
        // there, seldom, but cheaper.
        let rides = [
            ride("a", 1, "11:10", &[(2, "12:06")]),
            ride("a", 1, "12:20", &[(2, "13:16")]),
            ride("b", 3, "9:30", &[(2, "9:50")]),
            ride("b", 3, "12:00", &[(2, "12:20")]),
            ride("b", 3, "13:50", &[(2, "14:10")]),
            ride("b", 3, "16:00", &[(2, "16:20")]),
        ];
        let drives = |from: u32, _: i64| match from {
            1 => vec![(
                3,
                Drive {
                    ms: 60 * MINUTE_MS,
                    rush: false,
                    toll_cents: 0,
                },
            )],
            _ => Vec::new(),
        };
        let inputs = Inputs {
            rides: &rides,
            lead_min: &|_, _| 20,
            lateness: &|_| Lateness::default(),
            fare_cents: &|from, _, _| Some(if from == 3 { 800 } else { 1000 }),
            drives: &drives,
        };
        let query = Query {
            from: 1,
            to: 2,
            ready_ms: at("3:00"),
            mode: Mode::Car,
            through: Vec::new(),
        };
        let other = |by: &str| {
            (alternates(
                &inputs,
                &query,
                &[vec![(1, 2)]],
                Some(at(by)),
                None,
                &|_| true,
            )
            .iter())
            .map(|t| (t.departs_ms(), t.arrives_ms()))
            .collect::<Vec<_>>()
        };
        // By 14:00, the 12:20 sets out at 12:00, and the 12:00 by 3 at
        // 10:40, in time and soon enough to offer; then the 13:50 by 3,
        // 10 minutes late.
        assert_eq!(
            other("14:00"),
            [(at("12:00"), at("12:20")), (at("13:50"), at("14:10"))]
        );
        // By 14:10 the 13:50 is on time, and the 16:00 too late to offer.
        assert_eq!(other("14:10"), [(at("13:50"), at("14:10"))]);
        // By 12:10, the 11:10 sets out at 10:50, and the 9:30 by 3 at
        // 8:10, too soon to offer: none other is on time. Late, the 12:20
        // boat from 1 (the cards' ferry), setting out at 12:00; not the
        // 12:00 by 3, which sets out at 10:40, before the 11:10, and
        // arrives later: no help.
        assert_eq!(other("12:10"), [(at("12:20"), at("13:16"))]);
    }

    fn round_with(rides: &[Ride], after: &str, stay: Stay) -> Vec<String> {
        let inputs = Inputs {
            rides,
            lead_min: &|_, _| 20,
            lateness: &|_| Lateness::default(),
            fare_cents: &|_, _, _| Some(1000),
            drives: &|_, _| Vec::new(),
        };
        let query = Query {
            from: 1,
            to: 2,
            ready_ms: at(after),
            mode: Mode::Car,
            through: Vec::new(),
        };
        let clock = |ms: i64| format!("{}:{:02}", ms / 3_600_000, ms / MINUTE_MS % 60);
        let found = journeys(&inputs, &query, &[], Some(stay), None);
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
            drives: &|_, _| Vec::new(),
        };
        let query = Query {
            from: 1,
            to: 3,
            ready_ms: at("7:40"),
            mode: Mode::Car,
            through: Vec::new(),
        };
        let clock = |ms: i64| format!("{}:{:02}", ms / 3_600_000, ms / MINUTE_MS % 60);
        (journeys(&inputs, &query, stops, None, None).iter())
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

    /// Plans across the central Sound's routes at about their real
    /// frequency, with the real drive table, in good time.
    #[test]
    fn plans_a_full_network_quickly() {
        // From, to, crossing min, every so many min, from 5:00 to 23:00.
        let routes = [
            (7, 3, 35, 50),
            (7, 4, 60, 70),
            (8, 12, 30, 40),
            (14, 5, 20, 30),
            (16, 21, 15, 60),
            (17, 11, 35, 90),
            (9, 22, 20, 40),
            (22, 20, 15, 40),
            (9, 20, 35, 60),
        ];
        let mut rides = Vec::new();
        for (i, &(a, b, cross, every)) in routes.iter().enumerate() {
            for (from, to) in [(a, b), (b, a)] {
                let mut m = 5 * 60;
                while m < 23 * 60 {
                    let clock = |m: i64| format!("{}:{:02}", m / 60, m % 60);
                    rides.push(ride(
                        &i.to_string(),
                        from,
                        &clock(m),
                        &[(to, &clock(m + cross))],
                    ));
                    m += every;
                }
            }
        }
        let table = crate::drives::Drives::built_in();
        let drives = |t: u32, at: i64| table.from(t, at);
        let inputs = Inputs {
            rides: &rides,
            lead_min: &|_, _| 30,
            lateness: &|_| Lateness::default(),
            // Southworth's boats cost less, as they do.
            fare_cents: &|from, _, _| Some(if from == 20 { 800 } else { 1000 }),
            drives: &drives,
        };
        let query = Query {
            from: 4,
            to: 5,
            ready_ms: at("10:00"),
            mode: Mode::Car,
            through: Vec::new(),
        };
        let started = std::time::Instant::now();
        let trips = plan(&inputs, &query);
        let took = started.elapsed();
        println!("{:?} for {} ways: {:?}", took, trips.len(), shape(&trips));
        assert!(!trips.is_empty());
        assert!(took.as_millis() < 2000, "{took:?}");
        // From SeaTac too: a drive to Seattle, then Bremerton's boat.
        let from_airport = Query {
            from: ferry_model::api::SEATAC,
            to: 4,
            ..query.clone()
        };
        let trips = plan(&inputs, &from_airport);
        println!("from SeaTac: {:?}", shape(&trips));
        assert!(!trips.is_empty());
        // Bremerton to Seattle: the boat, and another way, cheaper: a
        // drive to Southworth, Fauntleroy's boat, and on by road. Not by
        // Bainbridge, which with these boats sets out sooner and gets there
        // later, for as much.
        let direct = Query {
            from: 4,
            to: 7,
            ..query.clone()
        };
        let main = plan(&inputs, &direct);
        let taken: Vec<Vec<(u32, u32)>> = (main.iter())
            .map(|t| t.legs.iter().map(|l| (l.from, l.to)).collect())
            .collect();
        let others = alternates(&inputs, &direct, &taken, None, None, &|_| true);
        let ferries: Vec<Vec<(u32, u32)>> = (others.iter())
            .map(|t| t.legs.iter().map(|l| (l.from, l.to)).collect())
            .collect();
        println!("other ways: {:?}", shape(&others));
        assert!(!ferries.contains(&vec![(3, 7)]), "{ferries:?}");
        assert!(ferries.contains(&vec![(20, 9)]), "{ferries:?}");
        assert!(others.len() <= MAX_ALTERNATES && !ferries.contains(&vec![(4, 7)]));
        let by_southworth = &others[ferries.iter().position(|f| f == &vec![(20, 9)]).unwrap()];
        assert_eq!(
            by_southworth.start_drive.as_ref().map(|d| (d.from, d.to)),
            Some((4, 20))
        );
        assert_eq!(
            by_southworth.end_drive.as_ref().map(|d| (d.from, d.to)),
            Some((9, 7))
        );
    }
}
