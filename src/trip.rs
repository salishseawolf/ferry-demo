//! Planning a trip in the finder's plan mode (docs/trip-planner.md, phase
//! 7): where from and where to, stops on the way, the choices that go with
//! them (the day, when to set out, coming back, who's going), and the ways
//! to go the server offers (`/plan`), as the details show them.

use std::borrow::Cow;

use ferry_model::api::{
    NOT_READY, Plan, PlanConnection, PlanDrive, PlanLeg, PlanOption, PlanTrip, SEATAC, Vehicle,
};

use crate::finder::Loaded;

/// A stay until asked otherwise (hours), and a time to be back by.
const STAY_HOURS: u32 = 3;
const BACK_BY: &str = "18:00";
/// The longest stay offered (hours): the server's limit; at the airport,
/// where none at all is a drop-off, less.
pub const MAX_STAY_HOURS: u32 = 72;
pub const MAX_AIRPORT_STAY_HOURS: u32 = 12;
/// The most passengers of a kind, and stops (the server's limits).
pub const MAX_PASSENGERS: u32 = 20;
pub const MAX_STOPS: usize = 4;
/// How long to stay at a stop (minutes), as offered; 0 passes through.
pub const STOP_STAYS: [(u32, &str); 11] = [
    (0, "Pass through"),
    (30, "30 min"),
    (60, "1 h"),
    (90, "1 h 30 min"),
    (120, "2 h"),
    (180, "3 h"),
    (240, "4 h"),
    (360, "6 h"),
    (480, "8 h"),
    (720, "12 h"),
    (1440, "24 h"),
];
/// The ways to go shown before "Show more".
pub const SHOWN_OPTIONS: usize = 2;
/// A chance of a miss this small reads as connections that hold.
const SMALL_CHANCE: f64 = 0.02;

/// Coming back, or not.
#[derive(Clone, Debug, PartialEq)]
pub enum Return {
    OneWay,
    /// By the first way back, no stay (dropping someone off).
    Straight,
    /// After at least so many hours.
    Stay(u32),
    /// By a time (`18:00`) on the day.
    BackBy(String),
}

/// A stop on the way, as chosen: its terminal once picked, and the
/// minutes to stay (0 passes through).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StopChoice {
    pub terminal: Option<u32>,
    pub stay_min: u32,
}

/// The choices for a trip, as the details' fields set them.
#[derive(Clone, Debug, PartialEq)]
pub struct TripForm {
    /// The terminal to set out from, and to go to, each kept while that
    /// end is the airport instead.
    pub from: Option<u32>,
    pub to: Option<u32>,
    /// Setting out from SeaTac rather than `from`, or going there rather
    /// than `to` (phase 8): one end or the other, never both.
    pub from_airport: bool,
    pub to_airport: bool,
    pub stops: Vec<StopChoice>,
    /// The trip day (`2026-12-24`); None for today.
    pub date: Option<String>,
    /// When the car can be at the first terminal (`09:30`); None for now,
    /// or another day's start.
    pub after: Option<String>,
    /// When to be at the destination by (`10:00`); None for any time.
    /// One or the other of this and `after` is set, never both.
    pub arrive_by: Option<String>,
    pub back: Return,
    pub vehicle: Vehicle,
    pub senior_driver: bool,
    pub adults: u32,
    pub seniors: u32,
    pub youth: u32,
    /// Ferries first: the first card is the way chosen at first. Without,
    /// driving all the way is, where it does best (`default_way`). Only
    /// the app's: not asked of the server, but kept in a shared link.
    pub ferries_first: bool,
}

impl Default for TripForm {
    fn default() -> Self {
        Self {
            from: None,
            to: None,
            from_airport: false,
            to_airport: false,
            stops: Vec::new(),
            date: None,
            after: None,
            arrive_by: None,
            back: Return::OneWay,
            vehicle: Vehicle::Car,
            senior_driver: false,
            adults: 0,
            seniors: 0,
            youth: 0,
            ferries_first: true,
        }
    }
}

impl TripForm {
    /// The plan's address, once there's somewhere from and somewhere to.
    /// Stops not yet picked are left out.
    pub fn url(&self) -> Option<String> {
        self.origin()?;
        self.destination()?;
        Some(format!("api/v1/plan?{}", self.query()))
    }

    /// The choices as `/plan`'s query, as far as they're made: `url`'s, or
    /// a shared link's (`share`).
    pub fn query(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        let mut add = |name: &str, value: &str| parts.push(format!("{name}={value}"));
        if let Some(from) = self.origin() {
            add("from", &from.to_string());
        }
        if let Some(to) = self.destination() {
            add("to", &to.to_string());
        }
        let via: Vec<String> = (self.stops.iter())
            .filter_map(|s| Some(format!("{}:{}", s.terminal?, s.stay_min)))
            .collect();
        if !via.is_empty() {
            add("via", &via.join(","));
        }
        if let Some(date) = &self.date {
            add("date", date);
        }
        if let Some(after) = &self.after {
            add("after", after);
        }
        if let Some(by) = &self.arrive_by {
            add("arrive_by", by);
        }
        match &self.back {
            Return::OneWay => {}
            Return::Straight => add("stay_min", "0"),
            Return::Stay(hours) => add("stay_min", &(hours * 60).to_string()),
            Return::BackBy(clock) => add("back_by", clock),
        }
        match self.vehicle {
            Vehicle::Car => {}
            Vehicle::SmallCar => add("vehicle", "small_car"),
            Vehicle::Motorcycle => add("vehicle", "motorcycle"),
        }
        if self.senior_driver {
            add("senior_driver", "true");
        }
        for (name, n) in [
            ("adults", self.adults),
            ("seniors", self.seniors),
            ("youth", self.youth),
        ] {
            if n > 0 {
                add(name, &n.to_string());
            }
        }
        parts.join("&")
    }

    /// The choices from a query as `query` writes it; what isn't one is
    /// left out.
    pub fn from_query(query: &str) -> Self {
        let mut form = Self::default();
        let pairs: Vec<(String, String)> = (query.split('&'))
            .filter_map(|pair| {
                let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
                Some((decode(name)?, decode(value)?))
            })
            .collect();
        let get = |name: &str| {
            pairs
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, v)| v.as_str())
        };
        match get("from") {
            Some(from) if from == SEATAC.to_string() => {
                form.set("from_airport", "");
            }
            Some(from) => {
                form.set("from", from);
            }
            None => {}
        }
        match get("to") {
            Some(to) if to == SEATAC.to_string() => {
                form.set("to_airport", "");
            }
            Some(to) => {
                form.set("to", to);
            }
            None => {}
        }
        for (i, stop) in get("via").unwrap_or_default().split(',').enumerate() {
            let (terminal, stay) = stop.split_once(':').unwrap_or((stop, "0"));
            if terminal.is_empty() || i >= MAX_STOPS {
                continue;
            }
            form.set("add_stop", "");
            let at = form.stops.len() - 1;
            form.set(&format!("stop:{at}"), terminal);
            form.set(&format!("stay:{at}"), stay);
        }
        for name in [
            "date",
            "after",
            "arrive_by",
            "vehicle",
            "senior_driver",
            "ferries_first",
        ] {
            if let Some(value) = get(name) {
                form.set(name, value);
            }
        }
        if let Some(min) = get("stay_min").and_then(|m| m.parse::<u32>().ok()) {
            if min == 0 {
                form.set("return", "straight");
            } else {
                form.set("return", "stay");
                form.set("stay_hours", &(min / 60).to_string());
            }
        } else if let Some(by) = get("back_by") {
            form.set("return", "back_by");
            form.set("back_by", by);
        }
        for name in ["adults", "seniors", "youth"] {
            if let Some(n) = get(name) {
                form.set(name, n);
            }
        }
        form
    }

    /// The link fragment to share the choices (`#trip?…`), and planned,
    /// the plan for them, with the way to go chosen if one was.
    pub fn share(&self, shared: Shared) -> String {
        let mut fragment = format!("trip?{}", self.query());
        if !self.ferries_first {
            fragment += "&ferries_first=false";
        }
        match shared {
            Shared::Choices => {}
            Shared::Plan => fragment += "&plan=1",
            Shared::Way(way) => fragment += &format!("&plan=1&way={way}"),
        }
        fragment
    }

    /// Where the trip starts: the terminal chosen, or SeaTac.
    pub fn origin(&self) -> Option<u32> {
        if self.from_airport {
            Some(SEATAC)
        } else {
            self.from
        }
    }

    /// Where the trip ends: the terminal chosen, or SeaTac.
    pub fn destination(&self) -> Option<u32> {
        if self.to_airport {
            Some(SEATAC)
        } else {
            self.to
        }
    }

    /// The longest stay offered at the end, and the shortest (hours).
    pub fn stay_hours_range(&self) -> (u32, u32) {
        if self.to_airport {
            (1, MAX_AIRPORT_STAY_HOURS)
        } else {
            (1, MAX_STAY_HOURS)
        }
    }

    /// The trip as a heading: "Fauntleroy → Vashon Island → Southworth",
    /// the ends not yet picked left as "…".
    pub fn title(&self, name: &dyn Fn(u32) -> String) -> String {
        if self.origin().is_none() && self.destination().is_none() {
            return "Plan a trip".into();
        }
        let named = |t: Option<u32>| t.map_or_else(|| "…".to_string(), name);
        let stops = self.stops.iter().filter_map(|s| s.terminal).map(name);
        let all: Vec<String> = std::iter::once(named(self.origin()))
            .chain(stops)
            .chain([named(self.destination())])
            .collect();
        all.join(" → ")
    }

    /// The field named `name` (its `data-plan`, or a button's
    /// `data-plan-action`) changed to `value`; says whether that changed
    /// the trip. A value that isn't one is ignored.
    pub fn set(&mut self, name: &str, value: &str) -> bool {
        let was = self.clone();
        let clock = |v: &str| {
            let ok = v.len() == 5 && v.as_bytes()[2] == b':';
            ok.then(|| v.to_string())
        };
        let count = |v: &str| v.parse::<u32>().ok().map(|n| n.min(MAX_PASSENGERS));
        let terminal = |v: &str| v.parse::<u32>().ok();
        let (field, index) = match name.split_once(':') {
            Some((field, i)) => (field, i.parse::<usize>().ok()),
            None => (name, None),
        };
        match (field, index) {
            ("from", _) => self.from = terminal(value),
            ("to", _) => self.to = terminal(value),
            ("stop", Some(i)) => {
                if let Some(stop) = self.stops.get_mut(i) {
                    stop.terminal = terminal(value);
                }
            }
            ("stay", Some(i)) => {
                let stay = value.parse::<u32>().ok();
                if let (Some(stop), Some(stay)) = (self.stops.get_mut(i), stay) {
                    stop.stay_min = stay;
                }
            }
            ("add_stop", _) if self.stops.len() < MAX_STOPS => {
                self.stops.push(StopChoice::default())
            }
            ("remove_stop", Some(i)) if i < self.stops.len() => {
                self.stops.remove(i);
            }
            // The ends, the airport included, the other way round.
            ("swap", _) => {
                std::mem::swap(&mut self.from, &mut self.to);
                std::mem::swap(&mut self.from_airport, &mut self.to_airport);
                self.stops.reverse();
            }
            // The airport at one end or the other, never both.
            ("from_airport", _) => {
                self.from_airport = true;
                self.to_airport = false;
            }
            ("to_airport", _) => {
                self.to_airport = true;
                self.from_airport = false;
            }
            ("from_terminal", _) => self.from_airport = false,
            ("to_terminal", _) => self.to_airport = false,
            ("date", _) => self.date = Some(value.to_string()).filter(|d| !d.is_empty()),
            // One or the other: a time at the start, or at the destination.
            ("after", _) => {
                self.after = clock(value);
                if self.after.is_some() {
                    self.arrive_by = None;
                }
            }
            ("arrive_by", _) => {
                self.arrive_by = clock(value);
                if self.arrive_by.is_some() {
                    self.after = None;
                }
            }
            ("return", _) => {
                self.back = match value {
                    "straight" => Return::Straight,
                    "stay" => Return::Stay(STAY_HOURS),
                    "back_by" => Return::BackBy(BACK_BY.to_string()),
                    _ => Return::OneWay,
                }
            }
            ("stay_hours", _) => {
                let (least, most) = self.stay_hours_range();
                if let Some(h) = value.parse::<u32>().ok().filter(|h| *h >= least) {
                    self.back = Return::Stay(h.min(most));
                }
            }
            ("back_by", _) => {
                if let Some(c) = clock(value) {
                    self.back = Return::BackBy(c);
                }
            }
            // A time as typed ("930", "9:30p", "21:30"; empty clears it
            // but for back by), and AM or PM flipped by its flap.
            (part, _) if part.ends_with("_text") => {
                let time = part.trim_end_matches("_text");
                let pm = self.time_parts(time).is_some_and(|(.., pm)| pm);
                match read_time(value, pm) {
                    Some(clock) => {
                        self.set(time, &clock);
                    }
                    None if value.trim().is_empty() && time != "back_by" => {
                        self.set(time, "");
                    }
                    None => {}
                }
            }
            (part, _) if part.ends_with("_ampm") => {
                let time = part.trim_end_matches("_ampm");
                if let Some((hour, minute, pm)) = self.time_parts(time) {
                    self.set(time, &twenty_four(hour, minute, !pm));
                }
            }
            // The time moved to the other end: at the start, or at the
            // destination.
            ("swap_times", _) => {
                if let Some(after) = self.after.take() {
                    self.arrive_by = Some(after);
                } else if let Some(by) = self.arrive_by.take() {
                    self.after = Some(by);
                }
            }
            ("vehicle", _) => {
                self.vehicle = match value {
                    "small_car" => Vehicle::SmallCar,
                    "motorcycle" => Vehicle::Motorcycle,
                    _ => Vehicle::Car,
                }
            }
            ("senior_driver", _) => self.senior_driver = value == "true",
            ("ferries_first", _) => self.ferries_first = value != "false",
            ("adults", _) => self.adults = count(value).unwrap_or(self.adults),
            ("seniors", _) => self.seniors = count(value).unwrap_or(self.seniors),
            ("youth", _) => self.youth = count(value).unwrap_or(self.youth),
            _ => {}
        }
        // A stay at the end within what's offered there.
        let (least, most) = self.stay_hours_range();
        if let Return::Stay(h) = &mut self.back {
            *h = (*h).clamp(least, most);
        }
        *self != was
    }

    /// Time `name` (`after`, `arrive_by`, `back_by`) as its fields show it:
    /// the hour 1 to 12, the minute, and whether PM; None if it isn't set.
    pub fn time_parts(&self, name: &str) -> Option<(u32, u32, bool)> {
        let clock = match name {
            "after" => self.after.as_deref(),
            "arrive_by" => self.arrive_by.as_deref(),
            "back_by" => match &self.back {
                Return::BackBy(clock) => Some(clock.as_str()),
                _ => None,
            },
            _ => None,
        }?;
        let (h, m) = clock.split_once(':')?;
        let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
        Some((if h % 12 == 0 { 12 } else { h % 12 }, m, h >= 12))
    }

    /// Time `name` as its field shows it: "9:30", or empty.
    pub fn time_text(&self, name: &str) -> String {
        self.time_parts(name)
            .map_or_else(String::new, |(h, m, _)| format!("{h}:{m:02}"))
    }

    /// The terminal chosen in field `name` (`from`, `to`, `stop:1`).
    pub fn terminal(&self, name: &str) -> Option<u32> {
        match name.split_once(':') {
            Some(("stop", i)) => self.stops.get(i.parse::<usize>().ok()?)?.terminal,
            _ if name == "from" => self.from,
            _ if name == "to" => self.to,
            _ => None,
        }
    }

    /// A terminal picked on the map while planning: where from, if that's
    /// not chosen yet, or else where to, if that's not (an end at the
    /// airport left be). Says whether it was taken.
    pub fn pick(&mut self, terminal: u32) -> bool {
        let slot = if self.from.is_none() && !self.from_airport {
            &mut self.from
        } else if self.to.is_none() && !self.to_airport && self.from != Some(terminal) {
            &mut self.to
        } else {
            return false;
        };
        *slot = Some(terminal);
        true
    }
}

