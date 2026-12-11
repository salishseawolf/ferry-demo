//! `/plan` (docs/trip-planner.md, phase 6): the planner's search (`plan`)
//! over what the server holds. The sailings are the published schedules
//! for the trip day and the days after it a trip may reach; the arrive-by
//! lead at a terminal is the advice's where it covers the sailing (today
//! and tomorrow), WSF's guidance otherwise; fares are WSF's (`fares`). How
//! late sailings have left and the usual crossing times come from the
//! history, summed up hourly (`History`).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use ferry_model::api::{
    Mode, Party, Plan, PlanDrive, PlanOption, PlanStay, PlanStop, PlanTrip, SEATAC, ScheduleDay,
    is_place,
};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::advice::{self, guidance_lead_min};
use crate::calendar::{self, DAY_MS, HOUR_MS, date_of, day_of, pacific_day, pacific_minute};
use crate::drives::Drives;
use crate::fares;
use crate::http::AppState;
use crate::plan::{self, Inputs, Lateness, Query, Ride, Stay, Visit};
use crate::snapshot;

/// How far back the history goes for lateness, and for crossing times.
const LATENESS_DAYS: i32 = 56;
const CROSSING_DAYS: i32 = 30;
/// How often the history is summed up again, and after a failure.
const HISTORY_EVERY: Duration = Duration::from_secs(3600);
const HISTORY_RETRY: Duration = Duration::from_secs(300);
/// The longest stay asked for (min), and how far ahead a "back by" may be
/// (trip days after the first).
pub const MAX_STAY_MIN: u32 = 3 * 24 * 60;
/// The most stops on the way.
pub const MAX_STOPS: usize = 4;
const MAX_BACK_DAYS: i64 = 3;
/// The longest stay at the airport (min), to see someone off or meet
/// them. The shortest anywhere is none: straight back.
pub const MAX_AIRPORT_STAY_MIN: u32 = 12 * 60;
/// WSF's trip day starts at 3 AM: a clock time before is the next
/// calendar day's.
const DAY_STARTS_MIN: i64 = 3 * 60;
const MINUTES_A_DAY: i64 = 24 * 60;

/// A sailing that was to leave: the minute of the day, and how many
/// minutes late it left, or None if WSF cancelled it.
type PastSailing = (i64, Option<i32>);

/// The history the planner judges connections by.
#[derive(Debug, Default)]
pub struct History {
    /// Sailings that were to leave in the last `LATENESS_DAYS`, by (from,
    /// to): the minute of the day they were to leave, and how many minutes
    /// late they left, or None for one WSF cancelled. A cancelled sailing
    /// naming no destination goes under `to` 0.
    sailings: HashMap<(u32, u32), Vec<PastSailing>>,
    /// The usual crossing minutes between two terminals, either way, by
    /// (lower id, higher id).
    pub crossing_min: HashMap<(u32, u32), f64>,
}

impl History {
    /// How sailings like `ride` have left: those from its terminal to its
    /// next stop within `advice::ALIKE_MIN` of its time of day. How late a
    /// boat leaves is taken for how late it arrives.
    pub fn lateness(&self, ride: &Ride) -> Lateness {
        let minute = pacific_minute(ride.departs_ms);
        let alike = |m: i64| {
            let apart = (m - minute).rem_euclid(MINUTES_A_DAY);
            apart.min(MINUTES_A_DAY - apart) <= advice::ALIKE_MIN
        };
        let mut lateness = Lateness::default();
        for to in [ride.stops[0].terminal, 0] {
            let past = self
                .sailings
                .get(&(ride.from, to))
                .map_or(&[][..], Vec::as_slice);
            for (_, late) in past.iter().filter(|(m, _)| alike(*m)) {
                match late {
                    Some(min) => lateness.late_min.push(*min),
                    None => lateness.cancelled += 1,
                }
            }
        }
        lateness
    }
}

/// The history as snapshot.rs keeps it: its maps as pairs, JSON's keys
/// being text.
#[derive(Serialize, Deserialize)]
pub struct HistorySnapshot {
    sailings: Vec<((u32, u32), Vec<PastSailing>)>,
    crossing_min: Vec<((u32, u32), f64)>,
}

impl History {
    pub fn snapshot(&self) -> HistorySnapshot {
        HistorySnapshot {
            sailings: self.sailings.iter().map(|(k, v)| (*k, v.clone())).collect(),
            crossing_min: self.crossing_min.iter().map(|(k, v)| (*k, *v)).collect(),
        }
    }

    pub fn from_snapshot(snapshot: HistorySnapshot) -> Self {
        History {
            sailings: snapshot.sailings.into_iter().collect(),
            crossing_min: snapshot.crossing_min.into_iter().collect(),
        }
    }
}