/// What a shared trip's link has of its plan: none, just the choices; the
/// plan, its way to go chosen as at first (`default_way`); or a way to go
/// someone chose.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shared {
    Choices,
    Plan,
    Way(usize),
}

/// A shared trip's link fragment (`TripForm::share`, with or without its
/// `#`): the choices, and what it has of the plan.
pub fn shared(fragment: &str) -> Option<(TripForm, Shared)> {
    let query = fragment.trim_start_matches('#').strip_prefix("trip?")?;
    let form = TripForm::from_query(query);
    let value =
        |name: &str| (query.split('&')).find_map(|pair| pair.strip_prefix(name)?.strip_prefix('='));
    let planned = value("plan") == Some("1");
    let way = value("way").and_then(|w| w.parse().ok());
    let shared = match (planned, way) {
        (false, _) => Shared::Choices,
        (true, None) => Shared::Plan,
        (true, Some(way)) => Shared::Way(way),
    };
    Some((form, shared))
}

/// `%`-escapes undone (a link may come back with its `:` and `,` escaped);
/// None for a broken one.
fn decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// A trip's details: the choices, and the ways to go, one chosen (lit on
/// the map).
#[derive(Clone, Debug, PartialEq)]
pub struct PlanView {
    pub form: TripForm,
    /// The terminals to choose from, by name.
    pub terminals: Vec<(u32, String)>,
    /// The days that can be asked for, once known.
    pub first_date: Option<String>,
    pub last_date: Option<String>,
    /// Who's going, in a line, and whether that's other than a car with
    /// its driver (its fields then stay open).
    pub party: String,
    pub party_changed: bool,
    /// Whether there's a trip to plan (somewhere from and somewhere to):
    /// the Plan button works then.
    pub can_plan: bool,
    /// Planned for the choices as they stand: a link shares the plan,
    /// not only the choices.
    pub planned: bool,
    /// Still finding, nothing found, or why not.
    pub status: String,
    pub options: Vec<OptionView>,
    /// Other ways, by other ferries (each with `via`).
    pub alternates: Vec<OptionView>,
    /// The way chosen: of `options`, then of `alternates` after them.
    pub chosen: usize,
}

/// What's known before any plan: the terminals to choose from, by name;
/// today's trip day; the last day published, from a plan fetched before;
/// and why the plan asked for didn't come, the server's message, if it
/// said.
pub struct Known {
    pub terminals: Vec<(u32, String)>,
    pub today: Option<String>,
    pub published_thru: Option<String>,
    pub why_missing: Option<String>,
}

/// One way to go, as listed.
#[derive(Clone, Debug, PartialEq)]
pub struct OptionView {
    /// "By Bainbridge Island": for another way, the terminals it goes by.
    pub via: Option<String>,
    /// When it sets out and arrives at the destination, each with the day
    /// where it's not the one before ("Thu, 9:40 AM"); and as one line,
    /// "8:15 AM → 9:50 AM".
    pub sets_out: String,
    pub arrives: String,
    pub heading: String,
    /// A round trip's: home again.
    pub home: Option<String>,
    /// A round trip's three times, in turn, each with its tier (1 the
    /// most prominent): in line at the first terminal (2), at the
    /// destination (1), and back home (3).
    pub marks: Vec<TimeMark>,
    /// "$33.25", if known; and from setting out to arriving at the
    /// destination, "1 h 25 min".
    pub fare: Option<String>,
    pub duration: String,
    /// "2 ferries · 1 drive · $33.25", for those who can't see the
    /// timeline.
    pub summary: String,
    /// The way that costs least of all those shown (ties share it), where
    /// not all cost the same; by road alone, its toll or nothing.
    pub cheapest: bool,
    /// The ferry way that costs least, where driving is cheapest of all
    /// (and the ferry ways don't all cost the same).
    pub cheapest_ferry: bool,
    /// Another way that arrives after the time asked (offered only when
    /// none is on time): by how much, "10 min late".
    pub late: Option<String>,
    /// Another way that sets out before the time asked (offered only
    /// when the time was asked): by how much, "20 min early".
    pub early: Option<String>,
    /// What it does best of the ways shown ("Quickest", "Less driving"),
    /// from its `stats` (see `badges`).
    pub badges: Vec<&'static str>,
    pub stats: WayStats,
    /// The chance of a missed connection, in words, where it's not small.
    pub risk: Option<String>,
    pub risky: bool,
    /// Its time from setting out to the end, in turn: each ferry, drive,
    /// wait and stay.
    pub timeline: Vec<Span>,
    /// The way there, its stops included.
    pub out: Vec<Step>,
    /// "3 h 45 min at Vashon Island", then the way back.
    pub stay: Option<String>,
    pub back: Vec<Step>,
}

/// What a way's badges are judged by: from setting out to arriving at the
/// destination, time driving and waiting (in line and ashore between
/// boats), ferries, changes of boat, and the chance of missing one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WayStats {
    pub span_ms: i64,
    pub drive_ms: i64,
    pub wait_ms: i64,
    pub ferries: usize,
    pub changes: usize,
    pub miss_chance: Option<f64>,
}

/// A count a badge goes to the least of, and by how much a way must beat
/// another to earn it, and may miss the least by and still share it.
type Count = fn(&WayStats) -> i64;
const BADGE_MARGIN_MS: i64 = 10 * 60_000;
const BADGE_TIE_MS: i64 = 5 * 60_000;

/// The badges each way earns among `ways`, in turn: for each count, those
/// best on it, where not every way is as good. Times count as told on the
/// cards: a way must beat another by `BADGE_MARGIN_MS`, and those within
/// `BADGE_TIE_MS` of the best share it. A badge for being surest of
/// its connections is only among ways with a change of boat and a record.
pub fn badges(ways: &[WayStats]) -> Vec<Vec<&'static str>> {
    let mut out = vec![Vec::new(); ways.len()];
    if ways.len() < 2 {
        return out;
    }
    // Each badge, its count, and its margin and tie (in the count's units).
    let counts: [(&'static str, Count, i64, i64); 4] = [
        ("Quickest", |w| w.span_ms, BADGE_MARGIN_MS, BADGE_TIE_MS),
        ("Fewest ferries", |w| w.ferries as i64, 1, 0),
        (
            "Less driving",
            |w| w.drive_ms,
            BADGE_MARGIN_MS,
            BADGE_TIE_MS,
        ),
        ("Less waiting", |w| w.wait_ms, BADGE_MARGIN_MS, BADGE_TIE_MS),
    ];
    for (badge, count, margin, tie) in counts {
        let values: Vec<i64> = ways.iter().map(count).collect();
        let (Some(&least), Some(&most)) = (values.iter().min(), values.iter().max()) else {
            continue;
        };
        if most - least >= margin {
            for (i, v) in values.iter().enumerate() {
                if *v - least <= tie {
                    out[i].push(badge);
                }
            }
        }
    }
    // In whole tenths of a percent, so near-equal chances are equal.
    let surety: Vec<Option<i64>> = (ways.iter())
        .map(|w| (w.changes > 0).then_some(w.miss_chance).flatten())
        .map(|p| p.map(|p| (p * 1000.0).round() as i64))
        .collect();
    let judged: Vec<i64> = surety.iter().flatten().copied().collect();
    if judged.len() >= 2 && judged.iter().min() < judged.iter().max() {
        let least = judged.iter().min().copied();
        for (i, p) in surety.iter().enumerate() {
            if *p == least {
                out[i].push("Surest connection");
            }
        }
    }
    out
}