/// Sums up the history (see `History`).
async fn load_history(pool: &PgPool) -> Result<History> {
    let left: Vec<(i32, i32, i64, i32)> = sqlx::query_as(
        "SELECT departing, arriving, (extract(epoch FROM scheduled_departure) * 1000)::bigint,
             round(extract(epoch FROM left_dock - scheduled_departure) / 60)::integer
         FROM trips
         WHERE scheduled_departure >= now() - make_interval(days => $1)",
    )
    .bind(LATENESS_DAYS)
    .fetch_all(pool)
    .await?;
    let cancelled: Vec<(i32, i32, i64)> = sqlx::query_as(
        "SELECT terminal_id, destination_id, (extract(epoch FROM departs_at) * 1000)::bigint
         FROM sailing_space
         WHERE departs_at >= now() - make_interval(days => $1) AND departs_at < now()
         GROUP BY 1, 2, 3
         HAVING bool_or(cancelled)",
    )
    .bind(LATENESS_DAYS)
    .fetch_all(pool)
    .await?;
    let crossings: Vec<(i32, i32, f64)> = sqlx::query_as(
        "SELECT LEAST(departing, arriving), GREATEST(departing, arriving),
             percentile_cont(0.5) WITHIN GROUP (ORDER BY extract(epoch FROM arrived_at - left_dock))
         FROM trips
         WHERE arrived_at > left_dock AND left_dock >= now() - make_interval(days => $1)
         GROUP BY 1, 2",
    )
    .bind(CROSSING_DAYS)
    .fetch_all(pool)
    .await?;
    let mut history = History::default();
    let sailings = left
        .into_iter()
        .map(|(f, t, ms, late)| (f, t, ms, Some(late)));
    let sailings = sailings.chain(cancelled.into_iter().map(|(f, t, ms)| (f, t, ms, None)));
    for (from, to, ms, late) in sailings {
        let key = (from as u32, to as u32);
        history
            .sailings
            .entry(key)
            .or_default()
            .push((pacific_minute(ms), late));
    }
    history.crossing_min = (crossings.into_iter())
        .map(|(a, b, seconds)| ((a as u32, b as u32), seconds / 60.0))
        .collect();
    Ok(history)
}

/// Keeps the history's summary current.
pub fn spawn(pool: PgPool, state: Arc<AppState>) {
    tokio::spawn(async move {
        loop {
            let wait = match load_history(&pool).await {
                Ok(history) => {
                    let pairs = history.sailings.len();
                    tracing::info!(pairs, "planning history summed up");
                    snapshot::keep(&state, snapshot::HISTORY, &history.snapshot());
                    state.set_plan_history(history);
                    HISTORY_EVERY
                }
                Err(e) => {
                    tracing::warn!("planning history not summed up: {e:#}");
                    HISTORY_RETRY
                }
            };
            tokio::time::sleep(wait).await;
        }
    });
}

/// A `/plan` query, read and checked.
#[derive(Clone, Debug, PartialEq)]
pub struct Asked {
    pub from: u32,
    pub to: u32,
    pub date: String,
    pub ready_ms: i64,
    /// `ready_ms` was asked for (`after`), not today's now or the day's
    /// start: so other ways that set out a little earlier are worth
    /// offering.
    pub after_asked: bool,
    /// When to be at `to` by, the way there.
    pub arrive_by_ms: Option<i64>,
    pub mode: Mode,
    pub party: Party,
    pub stops: Vec<PlanStop>,
    pub stay: Option<PlanStay>,
}

impl Asked {
    /// The same for every way of asking the same thing.
    pub fn key(&self) -> String {
        let p = &self.party;
        let stay = match self.stay {
            None => String::new(),
            Some(PlanStay::AtLeast { min }) => format!("&stay_min={min}"),
            Some(PlanStay::BackBy { ms }) => format!("&back_by={ms}"),
        };
        let via: Vec<String> = (self.stops.iter())
            .map(|s| format!("{}:{}", s.terminal, s.stay_min))
            .collect();
        let by = (self.arrive_by_ms).map_or_else(String::new, |ms| format!("&arrive_by={ms}"));
        let by = if self.after_asked { by + "&after" } else { by };
        format!(
            "plan?from={}&via={}&to={}&after={}{by}&mode={:?}&vehicle={:?}&senior={}&a={}&s={}&y={}{stay}",
            self.from,
            via.join(","),
            self.to,
            self.ready_ms,
            self.mode,
            p.vehicle,
            p.senior_driver,
            p.adults,
            p.seniors,
            p.youth
        )
    }

    /// The trip days whose sailings a trip may take: those its stays may
    /// reach (or its arrive-by), and a day more for the going.
    fn days(&self) -> Vec<String> {
        let first = day_of(&self.date).expect("checked");
        let stays: i64 = self.stops.iter().map(|s| i64::from(s.stay_min)).sum();
        let reach = |min: i64| first + (min + MINUTES_A_DAY - 1) / MINUTES_A_DAY + 1;
        let last = match self.stay {
            None => reach(stays),
            Some(PlanStay::AtLeast { min }) => reach(stays + i64::from(min)),
            Some(PlanStay::BackBy { ms }) => trip_day(ms).max(reach(stays)),
        };
        let last = (self.arrive_by_ms).map_or(last, |ms| last.max(trip_day(ms)));
        (first..=last).map(date_of).collect()
    }
}

/// The trip day (a day number) at `utc_ms`.
fn trip_day(utc_ms: i64) -> i64 {
    day_of(&calendar::trip_date(utc_ms)).expect("a trip date is a date")
}

/// The instant `clock` (`09:30`, Pacific) on trip day `day`: before 3 AM,
/// on the calendar day after.
fn at_clock(day: i64, clock: &str) -> Option<i64> {
    let (h, m) = clock.split_once(':')?;
    let digits = |s: &str| s.len() == 2 && s.bytes().all(|c| c.is_ascii_digit());
    if !(digits(h) && digits(m)) {
        return None;
    }
    let (h, m): (i64, i64) = (h.parse().ok()?, m.parse().ok()?);
    if h > 23 || m > 59 {
        return None;
    }
    let minute = h * 60 + m;
    let day = if minute < DAY_STARTS_MIN {
        day + 1
    } else {
        day
    };
    let local_ms = day * DAY_MS + minute * 60_000;
    // The offset where that local time falls (Pacific is 7 or 8 hours
    // behind): a guess from 8 hours on, near enough but within an hour of
    // a change of clocks.
    Some(local_ms - calendar::pacific_offset_ms(local_ms + 8 * HOUR_MS))
}

/// Reads a `/plan` query, asked at `now_ms`: `from` and `to` (WSF ids),
/// `date` (a trip day, today's by default), `after` (`09:30`, Pacific, on
/// that day: now by default for today, else the day's start; when the car
/// can be at the first terminal), `arrive_by` (when to be at `to` by, as
/// `back_by` is given), `mode`
/// (`car`), the party (`fares::parse_party`), stops on the way (`via`, each
/// a terminal and the minutes to stay, 0 or none to pass through:
/// `22:60,20`), and for a round trip
/// `stay_min` (minutes) or `back_by` (`18:00` on the day, or
/// `2026-12-26T18:00`).
pub fn parse(params: &HashMap<String, String>, now_ms: i64) -> Result<Asked, String> {
    let terminal = |name| params.get(name).and_then(|t| t.parse::<u32>().ok());
    let (Some(from), Some(to)) = (terminal("from"), terminal("to")) else {
        return Err("Give two terminals by their WSF ids, as ?from=…&to=…".into());
    };
    if from == SEATAC && to == SEATAC {
        return Err(format!(
            "SeaTac ({SEATAC}) is one end or the other, not both"
        ));
    }
    if from == to {
        return Err("from and to are different terminals".into());
    }
    if [from, to].iter().any(|&end| is_place(end) && end != SEATAC) {
        return Err(format!(
            "The only place that isn't a terminal is SeaTac ({SEATAC})"
        ));
    }
    let today = calendar::trip_date(now_ms);
    let date = params.get("date").cloned().unwrap_or_else(|| today.clone());
    let Some(day) = day_of(&date) else {
        return Err("Give the date as ?date=2026-12-24".into());
    };
    let ready_ms = match params.get("after") {
        Some(clock) => at_clock(day, clock).ok_or("Give after as a time, ?after=09:30")?,
        // To the minute, so a minute's asking is answered once (memoized).
        None if date == today => now_ms - now_ms.rem_euclid(60_000),
        None => at_clock(day, "03:00").expect("a clock time"),
    };
    // A clock time on the day, or a date and time (`2026-12-26T18:00`).
    let day_and_clock = |at: &str| match at.split_once('T') {
        Some((date, clock)) => day_of(date).and_then(|d| at_clock(d, clock)),
        None => at_clock(day, at),
    };
    let arrive_by_ms = match params.get("arrive_by").filter(|a| !a.is_empty()) {
        None => None,
        Some(by) => {
            let ms = day_and_clock(by).ok_or("Give arrive_by as 10:00, or 2026-12-26T10:00")?;
            if ms <= ready_ms {
                return Err("arrive_by is after the time to set out".into());
            }
            if trip_day(ms) > day + MAX_BACK_DAYS {
                return Err(format!("arrive_by is at most {MAX_BACK_DAYS} days on"));
            }
            Some(ms)
        }
    };
    let mode = match params.get("mode").map(String::as_str) {
        None | Some("car") => Mode::Car,
        Some(_) => return Err("mode is car (walking on is to come)".into()),
    };
    let party = fares::parse_party(params)?;
    let stops = match params.get("via").filter(|v| !v.is_empty()) {
        None => Vec::new(),
        Some(via) => parse_stops(via)?,
    };
    let ends = std::iter::once(from)
        .chain(stops.iter().map(|s| s.terminal))
        .chain([to]);
    let ends: Vec<u32> = ends.collect();
    if ends.windows(2).any(|w| w[0] == w[1]) {
        return Err("Each stop is a different terminal from the one before".into());
    }
    if stops.iter().any(|s| is_place(s.terminal)) {
        return Err("Stops are terminals".into());
    }
    let stay = match (params.get("stay_min"), params.get("back_by")) {
        (None, None) => None,
        (Some(_), Some(_)) => return Err("Give stay_min or back_by, not both".into()),
        (Some(min), None) => {
            // None: straight back, by the first way.
            let range = if to == SEATAC {
                0..=MAX_AIRPORT_STAY_MIN
            } else {
                0..=MAX_STAY_MIN
            };
            let min = (min.parse().ok())
                .filter(|m| range.contains(m))
                .ok_or(format!(
                    "stay_min is a whole number from {} to {}",
                    range.start(),
                    range.end()
                ))?;
            Some(PlanStay::AtLeast { min })
        }
        (None, Some(by)) => {
            let ms = day_and_clock(by).ok_or("Give back_by as 18:00, or 2026-12-26T18:00")?;
            if ms <= arrive_by_ms.unwrap_or(ready_ms) {
                return Err("back_by is after the time to set out and to arrive by".into());
            }
            if trip_day(ms) > day + MAX_BACK_DAYS {
                return Err(format!("back_by is at most {MAX_BACK_DAYS} days on"));
            }
            Some(PlanStay::BackBy { ms })
        }
    };
    Ok(Asked {
        from,
        to,
        date,
        ready_ms,
        after_asked: params.contains_key("after"),
        arrive_by_ms,
        mode,
        party,
        stops,
        stay,
    })
}