/// A time on a card: what it's of ("Be at Fauntleroy"), when, and its
/// tier, 1 the most prominent.
#[derive(Clone, Debug, PartialEq)]
pub struct TimeMark {
    pub label: String,
    pub time: String,
    pub tier: u8,
}

/// A stretch of a way's time, for its timeline: what, from when to when
/// (ms), and in words ("8:15 AM Fauntleroy → Vashon Island").
#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    pub kind: SpanKind,
    pub from_ms: i64,
    pub to_ms: i64,
    pub label: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpanKind {
    Ferry,
    Drive,
    /// In line, or ashore between boats.
    Wait,
    /// At a stop on the way, or at the far end of a round trip.
    Stay,
}

/// A line of a way to go.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub kind: StepKind,
    pub text: String,
    /// Smaller print: footnotes, and what to know.
    pub details: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepKind {
    /// Be in line at the first terminal.
    Start,
    Ferry,
    /// Change boats.
    Change,
    /// Drive to another terminal between boats.
    Drive,
    /// Time at a stop on the way.
    Stop,
    /// At the destination, or home again.
    Arrive,
}

/// How to write what the details show: a terminal's name, a time ("5:03
/// PM"), and a day ("Dec 10").
pub struct Words<'a> {
    pub name: &'a dyn Fn(u32) -> String,
    pub clock: &'a dyn Fn(f64) -> String,
    pub day: &'a dyn Fn(f64) -> String,
}

/// The details for a trip: its plan as fetched, or None until the Plan
/// button asks for one for the choices as they stand.
pub fn view(
    form: &TripForm,
    known: Known,
    chosen: usize,
    plan: Option<Loaded<Plan>>,
    words: &Words,
) -> PlanView {
    let mut view = PlanView {
        form: form.clone(),
        terminals: known.terminals,
        first_date: known.today,
        last_date: known.published_thru,
        party: party(form),
        party_changed: party(form) != party(&TripForm::default()),
        can_plan: form.url().is_some(),
        planned: plan.is_some(),
        status: String::new(),
        options: Vec::new(),
        alternates: Vec::new(),
        chosen,
    };
    if !view.can_plan {
        view.status = "Choose where from and where to, then Plan.".into();
        return view;
    }
    let Some(plan) = plan else {
        view.status = "Press Plan to find ways to go.".into();
        return view;
    };
    match plan {
        Loaded::Pending => view.status = "Finding ways to go…".into(),
        Loaded::Missing => {
            view.status = match known.why_missing.as_deref() {
                // Asked again shortly (see App::receive_fetches).
                Some(NOT_READY) => "Still loading the schedules for that day: trying again…".into(),
                Some(why) if !why.starts_with("HTTP") => format!("No plan for this: {why}."),
                _ => "No plan for this: the server didn't answer. Press Plan to try again.".into(),
            };
        }
        Loaded::Here(plan) => {
            let plan = &*arranged(plan, form);
            view.first_date = Some(plan.today.clone());
            view.last_date = plan.published_thru.clone();
            let asked_day = (words.day)(plan.ready_ms as f64);
            view.options = (plan.options.iter())
                .map(|o| OptionView {
                    // Driving first (`arranged`) says so.
                    via: by_road(o).then(|| "By road".to_string()),
                    ..option(o, &(words.name)(plan.to), &asked_day, words)
                })
                .collect();
            view.alternates = (plan.alternates.iter())
                .map(|o| OptionView {
                    via: via(o, plan, words),
                    ..option(o, &(words.name)(plan.to), &asked_day, words)
                })
                .collect();
            // The way that costs least of all those shown; and where
            // that's driving, the ferry way that costs least too.
            let ways: Vec<&PlanOption> = plan.options.iter().chain(&plan.alternates).collect();
            let cheapest = least_of(&ways);
            let road_cheapest = (ways.iter().zip(&cheapest)).any(|(o, &c)| c && by_road(o));
            let ferries: Vec<&PlanOption> = ways.iter().copied().filter(|o| !by_road(o)).collect();
            let mut cheapest_ferry = least_of(&ferries).into_iter();
            let views = view.options.iter_mut().chain(view.alternates.iter_mut());
            for ((view, way), cheapest) in views.zip(&ways).zip(cheapest) {
                view.cheapest = cheapest;
                if !by_road(way) {
                    let least = cheapest_ferry.next().unwrap_or(false);
                    view.cheapest_ferry = road_cheapest && least;
                }
            }
            for (view, other) in view.alternates.iter_mut().zip(&plan.alternates) {
                // After the time asked: by how much.
                let arrives_ms = other.there.last().map(|t| t.arrives_ms);
                if let (Some(by), Some(at)) = (plan.arrive_by_ms, arrives_ms) {
                    view.late = (at > by).then(|| format!("{} late", duration(at - by)));
                }
                // Before the time asked to set out: by how much.
                let sets_out = other.there.first().map(sets_out_ms);
                if let (None, Some(at)) = (plan.arrive_by_ms, sets_out) {
                    let ready_ms = plan.ready_ms;
                    view.early =
                        (at < ready_ms).then(|| format!("{} early", duration(ready_ms - at)));
                }
            }
            // What each way does best of all those shown.
            let stats: Vec<WayStats> = (view.options.iter().chain(&view.alternates))
                .map(|o| o.stats.clone())
                .collect();
            let earned = badges(&stats);
            for (way, badges) in
                (view.options.iter_mut().chain(view.alternates.iter_mut())).zip(earned)
            {
                way.badges = badges;
            }
            let ways = view.options.len() + view.alternates.len();
            view.chosen = chosen.min(ways.saturating_sub(1));
            if view.options.is_empty() {
                view.status = match (&form.back, &form.arrive_by) {
                    (Return::OneWay, None) => "No way by car from the time asked on this day.",
                    (Return::OneWay, Some(_)) => {
                        "No way by car that arrives by the time asked: try a later time."
                    }
                    _ => {
                        "No way there and back by car from the time asked: try a shorter \
                         stay or another time."
                    }
                }
                .into();
            }
        }
    }
    view
}

/// The terminals to suggest for what's typed in a terminal field, best
/// first by the finder's fuzzy match; with nothing typed, every one in
/// the order given (by name).
pub fn suggest<'a>(typed: &str, terminals: &'a [(u32, String)]) -> Vec<&'a (u32, String)> {
    if typed.trim().is_empty() {
        return terminals.iter().collect();
    }
    let names = terminals.iter().map(|(_, name)| name.as_str());
    (crate::search::best(typed, names, terminals.len()).into_iter())
        .map(|i| &terminals[i])
        .collect()
}

/// The terminal named `typed` exactly, case and spaces at the ends aside.
pub fn named(typed: &str, terminals: &[(u32, String)]) -> Option<u32> {
    let typed = typed.trim();
    (terminals.iter())
        .find(|(_, name)| name.trim().eq_ignore_ascii_case(typed))
        .map(|&(id, _)| id)
}

/// A time as typed, as a clock time (`21:30`): "9", "930", "9:30",
/// "0930", with "a", "am", "p" or "pm" after it, or 13 to 23 for an hour
/// after noon (and 12 for noon); otherwise AM or PM as `pm`. None if it
/// isn't one.
pub fn read_time(text: &str, pm: bool) -> Option<String> {
    let text: String = text.to_ascii_lowercase().split_whitespace().collect();
    let (digits, said) = if let Some(t) = text.strip_suffix("pm").or(text.strip_suffix('p')) {
        (t, Some(true))
    } else if let Some(t) = text.strip_suffix("am").or(text.strip_suffix('a')) {
        (t, Some(false))
    } else {
        (text.as_str(), None)
    };
    let (h, m) = match digits.split_once(':') {
        Some((h, m)) if m.len() == 2 => (h, m),
        Some(_) => return None,
        None => match digits.len() {
            1 | 2 => (digits, "0"),
            3 => digits.split_at(1),
            4 => digits.split_at(2),
            _ => return None,
        },
    };
    let all_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !all_digits(h) || !all_digits(m) {
        return None;
    }
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    if m > 59 || h > 23 || (said.is_some() && !(1..=12).contains(&h)) {
        return None;
    }
    let (hour, pm) = match (h, said) {
        (0, _) => (12, false),
        (13.., _) => (h - 12, true),
        (12, None) => (12, true),
        (_, Some(said)) => (h, said),
        (_, None) => (h, pm),
    };
    Some(twenty_four(hour, m, pm))
}

/// `hour` (1 to 12) and `minute`, AM or PM, as a clock time (`21:05`).
fn twenty_four(hour: u32, minute: u32, pm: bool) -> String {
    format!("{:02}:{minute:02}", hour % 12 + if pm { 12 } else { 0 })
}

/// "By Bainbridge Island", "By Southworth and Fauntleroy": the terminals
/// a way goes by, but its ends; or "By road", with no ferry.
fn via(o: &PlanOption, plan: &Plan, words: &Words) -> Option<String> {
    if o.there.iter().all(|t| t.legs.is_empty()) {
        return Some("By road".into());
    }
    let mut by: Vec<u32> = Vec::new();
    for leg in o.there.iter().flat_map(|t| &t.legs) {
        for t in [leg.from, leg.to] {
            if t != plan.from && t != plan.to && !by.contains(&t) {
                by.push(t);
            }
        }
    }
    let names: Vec<String> = by.into_iter().map(|t| (words.name)(t)).collect();
    let (last, rest) = names.split_last()?;
    Some(match rest {
        [] => format!("By {last}"),
        _ => format!("By {} and {last}", rest.join(", ")),
    })
}

/// `plan` as its ways are listed for `form`: as the server gave them; or
/// without ferries first, driving all the way moved to the front of the
/// cards (so chosen at first) where it does best of the ways on time (not
/// those leaving early or arriving late): arriving soonest, or by an
/// arrive-by, setting out last.
pub fn arranged<'a>(plan: &'a Plan, form: &TripForm) -> Cow<'a, Plan> {
    let road = plan.alternates.iter().position(by_road);
    let (Some(road), false) = (road, form.ferries_first) else {
        return Cow::Borrowed(plan);
    };
    // Better first: arriving sooner, or setting out later.
    let rank = |o: &PlanOption| {
        let (first, last) = (o.there.first(), o.there.last());
        let sets_out = first.map_or(0, sets_out_ms);
        let arrives = last.map_or(i64::MAX, |t| t.arrives_ms);
        match plan.arrive_by_ms {
            None => (arrives, -sets_out),
            Some(_) => (-sets_out, arrives),
        }
    };
    let on_time = |o: &PlanOption| {
        let (first, last) = (o.there.first(), o.there.last());
        match plan.arrive_by_ms {
            None => first.is_some_and(|t| sets_out_ms(t) >= plan.ready_ms),
            Some(by) => last.is_some_and(|t| t.arrives_ms <= by),
        }
    };
    let ways = plan.options.iter().chain(&plan.alternates);
    let best = ways.filter(|o| on_time(o)).map(rank).min();
    if best != Some(rank(&plan.alternates[road])) {
        return Cow::Borrowed(plan);
    }
    let mut plan = plan.clone();
    let way = plan.alternates.remove(road);
    plan.options.insert(0, way);
    Cow::Owned(plan)
}