/// Stops given as `22:60,20`: each terminal, and the minutes to stay.
fn parse_stops(via: &str) -> Result<Vec<PlanStop>, String> {
    let bad = || {
        format!("Give via as terminals with minutes to stay, as via=22:60,20 (at most {MAX_STOPS})")
    };
    let stops: Vec<PlanStop> = (via.split(','))
        .map(|stop| {
            let (terminal, stay) = stop.split_once(':').unwrap_or((stop, "0"));
            let stay_min = stay.parse().ok().filter(|m| *m <= MAX_STAY_MIN);
            Some(PlanStop {
                terminal: terminal.parse().ok()?,
                stay_min: stay_min?,
            })
        })
        .collect::<Option<_>>()
        .ok_or_else(bad)?;
    if stops.len() > MAX_STOPS {
        return Err(bad());
    }
    Ok(stops)
}

/// Why a plan can't be had.
#[derive(Debug, PartialEq)]
pub enum Refused {
    /// The schedules for the day haven't loaded yet.
    Loading,
    /// A day gone, or not yet published.
    NotPublished(String),
}

/// The plan for `asked`, at `now_ms`, from what `state` holds.
pub fn answer(state: &AppState, asked: &Asked, now_ms: i64) -> Result<Plan, Refused> {
    let today = calendar::trip_date(now_ms);
    if asked.date < today {
        let why = format!("Trips are planned from today ({today}) on");
        return Err(Refused::NotPublished(why));
    }
    if let Some(thru) = state.published_thru().filter(|thru| asked.date > *thru) {
        let why = format!(
            "WSF hasn't published schedules for {} yet; they run through {thru}",
            asked.date
        );
        return Err(Refused::NotPublished(why));
    }
    let mut days: Vec<(String, ScheduleDay)> = Vec::new();
    for (i, date) in asked.days().iter().enumerate() {
        match state.day_schedules(date) {
            Some(routes) => days.extend(routes),
            // Without the first day there's nothing to plan; a later one
            // not loaded or published just isn't there to take.
            None if i == 0 => return Err(Refused::Loading),
            None => {}
        }
    }
    let history = state.plan_history().unwrap_or_default();
    let refs: Vec<(&str, &ScheduleDay)> = days.iter().map(|(r, d)| (r.as_str(), d)).collect();
    let rides = plan::rides(&refs, &history.crossing_min);
    let leads = state.advice_leads();
    let lead_min = |terminal: u32, departs_ms: i64| {
        (leads.as_ref())
            .and_then(|l| l.get(&(terminal, departs_ms)).copied())
            .unwrap_or_else(|| guidance_lead_min(terminal, departs_ms))
    };
    let lateness = |ride: &Ride| history.lateness(ride);
    let held_fares = state.fares();
    let fare_cents = |from: u32, to: u32, departs_ms: i64| {
        let table = held_fares.as_ref()?.table(pacific_day(departs_ms))?;
        let quote = fares::quote(&table.get(&(from, to))?.items, &asked.party)?;
        Some(quote.cents)
    };
    let drives = |terminal: u32, start_ms: i64| Drives::built_in().from(terminal, start_ms);
    let inputs = Inputs {
        rides: &rides,
        lead_min: &lead_min,
        lateness: &lateness,
        fare_cents: &fare_cents,
        drives: &drives,
    };
    let query = Query {
        from: asked.from,
        to: asked.to,
        ready_ms: asked.ready_ms,
        mode: asked.mode,
        through: Vec::new(),
    };
    let stops: Vec<Visit> = (asked.stops.iter())
        .map(|s| Visit {
            terminal: s.terminal,
            stay_min: s.stay_min,
        })
        .collect();
    let back = asked.stay.map(|stay| match stay {
        PlanStay::AtLeast { min } => Stay::AtLeastMin(min),
        PlanStay::BackBy { ms } => Stay::BackByMs(ms),
    });
    let options: Vec<PlanOption> =
        (plan::journeys(&inputs, &query, &stops, back, asked.arrive_by_ms).into_iter())
            .map(|j| PlanOption {
                there: j.there.iter().map(|t| t.to_api()).collect(),
                stop_stays_ms: j.stop_stays_ms,
                back: j.back.map(|t| t.to_api()),
                stay_ms: j.stay_ms,
                miss_chance: j.miss_chance,
                fare_cents: j.fare_cents,
            })
            .collect();
    Ok(Plan {
        from: asked.from,
        to: asked.to,
        date: asked.date.clone(),
        today,
        published_thru: state.published_thru(),
        ready_ms: asked.ready_ms,
        arrive_by_ms: asked.arrive_by_ms,
        mode: asked.mode,
        party: asked.party.clone(),
        stops: asked.stops.clone(),
        stay: asked.stay,
        alternates: {
            let road = by_road(asked, &options, now_ms);
            (alternates(&inputs, &query, asked, &options, now_ms, road.as_ref()).into_iter())
                .chain(road)
                .collect()
        },
        options,
    })
}

/// A way's length, fare (an unknown one, no saving) and time at the
/// wheel: driving all the way outdoes a way it's no worse than on all
/// three (it can set out whenever the way does), as Anacortes to Seattle
/// by Southworth.
type RoadKey = (i64, u32, i64);

/// Driving all the way's `RoadKey`.
fn road_key(road: &PlanOption) -> RoadKey {
    let t = &road.there[0];
    let drive_ms = t.start_drive.as_ref().map_or(0, |d| d.ms);
    (
        t.arrives_ms - (t.arrive_by_ms - drive_ms),
        road.fare_cents.unwrap_or(0),
        drive_ms,
    )
}

/// A way's `RoadKey`.
fn way_key(t: &plan::Trip) -> RoadKey {
    let fare = t.fare_cents.unwrap_or(u32::MAX);
    (t.arrives_ms() - t.sets_out_ms(), fare, t.drive_ms())
}

fn outdoes(road: RoadKey, way: RoadKey) -> bool {
    road.0 <= way.0 && road.1 <= way.1 && road.2 <= way.2
}

/// Driving all the way, for a one-way trip without stops whose ends are
/// within a drive: arriving by the time asked; or setting out at the
/// time asked (or now), else as the first of `options` does, to compare.
fn by_road(asked: &Asked, options: &[PlanOption], now_ms: i64) -> Option<PlanOption> {
    if !asked.stops.is_empty() || asked.stay.is_some() {
        return None;
    }
    let drives = Drives::built_in();
    let drive_at = |start_ms| drives.all_the_way(asked.from, asked.to, start_ms);
    let (sets_out_ms, drive) = match asked.arrive_by_ms {
        // Padded for when it sets out, from a first guess at that.
        Some(by) => {
            let guess = drive_at(by)?;
            let drive = drive_at(by - guess.ms)?;
            (by - drive.ms, drive)
        }
        None => {
            let first = options.first().and_then(|o| o.there.first());
            let at = match first {
                Some(t) if !asked.after_asked && calendar::trip_date(now_ms) != asked.date => {
                    t.arrive_by_ms - t.start_drive.as_ref().map_or(0, |d| d.ms)
                }
                _ => asked.ready_ms,
            };
            (at, drive_at(at)?)
        }
    };
    let arrives_ms = sets_out_ms + drive.ms;
    Some(PlanOption {
        there: vec![PlanTrip {
            arrive_by_ms: arrives_ms,
            departs_ms: sets_out_ms,
            arrives_ms,
            start_drive: Some(PlanDrive {
                from: asked.from,
                to: asked.to,
                ms: drive.ms,
                rush: drive.rush,
                toll_cents: drive.toll_cents,
            }),
            end_drive: None,
            wait_ms: 0,
            miss_chance: None,
            fare_cents: (drive.toll_cents > 0).then_some(drive.toll_cents),
            legs: Vec::new(),
            connections: Vec::new(),
        }],
        stop_stays_ms: Vec::new(),
        back: None,
        stay_ms: None,
        miss_chance: None,
        // Its toll, if any: no ferry fare.
        fare_cents: (drive.toll_cents > 0).then_some(drive.toll_cents),
    })
}