/// Of `ways`, those that cost least, where they don't all cost the same:
/// a way's fare, or by road alone its toll (or nothing); an unknown fare
/// is never least.
fn least_of(ways: &[&PlanOption]) -> Vec<bool> {
    let cost = |o: &PlanOption| o.fare_cents.or(by_road(o).then_some(0));
    let least = ways.iter().filter_map(|o| cost(o)).min();
    let most = ways.iter().map(|o| cost(o).unwrap_or(u32::MAX)).max();
    (ways.iter())
        .map(|o| least < most && cost(o).is_some() && cost(o) == least)
        .collect()
}

/// Whether way `o` drives all the way, with no ferry.
fn by_road(o: &PlanOption) -> bool {
    o.there.iter().all(|t| t.legs.is_empty())
}

/// Way `i` of a plan: of its options, then of its other ways.
fn option_at(plan: &Plan, i: usize) -> Option<&PlanOption> {
    (plan.options.iter().chain(&plan.alternates))
        .nth(i)
        .or(plan.options.first())
}

/// The terminal pairs to light on the map for option `chosen`: each
/// leg's, there and back.
pub fn lit_pairs(plan: &Plan, chosen: usize) -> Vec<(u32, u32)> {
    let Some(option) = option_at(plan, chosen) else {
        return vec![(plan.from, plan.to)];
    };
    let trips = option.there.iter().chain(&option.back);
    trips
        .flat_map(|t| &t.legs)
        .map(|l| (l.from, l.to))
        .collect()
}

/// The drives to light on the map for option `chosen`, each by its ends:
/// between boats, and to or from the airport.
pub fn lit_drives(plan: &Plan, chosen: usize) -> Vec<(u32, u32)> {
    let Some(option) = option_at(plan, chosen) else {
        return Vec::new();
    };
    let trips = option.there.iter().chain(&option.back);
    trips
        .flat_map(|t| {
            let between = t.connections.iter().filter_map(|c| c.drive.as_ref());
            t.start_drive.iter().chain(between).chain(&t.end_drive)
        })
        .map(|d| (d.from, d.to))
        .collect()
}

/// Who's going: "Car, under 22 ft, and driver", "Motorcycle and senior
/// driver, 2 adults".
fn party(form: &TripForm) -> String {
    let vehicle = match form.vehicle {
        Vehicle::Car => "Car, under 22 ft,",
        Vehicle::SmallCar => "Car, under 14 ft,",
        Vehicle::Motorcycle => "Motorcycle",
    };
    let driver = if form.senior_driver {
        "senior driver"
    } else {
        "driver"
    };
    let mut parts = vec![format!("{vehicle} and {driver}")];
    for (n, one, many) in [
        (form.adults, "adult", "adults"),
        (form.seniors, "senior", "seniors"),
        (form.youth, "youth", "youth"),
    ] {
        if n > 0 {
            parts.push(format!("{n} {}", if n == 1 { one } else { many }));
        }
    }
    parts.join(", ")
}

/// Way to go `o`, to terminal `to`, asked for on the day `asked_day`.
fn option(o: &PlanOption, to: &str, asked_day: &str, words: &Words) -> OptionView {
    // The day with a time where it's not the day before it.
    let when = |ms: i64, after: &str| {
        let day = (words.day)(ms as f64);
        let time = (words.clock)(ms as f64);
        if day == after {
            time
        } else {
            format!("{day}, {time}")
        }
    };
    let trips: Vec<&PlanTrip> = o.there.iter().chain(&o.back).collect();
    let ferries: usize = trips.iter().map(|t| t.legs.len()).sum();
    let mut summary = vec![match ferries {
        0 => "No ferry".to_string(),
        1 => "1 ferry".to_string(),
        n => format!("{n} ferries"),
    }];
    // Between boats, and to or from the airport.
    let drives: usize = (trips.iter())
        .map(|t| {
            let between = t.connections.iter().filter(|c| c.drive.is_some()).count();
            between + usize::from(t.start_drive.is_some()) + usize::from(t.end_drive.is_some())
        })
        .sum();
    match drives {
        0 => {}
        1 => summary.push("1 drive".into()),
        n => summary.push(format!("{n} drives")),
    }
    // By road alone, no ferry fare: only a toll, if any.
    let fare = match (ferries, o.fare_cents) {
        (0, None) => Some("No ferry".to_string()),
        (_, cents) => cents.map(dollars),
    };
    match (ferries, &fare) {
        (0, Some(toll)) if o.fare_cents.is_some() => summary.push(format!("{toll} toll")),
        (0, _) => {}
        (_, fare) => summary.push(fare.clone().unwrap_or_else(|| "fare unknown".into())),
    }
    let risky = o.miss_chance.is_some_and(|p| p >= SMALL_CHANCE);
    let risk = (o.miss_chance)
        .filter(|_| risky)
        .map(|p| format!("About 1 in {:.0} chance of missing a connection", 1.0 / p));
    let first = &o.there[0];
    let there_end = &o.there[o.there.len() - 1];
    let mut out = Vec::new();
    for (i, part) in o.there.iter().enumerate() {
        out.extend(steps(part, i == 0, words));
        if let Some(stay_ms) = o.stop_stays_ms.get(i) {
            let at = (words.name)(part.legs[part.legs.len() - 1].to);
            out.push(Step {
                kind: StepKind::Stop,
                text: format!("{} at {at}", duration(*stay_ms)),
                details: Vec::new(),
            });
        }
    }
    let arrive = |at: &str, ms: i64| Step {
        kind: StepKind::Arrive,
        text: format!("At {at} {}", (words.clock)(ms as f64)),
        details: Vec::new(),
    };
    // Where a trip ends: off its last boat, or driven on (or by road
    // alone, driven there).
    let end = |t: &PlanTrip| {
        let at = (t.end_drive.as_ref().map(|d| d.to))
            .or(t.legs.last().map(|l| l.to))
            .or(t.start_drive.as_ref().map(|d| d.to));
        at.map_or_else(String::new, words.name)
    };
    out.push(arrive(&end(there_end), there_end.arrives_ms));
    let mut back = (o.back.as_ref()).map_or_else(Vec::new, |b| steps(b, true, words));
    if let Some(b) = &o.back {
        back.push(arrive(&end(b), b.arrives_ms));
    }
    // It starts with its first boat, or with a drive to it, on leaving.
    let starts_ms = match first.start_drive {
        Some(_) => sets_out_ms(first),
        None => first.departs_ms,
    };
    let sets_out = when(starts_ms, asked_day);
    let arrives = when(there_end.arrives_ms, &(words.day)(starts_ms as f64));
    let timeline_spans = timeline(o, words);
    let stats = way_stats(o, starts_ms, there_end.arrives_ms, &timeline_spans);
    // A round trip's: in line at the first terminal (or leaving the
    // airport), at the destination, and home again.
    let marks = match &o.back {
        None => Vec::new(),
        Some(b) => {
            // Short, to fit side by side; the steps name the places.
            let (label, at_ms) = match &first.start_drive {
                Some(_) => ("Leave", sets_out_ms(first)),
                None => ("In line", first.arrive_by_ms),
            };
            let mark = |label: &str, time: String, tier| TimeMark {
                label: label.to_string(),
                time,
                tier,
            };
            vec![
                mark(label, when(at_ms, asked_day), 2),
                mark(
                    "Arrive",
                    when(there_end.arrives_ms, &(words.day)(at_ms as f64)),
                    1,
                ),
                mark(
                    "Back",
                    when(b.arrives_ms, &(words.day)(there_end.arrives_ms as f64)),
                    3,
                ),
            ]
        }
    };
    OptionView {
        via: None,
        heading: format!("{sets_out} → {arrives}"),
        home: (o.back.as_ref())
            .map(|b| when(b.arrives_ms, &(words.day)(there_end.arrives_ms as f64))),
        sets_out,
        arrives,
        marks,
        fare,
        summary: summary.join(" · "),
        cheapest: false,
        cheapest_ferry: false,
        late: None,
        early: None,
        badges: Vec::new(),
        duration: duration(stats.span_ms),
        stats,
        risky,
        risk,
        timeline: timeline_spans,
        out,
        stay: o.stay_ms.map(|ms| format!("{} at {to}", duration(ms))),
        back,
    }
}

/// A way's counts for its badges: from setting out (`from_ms`, in line or
/// leaving the airport) to arriving (`to_ms`), and from its `spans` the
/// time driving and waiting, there and back.
fn way_stats(o: &PlanOption, from_ms: i64, to_ms: i64, spans: &[Span]) -> WayStats {
    let first = &o.there[0];
    let from_ms = from_ms.min(sets_out_ms(first));
    let time_in = |kind| -> i64 {
        (spans.iter())
            .filter(|s| s.kind == kind)
            .map(|s| s.to_ms - s.from_ms)
            .sum()
    };
    let trips = || o.there.iter().chain(&o.back);
    WayStats {
        span_ms: to_ms - from_ms,
        drive_ms: time_in(SpanKind::Drive),
        wait_ms: time_in(SpanKind::Wait),
        ferries: trips().map(|t| t.legs.len()).sum(),
        changes: trips().map(|t| t.connections.len()).sum(),
        miss_chance: o.miss_chance,
    }
}

/// When a trip sets out: in line at the first terminal, or from the
/// airport (or another terminal), on leaving it.
fn sets_out_ms(trip: &PlanTrip) -> i64 {
    trip.arrive_by_ms - trip.start_drive.as_ref().map_or(0, |d| d.ms)
}

/// A way's time, in turn: each trip's (`trip_spans`), and the stays at
/// stops and at the far end between.
fn timeline(o: &PlanOption, words: &Words) -> Vec<Span> {
    let mut spans = Vec::new();
    for (i, part) in o.there.iter().enumerate() {
        trip_spans(&mut spans, part, words);
        if let (Some(next), Some(stay_ms)) = (o.there.get(i + 1), o.stop_stays_ms.get(i)) {
            let at = (words.name)(part.legs[part.legs.len() - 1].to);
            let label = format!("{} at {at}", duration(*stay_ms));
            push_span(
                &mut spans,
                SpanKind::Stay,
                part.arrives_ms,
                sets_out_ms(next),
                label,
            );
        }
    }
    if let (Some(back), Some(stay_ms)) = (&o.back, o.stay_ms) {
        let there = &o.there[o.there.len() - 1];
        let label = format!("{} there", duration(stay_ms));
        push_span(
            &mut spans,
            SpanKind::Stay,
            there.arrives_ms,
            sets_out_ms(back),
            label,
        );
        trip_spans(&mut spans, back, words);
    }
    spans
}

/// A trip's time: the drive to its first terminal, the wait in line, each
/// ferry, drive and wait between boats, and the drive at the end.
fn trip_spans(spans: &mut Vec<Span>, trip: &PlanTrip, words: &Words) {
    let (name, clock) = (words.name, words.clock);
    if let Some(d) = &trip.start_drive {
        let label = format!("Drive to {}", name(d.to));
        push_span(
            spans,
            SpanKind::Drive,
            trip.arrive_by_ms - d.ms,
            trip.arrive_by_ms,
            label,
        );
    }
    let mut ready_ms = trip.arrive_by_ms;
    for (i, leg) in trip.legs.iter().enumerate() {
        let label = format!("In line at {}", name(leg.from));
        push_span(spans, SpanKind::Wait, ready_ms, leg.departs_ms, label);
        let label = format!(
            "{} {} → {}",
            clock(leg.departs_ms as f64),
            name(leg.from),
            name(leg.to)
        );
        push_span(
            spans,
            SpanKind::Ferry,
            leg.departs_ms,
            leg.arrives_ms,
            label,
        );
        ready_ms = leg.arrives_ms;
        if let Some(d) = trip.connections.get(i).and_then(|c| c.drive.as_ref()) {
            let label = format!("Drive to {}", name(d.to));
            push_span(spans, SpanKind::Drive, ready_ms, ready_ms + d.ms, label);
            ready_ms += d.ms;
        }
    }
    if let Some(d) = &trip.end_drive {
        let label = format!("Drive to {}", name(d.to));
        push_span(spans, SpanKind::Drive, ready_ms, trip.arrives_ms, label);
    }
}

/// A span of `kind` from `from_ms` to `to_ms`, if it lasts at all.
fn push_span(spans: &mut Vec<Span>, kind: SpanKind, from_ms: i64, to_ms: i64, label: String) {
    if to_ms > from_ms {
        spans.push(Span {
            kind,
            from_ms,
            to_ms,
            label,
        });
    }
}

/// A trip's lines: being there (`first` of a way, else it follows a
/// stop's), then each ferry and each change between.
fn steps(trip: &PlanTrip, first: bool, words: &Words) -> Vec<Step> {
    let (name, clock) = (words.name, words.clock);
    let verb = if first { "Be at" } else { "Back in line at" };
    let mut steps = Vec::new();
    // From the airport: leave it, and drive to the first terminal (or by
    // road alone, all the way).
    if let Some(d) = &trip.start_drive {
        let leave_ms = trip.arrive_by_ms - d.ms;
        steps.push(Step {
            kind: StepKind::Start,
            text: format!("Leave {} by {}", name(d.from), clock(leave_ms as f64)),
            details: Vec::new(),
        });
        steps.push(drive(d, words));
    }
    let Some(start) = trip.legs.first() else {
        return steps;
    };
    steps.push(Step {
        kind: StepKind::Start,
        text: format!(
            "{verb} {} by {}",
            name(start.from),
            clock(trip.arrive_by_ms as f64)
        ),
        details: Vec::new(),
    });
    for (i, leg) in trip.legs.iter().enumerate() {
        steps.push(ferry(leg, words));
        if let Some(c) = trip.connections.get(i) {
            if let Some(d) = &c.drive {
                steps.push(drive(d, words));
            }
            steps.push(change(c, leg, words));
        }
    }
    // To the airport: the drive there, and when.
    if let Some(d) = &trip.end_drive {
        steps.push(drive(d, words));
    }
    steps
}

fn ferry(leg: &PlanLeg, words: &Words) -> Step {
    let (name, clock) = (words.name, words.clock);
    let arrives = clock(leg.arrives_ms as f64);
    let mut details = Vec::new();
    if leg.reservations {
        details.push("Takes reservations: without one, the car waits on standby".into());
    }
    if leg.arrival_estimated {
        details.push(format!("Arrival {arrives} is from the usual crossing time"));
    }
    details.extend(leg.notes.iter().cloned());
    let mut text = format!(
        "{} {} → {} {arrives}",
        clock(leg.departs_ms as f64),
        name(leg.from),
        name(leg.to)
    );
    if !leg.vessel.is_empty() {
        text += &format!(" · {}", leg.vessel);
    }
    Step {
        kind: StepKind::Ferry,
        text,
        details,
    }
}

/// "Drive to Mukilteo, about 50 min (busy)", to the nearest 5 minutes,
/// and its toll: "· $4.50 toll".
fn drive(d: &PlanDrive, words: &Words) -> Step {
    let five_ms = 5 * 60_000;
    let about = duration((d.ms + five_ms / 2) / five_ms * five_ms);
    let busy = if d.rush { " (busy)" } else { "" };
    let mut text = format!("Drive to {}, about {about}{busy}", (words.name)(d.to));
    let mut details = Vec::new();
    if d.toll_cents > 0 {
        text += &format!(" · {} toll", dollars(d.toll_cents));
        details.push(
            "Tacoma Narrows Bridge, eastbound, at the booth ($4.50 with a Good To Go! pass, $6.50 by mail)"
                .to_string(),
        );
    }
    Step {
        kind: StepKind::Drive,
        text,
        details,
    }
}

fn change(c: &PlanConnection, incoming: &PlanLeg, words: &Words) -> Step {
    let (name, clock) = (words.name, words.clock);
    let off_ms = incoming.arrives_ms + c.drive.as_ref().map_or(0, |d| d.ms);
    let ashore = duration(c.arrive_by_ms - off_ms);
    // Only what's worth knowing: a connection often missed, and what then.
    let mut details = Vec::new();
    if let Some(p) = c.miss_chance.filter(|&p| p >= SMALL_CHANCE) {
        details.push(format!(
            "Missed about 1 in {:.0}, from {} past sailings",
            1.0 / p,
            c.observations
        ));
    }
    if let Some(next) = c.next_departs_ms {
        details.push(format!("If missed: {}", clock(next as f64)));
    }
    Step {
        kind: StepKind::Change,
        text: format!(
            "Change at {}: in line by {} ({ashore} to spare)",
            name(c.terminal),
            clock(c.arrive_by_ms as f64)
        ),
        details,
    }
}