/// Other ways than `options` (`plan::alternates`), for a one-way trip
/// without stops; setting out early too, at `now_ms` on, where the time
/// to set out was asked; none that driving all the way (`road`) outdoes.
fn alternates(
    inputs: &Inputs,
    query: &Query,
    asked: &Asked,
    options: &[PlanOption],
    now_ms: i64,
    road: Option<&PlanOption>,
) -> Vec<PlanOption> {
    if !asked.stops.is_empty() || asked.stay.is_some() {
        return Vec::new();
    }
    let taken: Vec<Vec<(u32, u32)>> = (options.iter())
        .flat_map(|o| &o.there)
        .map(|t| t.legs.iter().map(|l| (l.from, l.to)).collect())
        .collect();
    let early_from_ms = (asked.after_asked && asked.arrive_by_ms.is_none())
        .then(|| (asked.ready_ms - plan::ALTERNATE_SLACK_MS).max(now_ms));
    let road = road.map(road_key);
    let worth = |t: &plan::Trip| road.is_none_or(|r| !outdoes(r, way_key(t)));
    let found = plan::alternates(
        inputs,
        query,
        &taken,
        asked.arrive_by_ms,
        early_from_ms,
        &worth,
    );
    (found.into_iter())
        .map(|t| PlanOption {
            miss_chance: t.miss_chance,
            fare_cents: t.fare_cents,
            there: vec![t.to_api()],
            stop_stays_ms: Vec::new(),
            back: None,
            stay_ms: None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calendar::days_from_civil;
    use crate::plan::RideStop;
    use ferry_model::api::Loading;

    fn params(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        (pairs.iter())
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    /// Noon, Pacific standard time, on 2026-12-10.
    fn noon() -> i64 {
        days_from_civil(2026, 12, 10) * DAY_MS + 20 * HOUR_MS
    }

    #[test]
    fn reads_clock_times_on_the_trip_day() {
        let day = days_from_civil(2026, 12, 10);
        assert_eq!(at_clock(day, "12:00"), Some(noon()));
        // 1 AM belongs to the trip day before.
        assert_eq!(at_clock(day, "01:00"), Some(noon() + 13 * HOUR_MS));
        // Daylight time: noon is 19:00 UTC.
        let july = days_from_civil(2026, 7, 4);
        assert_eq!(at_clock(july, "12:00"), Some(july * DAY_MS + 19 * HOUR_MS));
        for bad in ["9:30", "24:00", "12:60", "noon", ""] {
            assert_eq!(at_clock(day, bad), None, "{bad}");
        }
    }

    #[test]
    fn reads_an_airport_trip() {
        let ask = |pairs: &[(&'static str, &'static str)]| parse(&params(pairs), noon());
        let airport = ask(&[("from", "4"), ("to", "1000")]).unwrap();
        assert_eq!(airport.to, SEATAC);
        // From it too, but not both ends, nor through it.
        assert_eq!(ask(&[("from", "1000"), ("to", "4")]).unwrap().from, SEATAC);
        assert!(ask(&[("from", "1000"), ("to", "1000")]).is_err());
        assert!(ask(&[("from", "4"), ("to", "1001")]).is_err());
        assert!(ask(&[("from", "1001"), ("to", "4")]).is_err());
        assert!(ask(&[("from", "4"), ("via", "1000"), ("to", "5")]).is_err());
        // A stay there of none (a drop-off: straight back) to 12 hours.
        assert!(ask(&[("from", "4"), ("to", "1000"), ("stay_min", "0")]).is_ok());
        assert!(ask(&[("from", "4"), ("to", "1000"), ("stay_min", "720")]).is_ok());
        assert!(ask(&[("from", "4"), ("to", "1000"), ("stay_min", "721")]).is_err());
        // Straight back from a terminal too.
        assert!(ask(&[("from", "4"), ("to", "5"), ("stay_min", "0")]).is_ok());
    }

    #[test]
    fn drops_ways_driving_all_the_way_outdoes() {
        // Driving 160 minutes, with a $4.50 toll.
        let m = 60_000;
        let road = PlanOption {
            there: vec![PlanTrip {
                arrive_by_ms: 760 * m,
                departs_ms: 600 * m,
                arrives_ms: 760 * m,
                start_drive: Some(PlanDrive {
                    from: 1,
                    to: 2,
                    ms: 160 * m,
                    rush: false,
                    toll_cents: 450,
                }),
                end_drive: None,
                wait_ms: 0,
                miss_chance: None,
                fare_cents: Some(450),
                legs: Vec::new(),
                connections: Vec::new(),
            }],
            stop_stays_ms: Vec::new(),
            back: None,
            stay_ms: None,
            miss_chance: None,
            fare_cents: Some(450),
        };
        let r = road_key(&road);
        assert_eq!(r, (160 * m, 450, 160 * m));
        // A ferry way taking longer, for more, driving longer: outdone.
        assert!(outdoes(r, (400 * m, 2000, 300 * m)));
        // Driving less, or quicker: not.
        assert!(!outdoes(r, (400 * m, 2000, 90 * m)));
        assert!(!outdoes(r, (150 * m, 2000, 300 * m)));
        // An unknown fare is no saving; a smaller one is.
        assert!(outdoes(r, (400 * m, u32::MAX, 300 * m)));
        assert!(!outdoes(r, (400 * m, 400, 300 * m)));
    }

    #[test]
    fn drives_all_the_way_where_it_can() {
        let ask = |pairs: &[(&'static str, &'static str)]| parse(&params(pairs), noon()).unwrap();
        let way = |asked: &Asked| {
            let o = by_road(asked, &[], noon())?;
            let t = o.there[0].clone();
            let d = t.start_drive.clone().unwrap();
            assert!(t.legs.is_empty());
            assert_eq!(
                (d.from, d.to, t.departs_ms + d.ms),
                (asked.from, asked.to, t.arrives_ms)
            );
            // No ferry fare: only a toll, if there is one.
            assert_eq!(o.fare_cents, (d.toll_cents > 0).then_some(d.toll_cents));
            Some((t.departs_ms, t.arrives_ms, d.toll_cents))
        };
        // Bremerton to SeaTac, 80 minutes free-flow: setting out at the
        // time asked, or arriving by it, padded for the day (a Saturday,
        // busy).
        let after = ask(&[
            ("from", "4"),
            ("to", "1000"),
            ("date", "2026-12-12"),
            ("after", "10:00"),
        ]);
        let (sets_out, arrives, toll) = way(&after).unwrap();
        assert_eq!(sets_out, after.ready_ms);
        assert!(
            arrives - sets_out >= 80 * 60_000,
            "{}",
            (arrives - sets_out) / 60_000
        );
        // Over the Narrows eastbound: tolled. Back from SeaTac, westbound,
        // not.
        assert_eq!(toll, crate::drives::NARROWS_TOLL_CENTS);
        let back = ask(&[("from", "1000"), ("to", "4"), ("after", "10:00")]);
        assert_eq!(way(&back).unwrap().2, 0);
        let by = ask(&[
            ("from", "4"),
            ("to", "1000"),
            ("date", "2026-12-12"),
            ("arrive_by", "14:00"),
        ]);
        assert_eq!(way(&by).unwrap().1, by.arrive_by_ms.unwrap());
        // Bremerton to Seattle, by road all the way round (tolled).
        assert!(way(&ask(&[("from", "4"), ("to", "7")])).is_some());
        // Not for a round trip, nor where the ends are too far apart.
        assert_eq!(
            way(&ask(&[("from", "4"), ("to", "1000"), ("stay_min", "60")])),
            None
        );
        // From Friday Harbor, an island: no road off it.
        assert_eq!(way(&ask(&[("from", "10"), ("to", "7")])), None);
    }

    #[test]
    fn reads_an_arrive_by() {
        let ask = |extra: &[(&'static str, &'static str)]| {
            let mut p = vec![("from", "9"), ("to", "20"), ("date", "2026-12-12")];
            p.extend_from_slice(extra);
            parse(&params(&p), noon())
        };
        let by = ask(&[("arrive_by", "10:00")]).unwrap();
        let ten = noon() + 2 * DAY_MS - 2 * HOUR_MS;
        assert_eq!(by.arrive_by_ms, Some(ten));
        assert!(by.key().contains(&format!("&arrive_by={ten}")));
        assert_ne!(by.key(), ask(&[]).unwrap().key());
        // Not before setting out, and a round trip's back by is after it.
        assert!(ask(&[("after", "10:00"), ("arrive_by", "09:00")]).is_err());
        assert!(ask(&[("arrive_by", "10:00"), ("back_by", "09:30")]).is_err());
        assert!(ask(&[("arrive_by", "10:00"), ("back_by", "18:00")]).is_ok());
        assert!(ask(&[("arrive_by", "ten")]).is_err());
        // Its day is reached: one the day after.
        let next = ask(&[("arrive_by", "2026-12-13T10:00")]).unwrap();
        assert_eq!(next.days(), ["2026-12-12", "2026-12-13"]);
    }

    #[test]
    fn reads_a_query() {
        let asked = parse(&params(&[("from", "9"), ("to", "20")]), noon()).unwrap();
        assert_eq!(asked.date, "2026-12-10");
        assert_eq!(asked.ready_ms, noon());
        let in_a_bit = parse(&params(&[("from", "9"), ("to", "20")]), noon() + 59_999);
        assert_eq!(in_a_bit.unwrap().key(), asked.key());
        assert_eq!((asked.mode, asked.stay), (Mode::Car, None));
        assert_eq!(asked.days(), ["2026-12-10", "2026-12-11"]);
        // Another day: from its start, unless said.
        let later = parse(
            &params(&[("from", "9"), ("to", "20"), ("date", "2026-12-12")]),
            noon(),
        )
        .unwrap();
        assert_eq!(later.ready_ms, noon() + 2 * DAY_MS - 9 * HOUR_MS);
        let round = params(&[
            ("from", "9"),
            ("to", "20"),
            ("after", "08:00"),
            ("stay_min", "1500"),
        ]);
        let round = parse(&round, noon()).unwrap();
        assert_eq!(round.stay, Some(PlanStay::AtLeast { min: 1500 }));
        assert_eq!(
            round.days(),
            ["2026-12-10", "2026-12-11", "2026-12-12", "2026-12-13"]
        );
        let back = params(&[("from", "9"), ("to", "20"), ("back_by", "2026-12-11T18:00")]);
        let back = parse(&back, noon()).unwrap();
        let by = noon() + DAY_MS + 6 * HOUR_MS;
        assert_eq!(back.stay, Some(PlanStay::BackBy { ms: by }));
        assert_eq!(back.days(), ["2026-12-10", "2026-12-11"]);
        let via = params(&[("from", "9"), ("to", "20"), ("via", "22:90,21")]);
        let via = parse(&via, noon()).unwrap();
        let stop = |terminal, stay_min| PlanStop { terminal, stay_min };
        assert_eq!(via.stops, [stop(22, 90), stop(21, 0)]);
        // An hour and a half's stay may run into the next day: and one more.
        assert_eq!(via.days(), ["2026-12-10", "2026-12-11", "2026-12-12"]);
        assert_ne!(via.key(), asked.key());
        // Asked alike, keyed alike.
        let again = parse(
            &params(&[("to", "20"), ("from", "9"), ("vehicle", "car")]),
            noon(),
        );
        assert_eq!(again.unwrap().key(), asked.key());
        for bad in [
            &[("from", "9")][..],
            &[("from", "9"), ("to", "9")],
            &[("from", "9"), ("to", "20"), ("date", "12/24")],
            &[("from", "9"), ("to", "20"), ("after", "9")],
            &[("from", "9"), ("to", "20"), ("mode", "walk")],
            &[("from", "9"), ("to", "20"), ("adults", "x")],
            &[("from", "9"), ("to", "20"), ("stay_min", "-1")],
            &[
                ("from", "9"),
                ("to", "20"),
                ("stay_min", "60"),
                ("back_by", "18:00"),
            ],
            &[("from", "9"), ("to", "20"), ("back_by", "11:00")],
            &[("from", "9"), ("to", "20"), ("back_by", "2026-12-20T18:00")],
            &[("from", "9"), ("to", "20"), ("via", "22:x")],
            &[("from", "9"), ("to", "20"), ("via", "20")],
            &[("from", "9"), ("to", "20"), ("via", "22,22")],
            &[("from", "9"), ("to", "20"), ("via", "1,2,3,4,5")],
        ] {
            assert!(parse(&params(bad), noon()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn judges_a_sailing_by_those_like_it() {
        let history = History {
            sailings: HashMap::from([
                (
                    (9, 22),
                    vec![
                        (720, Some(3)),
                        (730, Some(10)),
                        (740, Some(1)),
                        (800, Some(30)),
                    ],
                ),
                ((9, 0), vec![(715, None)]),
                ((9, 20), vec![(720, Some(40))]),
            ]),
            crossing_min: HashMap::new(),
        };
        let ride = Ride {
            route: "fauntleroy-vashon-southworth".into(),
            from: 9,
            departs_ms: noon(),
            stops: vec![RideStop {
                terminal: 22,
                arrives_ms: noon() + 20 * 60_000,
                estimated: false,
            }],
            vessel: "Kitsap".into(),
            loading: Loading::Both,
            notes: vec![],
        };
        let lateness = history.lateness(&ride);
        assert_eq!(lateness.late_min, [3, 10]);
        assert_eq!(lateness.cancelled, 1);
    }

    #[tokio::test]
    async fn sums_up_the_history() {
        let Some(db) = crate::db::tests::Scratch::new().await else {
            return;
        };
        // Yesterday's noon boat left 4 minutes late and took 20; one the day
        // before was cancelled; one a year ago is past counting.
        for sql in [
            "INSERT INTO trips (vessel_id, departing, arriving, scheduled_departure, left_dock, arrived_at)
             VALUES (1, 9, 22, now() - interval '1 day', now() - interval '1 day' + interval '4 minutes',
                     now() - interval '1 day' + interval '24 minutes'),
                    (1, 9, 22, now() - interval '1 year', now() - interval '1 year', NULL)",
            "INSERT INTO sailing_space (terminal_id, departs_at, destination_id, observed_at,
                 drive_up, capacity, oversold, cancelled)
             VALUES (9, now() - interval '2 days', 0, now() - interval '3 days', 10, 100, false, false),
                    (9, now() - interval '2 days', 0, now() - interval '2 days', 0, 100, false, true)",
        ] {
            sqlx::query(sql).execute(&db.pool).await.unwrap();
        }
        let history = load_history(&db.pool).await.unwrap();
        let late: Vec<Option<i32>> = (history.sailings[&(9, 22)].iter()).map(|s| s.1).collect();
        assert_eq!(late, [Some(4)]);
        assert_eq!(history.sailings[&(9, 0)].len(), 1);
        assert_eq!(history.sailings[&(9, 0)][0].1, None);
        assert_eq!(
            history.crossing_min.get(&(9, 22)).map(|m| m.round()),
            Some(20.0)
        );
        db.finish().await;
    }
}