/// "45 min", "3 h", "3 h 45 min".
fn duration(ms: i64) -> String {
    let min = (ms.max(0) + 30_000) / 60_000;
    match (min / 60, min % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

fn dollars(cents: u32) -> String {
    format!("${}.{:02}", cents / 100, cents % 100)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferry_model::api::{Mode, Party};

    fn names(id: u32) -> String {
        match id {
            8 => "Edmonds",
            9 => "Fauntleroy",
            12 => "Kingston",
            20 => "Southworth",
            22 => "Vashon Island",
            SEATAC => "SeaTac Airport",
            _ => "?",
        }
        .into()
    }

    /// Minutes past midnight as "8:15", and the day: Wed, then Thu.
    fn clock(ms: f64) -> String {
        let min = (ms / 60_000.0) as i64 % (24 * 60);
        format!("{}:{:02}", min / 60, min % 60)
    }

    fn day(ms: f64) -> String {
        if ms < 86_400_000.0 { "Wed" } else { "Thu" }.into()
    }

    fn known() -> Known {
        Known {
            terminals: vec![],
            today: Some("2026-12-09".into()),
            published_thru: None,
            why_missing: None,
        }
    }

    const WORDS: Words = Words {
        name: &names,
        clock: &clock,
        day: &day,
    };

    /// Fauntleroy to Southworth.
    fn chosen() -> TripForm {
        TripForm {
            from: Some(9),
            to: Some(20),
            ..TripForm::default()
        }
    }

    #[test]
    fn asks_for_the_choices_made() {
        let mut form = TripForm::default();
        assert_eq!(form.url(), None);
        assert_eq!(form.title(&names), "Plan a trip");
        assert!(form.set("from", "12"));
        assert_eq!(form.title(&names), "Kingston → …");
        assert_eq!(form.url(), None);
        assert!(form.set("to", "8"));
        assert_eq!(form.url().unwrap(), "api/v1/plan?from=12&to=8");
        assert!(form.set("date", "2026-12-24"));
        assert!(form.set("after", "09:30"));
        assert!(form.set("return", "stay"));
        assert!(form.set("stay_hours", "5"));
        assert!(form.set("vehicle", "motorcycle"));
        assert!(form.set("senior_driver", "true"));
        assert!(form.set("adults", "2"));
        assert!(form.set("youth", "99"));
        assert_eq!(
            form.url().unwrap(),
            "api/v1/plan?from=12&to=8&date=2026-12-24&after=09:30&stay_min=300\
             &vehicle=motorcycle&senior_driver=true&adults=2&youth=20"
        );
        // Nothing new, or nothing valid: no change.
        assert!(!form.set("adults", "2"));
        assert!(!form.set("adults", "lots"));
        assert!(!form.set("stay_hours", "0"));
        assert!(!form.set("back_by", "6pm"));
        assert!(form.set("return", "back_by"));
        assert!(form.url().unwrap().contains("&back_by=18:00"));
        assert!(form.set("after", ""));
        assert!(!form.url().unwrap().contains("after"));
        // A time at the start or at the destination, not both.
        assert!(form.set("after", "09:30"));
        assert!(form.set("arrive_by", "10:15"));
        let url = form.url().unwrap();
        assert!(url.contains("&arrive_by=10:15") && !url.contains("after"));
        assert!(form.set("after", "08:00"));
        let url = form.url().unwrap();
        assert!(url.contains("&after=08:00") && !url.contains("arrive_by"));
        assert!(form.set("after", ""));
        assert!(!form.url().unwrap().contains("after"));
    }

    #[test]
    fn takes_stops_on_the_way() {
        let mut form = chosen();
        assert!(form.set("add_stop", ""));
        assert!(form.set("add_stop", ""));
        // A stop not yet picked is left out.
        assert!(form.set("stop:1", "22"));
        assert!(form.set("stay:1", "90"));
        assert_eq!(form.url().unwrap(), "api/v1/plan?from=9&to=20&via=22:90");
        assert!(form.set("stop:0", "8"));
        assert_eq!(
            form.url().unwrap(),
            "api/v1/plan?from=9&to=20&via=8:0,22:90"
        );
        assert_eq!(
            form.title(&names),
            "Fauntleroy → Edmonds → Vashon Island → Southworth"
        );
        assert!(form.set("swap", ""));
        assert_eq!(
            form.title(&names),
            "Southworth → Vashon Island → Edmonds → Fauntleroy"
        );
        assert!(form.set("remove_stop:0", ""));
        assert_eq!(form.url().unwrap(), "api/v1/plan?from=20&to=9&via=8:0");
        assert!(!form.set("remove_stop:5", ""));
        assert!(!form.set("stop:7", "8"));
        for _ in 0..MAX_STOPS {
            form.set("add_stop", "");
        }
        assert_eq!(form.stops.len(), MAX_STOPS);
    }

    #[test]
    fn picks_terminals_from_the_map() {
        let mut form = TripForm::default();
        assert!(form.pick(9));
        // Not the same one twice.
        assert!(!form.pick(9));
        assert!(form.pick(20));
        assert_eq!((form.from, form.to), (Some(9), Some(20)));
        assert!(!form.pick(8));
    }

    fn leg(from: u32, to: u32, departs_min: i64, arrives_min: i64) -> PlanLeg {
        PlanLeg {
            route: "r".into(),
            from,
            to,
            departs_ms: departs_min * 60_000,
            arrives_ms: arrives_min * 60_000,
            arrival_estimated: false,
            vessel: "Kitsap".into(),
            reservations: false,
            notes: vec![],
            fare_cents: Some(1000),
        }
    }

    /// Fauntleroy to Vashon at 8:15, on to Southworth at 9:20.
    fn two_boats() -> PlanTrip {
        PlanTrip {
            arrive_by_ms: (7 * 60 + 55) * 60_000,
            departs_ms: (8 * 60 + 15) * 60_000,
            arrives_ms: (9 * 60 + 40) * 60_000,
            start_drive: None,
            end_drive: None,
            wait_ms: 45 * 60_000,
            miss_chance: Some(0.125),
            fare_cents: Some(2000),
            legs: vec![
                leg(9, 22, 8 * 60 + 15, 8 * 60 + 35),
                leg(22, 20, 9 * 60 + 20, 9 * 60 + 40),
            ],
            connections: vec![PlanConnection {
                terminal: 22,
                arrive_by_ms: 9 * 60 * 60_000,
                slack_min: 25,
                miss_chance: Some(0.125),
                observations: 8,
                few_observations: true,
                next_departs_ms: Some(11 * 60 * 60_000),
                drive: None,
            }],
        }
    }

    fn plan_of(options: Vec<PlanOption>) -> Plan {
        Plan {
            from: 9,
            to: 20,
            date: "2026-12-10".into(),
            today: "2026-12-10".into(),
            published_thru: Some("2027-03-20".into()),
            ready_ms: 0,
            arrive_by_ms: None,
            mode: Mode::Car,
            party: Party::default(),
            stops: vec![],
            stay: None,
            options,
            alternates: vec![],
        }
    }

    fn plan() -> Plan {
        let there = two_boats();
        plan_of(vec![PlanOption {
            miss_chance: there.miss_chance,
            fare_cents: there.fare_cents,
            there: vec![there],
            stop_stays_ms: vec![],
            back: None,
            stay_ms: None,
        }])
    }

    #[test]
    fn lays_out_the_ways_to_go() {
        let plan = plan();
        let view = view(&chosen(), known(), 3, Some(Loaded::Here(&plan)), &WORDS);
        assert_eq!(view.chosen, 0);
        assert_eq!(
            (view.first_date.as_deref(), view.last_date.as_deref()),
            (Some("2026-12-10"), Some("2027-03-20"))
        );
        let o = &view.options[0];
        assert_eq!(o.heading, "8:15 → 9:40");
        assert_eq!((o.sets_out.as_str(), o.arrives.as_str()), ("8:15", "9:40"));
        assert_eq!(
            (o.fare.as_deref(), o.home.as_deref()),
            (Some("$20.00"), None)
        );
        // In line by 7:55, at Southworth 9:40.
        assert_eq!(o.duration, "1 h 45 min");
        assert_eq!(o.summary, "2 ferries · $20.00");
        assert_eq!(
            o.risk.as_deref(),
            Some("About 1 in 8 chance of missing a connection")
        );
        assert!(o.risky);
        let texts: Vec<&str> = o.out.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Be at Fauntleroy by 7:55",
                "8:15 Fauntleroy → Vashon Island 8:35 · Kitsap",
                "Change at Vashon Island: in line by 9:00 (25 min to spare)",
                "9:20 Vashon Island → Southworth 9:40 · Kitsap",
                "At Southworth 9:40",
            ]
        );
        assert_eq!(
            o.out[2].details,
            [
                "Missed about 1 in 8, from 8 past sailings",
                "If missed: 11:00"
            ]
        );
        // Its timeline: in line, the boat, ashore, the boat.
        let kinds: Vec<SpanKind> = o.timeline.iter().map(|s| s.kind).collect();
        use SpanKind::{Ferry as F, Wait as W};
        assert_eq!(kinds, [W, F, W, F]);
        assert_eq!(o.timeline[1].label, "8:15 Fauntleroy → Vashon Island");
        assert_eq!(lit_pairs(&plan, 0), [(9, 22), (22, 20)]);
    }

    #[test]
    fn lays_out_a_stay_at_a_stop() {
        // Fauntleroy to Vashon, two hours there, then on to Southworth.
        let mut first = two_boats();
        first.legs.truncate(1);
        first.connections.clear();
        first.arrives_ms = first.legs[0].arrives_ms;
        first.wait_ms = 0;
        let mut second = two_boats();
        second.legs.remove(0);
        second.connections.clear();
        second.arrive_by_ms = (10 * 60 + 15) * 60_000;
        second.wait_ms = 0;
        let plan = plan_of(vec![PlanOption {
            miss_chance: Some(0.0),
            fare_cents: Some(2000),
            there: vec![first, second],
            stop_stays_ms: vec![100 * 60_000],
            back: None,
            stay_ms: None,
        }]);
        let view = view(&chosen(), known(), 0, Some(Loaded::Here(&plan)), &WORDS);
        let o = &view.options[0];
        let kinds: Vec<StepKind> = o.out.iter().map(|s| s.kind).collect();
        use StepKind::*;
        assert_eq!(kinds, [Start, Ferry, Stop, Start, Ferry, Arrive]);
        assert_eq!(o.out[2].text, "1 h 40 min at Vashon Island");
        assert_eq!(o.out[3].text, "Back in line at Vashon Island by 10:15");
        assert_eq!(o.summary, "2 ferries · $20.00");
        assert_eq!(o.risk, None);
    }

    #[test]
    fn drives_between_boats() {
        // Off at Vashon Island, a drive to Southworth, then on to Edmonds.
        let mut there = two_boats();
        there.legs[1] = leg(20, 8, 9 * 60 + 20, 9 * 60 + 40);
        there.connections[0].terminal = 20;
        there.connections[0].drive = Some(PlanDrive {
            from: 22,
            to: 20,
            ms: 23 * 60_000,
            rush: true,
            toll_cents: 0,
        });
        let plan = plan_of(vec![PlanOption {
            miss_chance: Some(0.0),
            fare_cents: Some(2000),
            there: vec![there],
            stop_stays_ms: vec![],
            back: None,
            stay_ms: None,
        }]);
        let view = view(&chosen(), known(), 0, Some(Loaded::Here(&plan)), &WORDS);
        let o = &view.options[0];
        assert_eq!(o.summary, "2 ferries · 1 drive · $20.00");
        let texts: Vec<&str> = o.out.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Be at Fauntleroy by 7:55",
                "8:15 Fauntleroy → Vashon Island 8:35 · Kitsap",
                "Drive to Southworth, about 25 min (busy)",
                "Change at Southworth: in line by 9:00 (2 min to spare)",
                "9:20 Southworth → Edmonds 9:40 · Kitsap",
                "At Edmonds 9:40",
            ]
        );
        assert_eq!(o.out[2].kind, StepKind::Drive);
        assert_eq!(lit_pairs(&plan, 0), [(9, 22), (20, 8)]);
    }

    #[test]
    fn suggests_terminals_for_what_is_typed() {
        let terminals: Vec<(u32, String)> = [
            (3, "Bainbridge Island"),
            (4, "Bremerton"),
            (5, "Clinton"),
            (12, "Kingston"),
            (11, "Coupeville "),
        ]
        .map(|(id, name)| (id, name.to_string()))
        .into();
        let ids = |typed: &str| {
            suggest(typed, &terminals)
                .iter()
                .map(|t| t.0)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(""), [3, 4, 5, 12, 11]);
        assert_eq!(ids("brem")[0], 4);
        // Fuzzy: letters in order, not side by side.
        assert_eq!(ids("bmtn"), [4]);
        assert_eq!(ids("kngs"), [12]);
        assert!(ids("xyz").is_empty());
        assert_eq!(named(" clinton ", &terminals), Some(5));
        assert_eq!(named("Coupeville", &terminals), Some(11));
        assert_eq!(named("Clint", &terminals), None);
        let mut form = chosen();
        form.set("add_stop", "");
        form.set("stop:0", "22");
        let fields = ["from", "to", "stop:0", "stop:1", "nope"].map(|f| form.terminal(f));
        assert_eq!(fields, [Some(9), Some(20), Some(22), None, None]);
    }

    #[test]
    fn goes_to_the_airport() {
        let mut form = chosen();
        assert!(form.set("return", "stay"));
        assert!(form.set("stay_hours", "20"));
        assert!(form.set("to_airport", ""));
        assert_eq!(form.title(&names), "Fauntleroy → SeaTac Airport");
        // The stay there is cut to 12 hours; none is straight back.
        assert_eq!(
            form.url().unwrap(),
            format!("api/v1/plan?from=9&to={SEATAC}&stay_min=720")
        );
        assert!(!form.set("stay_hours", "0"));
        assert!(form.set("return", "straight"));
        assert!(form.url().unwrap().ends_with("&stay_min=0"));
        assert_eq!(
            shared(&form.share(Shared::Choices)).unwrap().0.back,
            Return::Straight
        );
        assert!(form.set("return", "stay"));
        assert!(form.set("stay_hours", "1"));
        // No map click for To.
        form.to = None;
        assert!(!form.pick(12));
        // Back to the terminal kept, with a stay of an hour at least.
        assert!(form.set("to_terminal", ""));
        assert_eq!(form.back, Return::Stay(1));
        assert!(form.pick(12));
        assert_eq!(form.title(&names), "Fauntleroy → Kingston");
    }

    #[test]
    fn sets_out_from_the_airport() {
        let mut form = chosen();
        assert!(form.set("from_airport", ""));
        assert_eq!(form.title(&names), "SeaTac Airport → Southworth");
        assert_eq!(
            form.url().unwrap(),
            format!("api/v1/plan?from={SEATAC}&to=20")
        );
        // Never both ends: the airport as the end takes it from the start.
        assert!(form.set("to_airport", ""));
        assert!(!form.from_airport);
        assert_eq!(form.title(&names), "Fauntleroy → SeaTac Airport");
        // Swapped, the airport goes to the start, the terminals with it;
        // a stay longer than the airport's 12 hours is kept at a terminal.
        assert!(form.set("return", "stay"));
        assert!(form.set("stay_hours", "12"));
        assert!(form.set("swap", ""));
        assert!(form.from_airport && !form.to_airport);
        assert_eq!(form.title(&names), "SeaTac Airport → Fauntleroy");
        assert!(form.set("stay_hours", "20"));
        assert_eq!(form.back, Return::Stay(20));
        // No map click for From; it goes to To.
        form.to = None;
        assert!(form.pick(12));
        assert_eq!(form.to, Some(12));
        // And shared by link.
        assert_eq!(
            shared(&form.share(Shared::Choices)).unwrap().0.origin(),
            Some(SEATAC)
        );
        // A way from the airport starts on leaving it: 30 minutes before
        // being in line at Fauntleroy by 7:55.
        let mut there = two_boats();
        there.start_drive = Some(PlanDrive {
            from: SEATAC,
            to: 9,
            ms: 30 * 60_000,
            rush: false,
            toll_cents: 0,
        });
        let plan = plan_of(vec![PlanOption {
            miss_chance: Some(0.0),
            fare_cents: Some(2000),
            there: vec![there],
            stop_stays_ms: vec![],
            back: None,
            stay_ms: None,
        }]);
        let view = view(&form, known(), 0, Some(Loaded::Here(&plan)), &WORDS);
        assert_eq!(view.options[0].heading, "7:25 → 9:40");
        assert_eq!(view.options[0].out[0].text, "Leave SeaTac Airport by 7:25");
    }

    #[test]
    fn drives_to_and_from_the_airport() {
        // Off at Southworth 9:40, then 25 minutes to the airport; back
        // from it, leaving 30 minutes before being in line at Fauntleroy.
        let mut there = two_boats();
        there.arrives_ms = (10 * 60 + 5) * 60_000;
        there.end_drive = Some(PlanDrive {
            from: 20,
            to: SEATAC,
            ms: 25 * 60_000,
            rush: false,
            toll_cents: 0,
        });
        let mut back = two_boats();
        back.arrive_by_ms = 15 * 60 * 60_000;
        back.start_drive = Some(PlanDrive {
            from: SEATAC,
            to: 9,
            ms: 30 * 60_000,
            rush: true,
            toll_cents: 0,
        });
        let plan = plan_of(vec![PlanOption {
            miss_chance: Some(0.0),
            fare_cents: Some(4000),
            there: vec![there],
            stop_stays_ms: vec![],
            back: Some(back),
            stay_ms: Some(255 * 60_000),
        }]);
        let view = view(&chosen(), known(), 0, Some(Loaded::Here(&plan)), &WORDS);
        let o = &view.options[0];
        assert!(o.summary.contains("2 drives"), "{}", o.summary);
        // Three times, the destination's foremost: in line at Fauntleroy,
        // at the airport, and home.
        let marks: Vec<(&str, &str, u8)> = (o.marks.iter())
            .map(|m| (m.label.as_str(), m.time.as_str(), m.tier))
            .collect();
        assert_eq!(
            marks,
            [
                ("In line", "7:55", 2),
                ("Arrive", "10:05", 1),
                ("Back", "9:40", 3),
            ]
        );
        assert_eq!(lit_drives(&plan, 0), [(20, SEATAC), (SEATAC, 9)]);
        let text = |steps: &[Step]| steps.iter().map(|s| s.text.clone()).collect::<Vec<_>>();
        assert_eq!(text(&o.out).last().unwrap(), "At SeaTac Airport 10:05");
        assert_eq!(
            text(&o.back)[..3],
            [
                "Leave SeaTac Airport by 14:30",
                "Drive to Fauntleroy, about 30 min (busy)",
                "Be at Fauntleroy by 15:00",
            ]
        );
    }

    #[test]
    fn shares_the_choices_by_link() {
        let mut form = chosen();
        form.set("add_stop", "");
        form.set("stop:0", "22");
        form.set("stay:0", "90");
        form.set("date", "2026-12-24");
        form.set("arrive_by", "10:15");
        form.set("return", "stay");
        form.set("stay_hours", "5");
        form.set("vehicle", "motorcycle");
        form.set("senior_driver", "true");
        form.set("adults", "2");
        // Every choice comes back.
        let link = form.share(Shared::Choices);
        assert!(link.starts_with("trip?from=9&to=20&via=22:90&date=2026-12-24"));
        assert_eq!(shared(&link), Some((form.clone(), Shared::Choices)));
        assert_eq!(
            shared(&format!("#{}", form.share(Shared::Way(2)))),
            Some((form.clone(), Shared::Way(2)))
        );
        // Planned, with the way to go as at first: no way in it.
        let planned = form.share(Shared::Plan);
        assert!(planned.ends_with("&plan=1"), "{planned}");
        assert_eq!(shared(&planned), Some((form.clone(), Shared::Plan)));
        // Back by a time, and to the airport.
        form.set("return", "back_by");
        form.set("back_by", "19:30");
        form.set("to_airport", "");
        // Not the terminal kept for switching back: just what's planned.
        form.to = None;
        assert_eq!(
            shared(&form.share(Shared::Way(0))),
            Some((form.clone(), Shared::Way(0)))
        );
        // Part made: just from.
        let mut part = TripForm::default();
        part.set("from", "12");
        assert_eq!(part.share(Shared::Choices), "trip?from=12");
        assert_eq!(shared("trip?from=12"), Some((part, Shared::Choices)));
        // Escaped, and junk left out.
        let (escaped, _) =
            shared("trip?from=9&to=20&via=22%3A60%2C8&after=09%3A30&x=1&adults=lots").unwrap();
        assert_eq!(escaped.stops.len(), 2);
        assert_eq!(escaped.after.as_deref(), Some("09:30"));
        assert_eq!(escaped.adults, 0);
        assert_eq!(shared("#at=47.6,-122.4,20000"), None);
    }

    #[test]
    fn awards_badges_for_what_a_way_does_best() {
        let min = |m: i64| m * 60_000;
        let way = |span, drive, wait, ferries, changes, miss| WayStats {
            span_ms: min(span),
            drive_ms: min(drive),
            wait_ms: min(wait),
            ferries,
            changes,
            miss_chance: miss,
        };
        let ways = [
            // The direct boat: no drive, a long wait in line.
            way(90, 0, 40, 1, 0, Some(0.0)),
            // A drive to another boat: quicker, less waiting.
            way(70, 45, 10, 1, 0, Some(0.0)),
            // Two boats, a change often made, sometimes missed.
            way(100, 0, 30, 2, 1, Some(0.1)),
            way(120, 0, 30, 2, 1, Some(0.01)),
        ];
        let got = badges(&ways);
        assert_eq!(got[0], ["Fewest ferries", "Less driving"]);
        assert_eq!(got[1], ["Quickest", "Fewest ferries", "Less waiting"]);
        assert_eq!(got[2], ["Less driving"]);
        assert_eq!(got[3], ["Less driving", "Surest connection"]);
        // Within a few minutes: alike.
        let near = [way(90, 30, 20, 1, 0, None), way(86, 26, 20, 1, 0, None)];
        assert!(badges(&near).iter().all(Vec::is_empty));
        // All alike: nothing to tell them apart.
        assert!(
            badges(&[ways[0].clone(), ways[0].clone()])
                .iter()
                .all(Vec::is_empty)
        );
        assert!(badges(&ways[..1])[0].is_empty());
    }

    #[test]
    fn marks_the_cheapest_way() {
        // The listed way is $20; another for $10 is cheapest, one for $25
        // not.
        let mut plan = plan();
        let other = |cents| PlanOption {
            miss_chance: None,
            fare_cents: Some(cents),
            there: vec![two_boats()],
            stop_stays_ms: vec![],
            back: None,
            stay_ms: None,
        };
        plan.alternates = vec![other(1000), other(2500)];
        let view = view(&chosen(), known(), 0, Some(Loaded::Here(&plan)), &WORDS);
        let cheapest: Vec<bool> = view.alternates.iter().map(|o| o.cheapest).collect();
        assert_eq!(cheapest, [true, false]);
        assert!(!view.options[0].cheapest);
        // The card for $10 too: both cheapest, and the first card may be.
        plan.options[0].fare_cents = Some(1000);
        let view = super::view(&chosen(), known(), 0, Some(Loaded::Here(&plan)), &WORDS);
        assert!(view.options[0].cheapest && view.alternates[0].cheapest);
        // All alike: none is.
        plan.alternates = vec![other(1000)];
        let view = super::view(&chosen(), known(), 0, Some(Loaded::Here(&plan)), &WORDS);
        assert!(!view.options[0].cheapest && !view.alternates[0].cheapest);
        // Driving, free, is cheapest: then the ferry way that costs least
        // (the other way's $10, under the card's $20) is cheapest by ferry.
        plan.options[0].fare_cents = Some(2000);
        let mut road = other(0);
        road.fare_cents = None;
        road.there[0].legs.clear();
        road.there[0].connections.clear();
        road.there[0].start_drive = Some(PlanDrive {
            from: plan.from,
            to: plan.to,
            ms: 50 * 60_000,
            rush: false,
            toll_cents: 0,
        });
        plan.alternates = vec![other(1000), road];
        let view = super::view(&chosen(), known(), 0, Some(Loaded::Here(&plan)), &WORDS);
        let badges = |o: &OptionView| (o.cheapest, o.cheapest_ferry);
        let all: Vec<_> = view
            .options
            .iter()
            .chain(&view.alternates)
            .map(badges)
            .collect();
        assert_eq!(all, [(false, false), (false, true), (true, false)]);
        // The ferry ways all alike: none is cheapest by ferry.
        plan.options[0].fare_cents = Some(1000);
        let view = super::view(&chosen(), known(), 0, Some(Loaded::Here(&plan)), &WORDS);
        assert!(!view.alternates[0].cheapest_ferry && view.alternates[1].cheapest);
    }

    #[test]
    fn marks_another_way_late() {
        // Asked to arrive 10 minutes before another way does: it's late.
        let mut plan = plan();
        let other = PlanOption {
            miss_chance: None,
            fare_cents: Some(1000),
            there: vec![two_boats()],
            stop_stays_ms: vec![],
            back: None,
            stay_ms: None,
        };
        let arrives_ms = other.there[0].arrives_ms;
        plan.alternates = vec![other];
        plan.arrive_by_ms = Some(arrives_ms - 10 * 60_000);
        let late = |plan: &Plan| {
            let view = view(&chosen(), known(), 0, Some(Loaded::Here(plan)), &WORDS);
            (
                view.options[0].late.clone(),
                view.alternates[0].late.clone(),
            )
        };
        assert_eq!(late(&plan), (None, Some("10 min late".into())));
        // By then, on time.
        plan.arrive_by_ms = Some(arrives_ms);
        assert_eq!(late(&plan), (None, None));
    }

    #[test]
    fn marks_another_way_early() {
        // Asked to set out 20 minutes after another way does: it's early.
        let mut plan = plan();
        let other = PlanOption {
            miss_chance: None,
            fare_cents: Some(1000),
            there: vec![two_boats()],
            stop_stays_ms: vec![],
            back: None,
            stay_ms: None,
        };
        let sets_out = sets_out_ms(&other.there[0]);
        plan.alternates = vec![other];
        plan.ready_ms = sets_out + 20 * 60_000;
        let early = |plan: &Plan| {
            let view = view(&chosen(), known(), 0, Some(Loaded::Here(plan)), &WORDS);
            (
                view.alternates[0].early.clone(),
                view.alternates[0].late.clone(),
            )
        };
        assert_eq!(early(&plan), (Some("20 min early".into()), None));
        // From then, on time.
        plan.ready_ms = sets_out;
        assert_eq!(early(&plan), (None, None));
        // With an arrive-by, setting out is the planner's to choose.
        plan.ready_ms = sets_out + 20 * 60_000;
        plan.arrive_by_ms = Some(plan.alternates[0].there[0].arrives_ms);
        assert_eq!(early(&plan), (None, None));
    }

    #[test]
    fn lists_the_road_first_only_without_ferries_first() {
        // The two boats: in line 7:55, there 9:40. Driving, setting out at
        // `sets_out` (min) for `min` minutes.
        let road = |sets_out: i64, min: i64| PlanOption {
            miss_chance: None,
            fare_cents: None,
            there: vec![PlanTrip {
                arrive_by_ms: (sets_out + min) * 60_000,
                departs_ms: sets_out * 60_000,
                arrives_ms: (sets_out + min) * 60_000,
                start_drive: Some(PlanDrive {
                    from: 9,
                    to: 20,
                    ms: min * 60_000,
                    rush: false,
                    toll_cents: 0,
                }),
                end_drive: None,
                wait_ms: 0,
                miss_chance: None,
                fare_cents: None,
                legs: vec![],
                connections: vec![],
            }],
            stop_stays_ms: vec![],
            back: None,
            stay_ms: None,
        };
        let mut plan = plan();
        let mut form = chosen();
        // The cards, then the other ways, as listed: by road or ferry.
        let listed = |plan: &Plan, form: &TripForm| {
            let plan = arranged(plan, form);
            let roads = |ways: &[PlanOption]| ways.iter().map(by_road).collect::<Vec<_>>();
            (roads(&plan.options), roads(&plan.alternates))
        };
        // There at 9:00 by road: soonest, but ferries come first.
        plan.alternates = vec![road(7 * 60 + 55, 65)];
        assert_eq!(listed(&plan, &form), (vec![false], vec![true]));
        // Without: driving is the first card, the boats the second.
        form.set("ferries_first", "false");
        assert_eq!(listed(&plan, &form), (vec![true, false], vec![]));
        let view = view(&form, known(), 0, Some(Loaded::Here(&plan)), &WORDS);
        assert_eq!(view.options[0].via.as_deref(), Some("By road"));
        assert_eq!((view.options[1].via.as_deref(), view.chosen), (None, 0));
        assert!(view.options[0].cheapest && view.alternates.is_empty());
        // There at 10:00 by road: the boats are sooner.
        plan.alternates = vec![road(7 * 60 + 55, 125)];
        assert_eq!(listed(&plan, &form), (vec![false], vec![true]));
        // There at 9:00 by road, and asked to set out at 7:55: a way
        // leaving early that's there sooner doesn't count.
        plan.ready_ms = (7 * 60 + 55) * 60_000;
        let mut early = plan.options[0].clone();
        early.there[0].arrive_by_ms -= 60 * 60_000;
        early.there[0].arrives_ms = (8 * 60 + 30) * 60_000;
        plan.alternates = vec![early, road(7 * 60 + 55, 65)];
        assert_eq!(listed(&plan, &form), (vec![true, false], vec![false]));
        // By 9:40: driving sets out at 8:35, later than the boats' 7:55.
        plan.arrive_by_ms = Some((9 * 60 + 40) * 60_000);
        plan.alternates = vec![road(8 * 60 + 35, 65)];
        assert_eq!(listed(&plan, &form), (vec![true, false], vec![]));
        // Kept in a shared link, but not asked of the server.
        let link = form.share(Shared::Plan);
        assert!(link.contains("ferries_first=false"), "{link}");
        assert!(!form.url().unwrap().contains("ferries_first"));
        let (back, plan) = shared(&format!("#{link}")).unwrap();
        assert!(!back.ferries_first && plan == Shared::Plan);
        assert!(TripForm::default().ferries_first);
    }

    #[test]
    fn offers_a_way_by_road() {
        // Driving all the way: no ferry, nor fare, nor a terminal to be at.
        let mut plan = plan();
        let (from, to) = (plan.from, plan.to);
        let arrives_ms = 10 * 60 * 60_000;
        plan.alternates = vec![PlanOption {
            miss_chance: None,
            fare_cents: None,
            there: vec![PlanTrip {
                arrive_by_ms: arrives_ms,
                departs_ms: arrives_ms - 50 * 60_000,
                arrives_ms,
                start_drive: Some(PlanDrive {
                    from,
                    to,
                    ms: 50 * 60_000,
                    rush: false,
                    toll_cents: 0,
                }),
                end_drive: None,
                wait_ms: 0,
                miss_chance: None,
                fare_cents: None,
                legs: vec![],
                connections: vec![],
            }],
            stop_stays_ms: vec![],
            back: None,
            stay_ms: None,
        }];
        let view = view(&chosen(), known(), 1, Some(Loaded::Here(&plan)), &WORDS);
        let road = &view.alternates[0];
        assert_eq!(road.via.as_deref(), Some("By road"));
        assert_eq!(road.fare.as_deref(), Some("No ferry"));
        assert_eq!(road.summary, "No ferry · 1 drive");
        assert_eq!(road.duration, "50 min");
        let kinds: Vec<StepKind> = road.out.iter().map(|s| s.kind).collect();
        assert_eq!(kinds, [StepKind::Start, StepKind::Drive, StepKind::Arrive]);
        // Free, against the boats' fares: cheapest.
        assert!(road.cheapest && road.late.is_none() && road.early.is_none());
        assert_eq!(lit_drives(&plan, 1), [(from, to)]);
        assert!(lit_pairs(&plan, 1).is_empty());
        // Tolled: its fare is the toll, said so, and still cheapest.
        let road = &mut plan.alternates[0];
        road.fare_cents = Some(450);
        road.there[0].start_drive.as_mut().unwrap().toll_cents = 450;
        let tolled = super::view(&chosen(), known(), 1, Some(Loaded::Here(&plan)), &WORDS);
        let road = &tolled.alternates[0];
        assert_eq!(road.fare.as_deref(), Some("$4.50"));
        assert_eq!(road.summary, "No ferry · 1 drive · $4.50 toll");
        assert!(
            road.out[1].text.ends_with(" · $4.50 toll"),
            "{}",
            road.out[1].text
        );
        assert!(road.cheapest);
        // Dearer than the boats: not.
        plan.alternates[0].fare_cents = Some(1_000_000);
        let dearer = super::view(&chosen(), known(), 1, Some(Loaded::Here(&plan)), &WORDS);
        assert!(!dearer.alternates[0].cheapest);
    }

    #[test]
    fn offers_other_ways() {
        // The two boats, and another way: Kingston's boat to Edmonds.
        let mut plan = plan();
        let mut other = two_boats();
        other.legs = vec![leg(12, 8, 8 * 60, 8 * 60 + 30)];
        other.connections.clear();
        plan.alternates = vec![PlanOption {
            miss_chance: None,
            fare_cents: Some(1000),
            there: vec![other],
            stop_stays_ms: vec![],
            back: None,
            stay_ms: None,
        }];
        let view = view(&chosen(), known(), 1, Some(Loaded::Here(&plan)), &WORDS);
        assert_eq!(view.options.len(), 1);
        assert_eq!(view.options[0].via, None);
        assert_eq!(
            view.alternates[0].via.as_deref(),
            Some("By Kingston and Edmonds")
        );
        // Way 1 is the other way: chosen, and lit.
        assert_eq!(view.chosen, 1);
        assert_eq!(lit_pairs(&plan, 1), [(12, 8)]);
        assert_eq!(lit_pairs(&plan, 0), [(9, 22), (22, 20)]);
    }

    #[test]
    fn reads_typed_times() {
        let am = |t: &str| read_time(t, false);
        assert_eq!(am("9").as_deref(), Some("09:00"));
        assert_eq!(am("930").as_deref(), Some("09:30"));
        assert_eq!(am("9:30").as_deref(), Some("09:30"));
        assert_eq!(am("0930").as_deref(), Some("09:30"));
        assert_eq!(am("9:30 PM").as_deref(), Some("21:30"));
        assert_eq!(am("930p").as_deref(), Some("21:30"));
        assert_eq!(am("2130").as_deref(), Some("21:30"));
        assert_eq!(am("12").as_deref(), Some("12:00"));
        assert_eq!(am("12a").as_deref(), Some("00:00"));
        assert_eq!(am("0").as_deref(), Some("00:00"));
        // As the flap has it, unless said.
        assert_eq!(read_time("930", true).as_deref(), Some("21:30"));
        assert_eq!(read_time("930a", true).as_deref(), Some("09:30"));
        for bad in [
            "", "noon", "9:3", "960", "24", "13p", "12345", "9:30x", ":30",
        ] {
            assert_eq!(am(bad), None, "{bad}");
        }
    }

    #[test]
    fn sets_times_as_typed_and_flipped() {
        let mut form = chosen();
        // No time yet: nothing to flip.
        assert!(!form.set("after_ampm", ""));
        assert!(form.set("after_text", "945"));
        assert_eq!(form.after.as_deref(), Some("09:45"));
        assert_eq!(form.time_text("after"), "9:45");
        assert!(form.set("after_ampm", ""));
        assert_eq!(form.after.as_deref(), Some("21:45"));
        // Typed again, the flap's PM holds.
        assert!(form.set("after_text", "10"));
        assert_eq!(form.after.as_deref(), Some("22:00"));
        assert_eq!(form.time_parts("after"), Some((10, 0, true)));
        // Not a time: no change.
        assert!(!form.set("after_text", "soon"));
        // Moved to the other end, and back.
        assert!(form.set("swap_times", ""));
        assert_eq!(
            (form.after.as_deref(), form.arrive_by.as_deref()),
            (None, Some("22:00"))
        );
        assert!(form.set("swap_times", ""));
        assert_eq!(
            (form.after.as_deref(), form.arrive_by.as_deref()),
            (Some("22:00"), None)
        );
        // Empty clears it; back by keeps one.
        assert!(form.set("after_text", ""));
        assert_eq!(form.after, None);
        assert!(!form.set("swap_times", ""));
        form.set("return", "back_by");
        assert!(form.set("back_by_ampm", ""));
        assert_eq!(form.back, Return::BackBy("06:00".into()));
        assert!(!form.set("back_by_text", ""));
        assert_eq!(form.time_text("back_by"), "6:00");
    }

    #[test]
    fn says_how_it_stands() {
        let form = chosen();
        let status = |form: &TripForm, plan| view(form, known(), 0, plan, &WORDS).status;
        assert!(status(&TripForm::default(), None).starts_with("Choose"));
        assert!(!view(&TripForm::default(), known(), 0, None, &WORDS).can_plan);
        assert!(status(&form, None).starts_with("Press Plan"));
        assert!(status(&form, Some(Loaded::Pending)).starts_with("Finding"));
        assert!(status(&form, Some(Loaded::Missing)).starts_with("No plan"));
        let missing = |why: &str| {
            let known = Known {
                why_missing: Some(why.into()),
                ..known()
            };
            view(&form, known, 0, Some(Loaded::Missing), &WORDS).status
        };
        assert!(missing(NOT_READY).starts_with("Still loading"));
        assert_eq!(
            missing("WSF hasn't published schedules for 2027-04-01 yet"),
            "No plan for this: WSF hasn't published schedules for 2027-04-01 yet."
        );
        assert!(missing("HTTP 502").ends_with("Press Plan to try again."));
        let none = plan_of(vec![]);
        assert!(status(&form, Some(Loaded::Here(&none))).starts_with("No way by car"));
        // Before a plan, the days from what's known.
        let view = view(&form, known(), 0, None, &WORDS);
        assert_eq!(view.first_date.as_deref(), Some("2026-12-09"));
        assert!(view.can_plan && view.options.is_empty());
        assert_eq!(lit_pairs(&none, 0), [(9, 20)]);
    }

    #[test]
    fn says_the_day_where_its_another() {
        // Asked for Wednesday; the only boat is Thursday's.
        let mut plan = plan();
        let day_ms = 86_400_000;
        let there = &mut plan.options[0].there[0];
        there.departs_ms += day_ms;
        there.arrives_ms += day_ms;
        let view = view(&chosen(), known(), 0, Some(Loaded::Here(&plan)), &WORDS);
        assert_eq!(view.options[0].heading, "Thu, 8:15 → 9:40");
    }

    #[test]
    fn says_whos_going() {
        let mut form = chosen();
        assert_eq!(party(&form), "Car, under 22 ft, and driver");
        form.set("vehicle", "motorcycle");
        form.set("senior_driver", "true");
        form.set("adults", "2");
        form.set("youth", "1");
        assert_eq!(
            party(&form),
            "Motorcycle and senior driver, 2 adults, 1 youth"
        );
        let plan = plan();
        assert!(view(&form, known(), 0, Some(Loaded::Here(&plan)), &WORDS).party_changed);
        assert!(!view(&chosen(), known(), 0, Some(Loaded::Here(&plan)), &WORDS).party_changed);
    }

    #[test]
    fn writes_durations_and_fares() {
        assert_eq!(duration(45 * 60_000), "45 min");
        assert_eq!(duration(3 * 3_600_000), "3 h");
        assert_eq!(duration(225 * 60_000), "3 h 45 min");
        assert_eq!(dollars(2565), "$25.65");
        assert_eq!(dollars(5), "$0.05");
    }
}
