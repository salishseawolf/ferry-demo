//! Planning a trip in the finder's plan mode (docs/trip-planner.md, phase
//! 7): where from and where to, stops on the way, the choices that go with
//! them (the day, when to set out, coming back, who's going), and the ways
//! to go the server offers (`/plan`), as the details show them.

use ferry_model::api::{Plan, PlanConnection, PlanLeg, PlanOption, PlanTrip, Vehicle};

use crate::finder::Loaded;

/// A stay until asked otherwise (hours), and a time to be back by.
const STAY_HOURS: u32 = 3;
const BACK_BY: &str = "18:00";
/// The longest stay offered (hours): the server's limit.
pub const MAX_STAY_HOURS: u32 = 72;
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
/// A chance of a miss this small reads as connections that hold.
const SMALL_CHANCE: f64 = 0.02;

/// Coming back, or not.
#[derive(Clone, Debug, PartialEq)]
pub enum Return {
    OneWay,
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
    pub from: Option<u32>,
    pub to: Option<u32>,
    pub stops: Vec<StopChoice>,
    /// The trip day (`2026-12-24`); None for today.
    pub date: Option<String>,
    /// When the car can be at the first terminal (`09:30`); None for now,
    /// or another day's start.
    pub after: Option<String>,
    pub back: Return,
    pub vehicle: Vehicle,
    pub senior_driver: bool,
    pub adults: u32,
    pub seniors: u32,
    pub youth: u32,
}

impl Default for TripForm {
    fn default() -> Self {
        Self {
            from: None,
            to: None,
            stops: Vec::new(),
            date: None,
            after: None,
            back: Return::OneWay,
            vehicle: Vehicle::Car,
            senior_driver: false,
            adults: 0,
            seniors: 0,
            youth: 0,
        }
    }
}

impl TripForm {
    /// The plan's address, once there's somewhere from and somewhere to.
    /// Stops not yet picked are left out.
    pub fn url(&self) -> Option<String> {
        let (from, to) = (self.from?, self.to?);
        let mut url = format!("api/v1/plan?from={from}&to={to}");
        let mut add = |name: &str, value: &str| url += &format!("&{name}={value}");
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
        match &self.back {
            Return::OneWay => {}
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
        Some(url)
    }

    /// The trip as a heading: "Fauntleroy → Vashon Island → Southworth",
    /// the ends not yet picked left as "…".
    pub fn title(&self, name: &dyn Fn(u32) -> String) -> String {
        if self.from.is_none() && self.to.is_none() {
            return "Plan a trip".into();
        }
        let named = |t: Option<u32>| t.map_or_else(|| "…".to_string(), name);
        let stops = self.stops.iter().filter_map(|s| s.terminal).map(name);
        let all: Vec<String> = std::iter::once(named(self.from))
            .chain(stops)
            .chain([named(self.to)])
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
            ("swap", _) => {
                std::mem::swap(&mut self.from, &mut self.to);
                self.stops.reverse();
            }
            ("date", _) => self.date = Some(value.to_string()).filter(|d| !d.is_empty()),
            ("after", _) => self.after = clock(value),
            ("return", _) => {
                self.back = match value {
                    "stay" => Return::Stay(STAY_HOURS),
                    "back_by" => Return::BackBy(BACK_BY.to_string()),
                    _ => Return::OneWay,
                }
            }
            ("stay_hours", _) => {
                if let Some(h) = value.parse::<u32>().ok().filter(|h| *h >= 1) {
                    self.back = Return::Stay(h.min(MAX_STAY_HOURS));
                }
            }
            ("back_by", _) => {
                if let Some(c) = clock(value) {
                    self.back = Return::BackBy(c);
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
            ("adults", _) => self.adults = count(value).unwrap_or(self.adults),
            ("seniors", _) => self.seniors = count(value).unwrap_or(self.seniors),
            ("youth", _) => self.youth = count(value).unwrap_or(self.youth),
            _ => {}
        }
        *self != was
    }

    /// A terminal picked on the map while planning: where from, if that's
    /// not chosen yet, or else where to, if that's not. Says whether it
    /// was taken.
    pub fn pick(&mut self, terminal: u32) -> bool {
        let slot = if self.from.is_none() {
            &mut self.from
        } else if self.to.is_none() && self.from != Some(terminal) {
            &mut self.to
        } else {
            return false;
        };
        *slot = Some(terminal);
        true
    }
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
    /// Still finding, nothing found, or why not.
    pub status: String,
    pub options: Vec<OptionView>,
    pub chosen: usize,
}

/// One way to go, as listed.
#[derive(Clone, Debug, PartialEq)]
pub struct OptionView {
    /// "8:15 AM → 9:50 AM", with the day where it's not the one asked
    /// for ("Dec 10, 3:50 PM → 4:20 PM").
    pub heading: String,
    /// "2 ferries · $33.25".
    pub summary: String,
    /// The chance of a missed connection, in words, where there are any.
    pub risk: Option<String>,
    pub risky: bool,
    /// The way there, its stops included.
    pub out: Vec<Step>,
    /// "3 h 45 min at Vashon Island", then the way back.
    pub stay: Option<String>,
    pub back: Vec<Step>,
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
    /// Time at a stop on the way.
    Stop,
}

/// How to write what the details show: a terminal's name, a time ("5:03
/// PM"), and a day ("Dec 10").
pub struct Words<'a> {
    pub name: &'a dyn Fn(u32) -> String,
    pub clock: &'a dyn Fn(f64) -> String,
    pub day: &'a dyn Fn(f64) -> String,
}

/// The details for a trip, from the plan as it stands; `terminals` are
/// those to choose from.
pub fn view(
    form: &TripForm,
    terminals: Vec<(u32, String)>,
    chosen: usize,
    plan: Loaded<Plan>,
    words: &Words,
) -> PlanView {
    let mut view = PlanView {
        form: form.clone(),
        terminals,
        first_date: None,
        last_date: None,
        party: party(form),
        party_changed: party(form) != party(&TripForm::default()),
        status: String::new(),
        options: Vec::new(),
        chosen,
    };
    if form.url().is_none() {
        view.status = "Choose where from and where to.".into();
        return view;
    }
    match plan {
        Loaded::Pending => view.status = "Finding ways to go…".into(),
        Loaded::Missing => {
            view.status = "No plan for this: the day may not be published yet, or the \
                           server is busy. Try another day, or again shortly."
                .into();
        }
        Loaded::Here(plan) => {
            view.first_date = Some(plan.today.clone());
            view.last_date = plan.published_thru.clone();
            let asked_day = (words.day)(plan.ready_ms as f64);
            view.options = (plan.options.iter())
                .map(|o| option(o, &(words.name)(plan.to), &asked_day, words))
                .collect();
            view.chosen = chosen.min(view.options.len().saturating_sub(1));
            if view.options.is_empty() {
                view.status = match form.back {
                    Return::OneWay => "No way by car from the time asked on this day.",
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

/// The terminal pairs to light on the map for option `chosen`: each
/// leg's, there and back.
pub fn lit_pairs(plan: &Plan, chosen: usize) -> Vec<(u32, u32)> {
    let Some(option) = plan.options.get(chosen).or(plan.options.first()) else {
        return vec![(plan.from, plan.to)];
    };
    let trips = option.there.iter().chain(&option.back);
    trips
        .flat_map(|t| &t.legs)
        .map(|l| (l.from, l.to))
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
    let mut summary = vec![if ferries == 1 {
        "1 ferry".to_string()
    } else {
        format!("{ferries} ferries")
    }];
    let between_ms: i64 = trips.iter().map(|t| t.wait_ms).sum();
    if between_ms > 0 {
        summary.push(format!("{} between boats", duration(between_ms)));
    }
    summary.push(o.fare_cents.map_or_else(|| "fare unknown".into(), dollars));
    let changes: usize = trips.iter().map(|t| t.connections.len()).sum();
    let risk = (changes > 0).then(|| match o.miss_chance {
        Some(p) if p < SMALL_CHANCE => "Connections are usually made".to_string(),
        Some(p) => format!("About 1 in {:.0} chance of missing a connection", 1.0 / p),
        None => "No record yet to judge the connections by".to_string(),
    });
    let first = &o.there[0];
    let last = trips[trips.len() - 1];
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
    OptionView {
        heading: format!(
            "{} → {}",
            when(first.departs_ms, asked_day),
            when(last.arrives_ms, &(words.day)(first.departs_ms as f64))
        ),
        summary: summary.join(" · "),
        risky: o.miss_chance.is_some_and(|p| p >= SMALL_CHANCE),
        risk,
        out,
        stay: o.stay_ms.map(|ms| format!("{} at {to}", duration(ms))),
        back: o
            .back
            .as_ref()
            .map_or_else(Vec::new, |b| steps(b, true, words)),
    }
}

/// A trip's lines: being there (`first` of a way, else it follows a
/// stop's), then each ferry and each change between.
fn steps(trip: &PlanTrip, first: bool, words: &Words) -> Vec<Step> {
    let (name, clock) = (words.name, words.clock);
    let start = &trip.legs[0];
    let verb = if first { "Be at" } else { "Back in line at" };
    let mut steps = vec![Step {
        kind: StepKind::Start,
        text: format!(
            "{verb} {} by {}",
            name(start.from),
            clock(trip.arrive_by_ms as f64)
        ),
        details: Vec::new(),
    }];
    for (i, leg) in trip.legs.iter().enumerate() {
        steps.push(ferry(leg, words));
        if let Some(c) = trip.connections.get(i) {
            steps.push(change(c, leg, words));
        }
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

fn change(c: &PlanConnection, incoming: &PlanLeg, words: &Words) -> Step {
    let (name, clock) = (words.name, words.clock);
    let ashore = duration(c.arrive_by_ms - incoming.arrives_ms);
    let mut details = vec![match c.miss_chance {
        Some(p) if p < SMALL_CHANCE => {
            format!("Made in nearly all of {} past sailings", c.observations)
        }
        Some(p) => format!(
            "Missed about 1 in {:.0}, from {} past sailings",
            1.0 / p,
            c.observations
        ),
        None => "No record yet of how late the boat in runs".into(),
    }];
    if c.few_observations && c.observations > 0 {
        details.push("Few sailings to go on".into());
    }
    if let Some(next) = c.next_departs_ms {
        details.push(format!(
            "If missed, the next boat is at {}",
            clock(next as f64)
        ));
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
            mode: Mode::Car,
            party: Party::default(),
            stops: vec![],
            stay: None,
            options,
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
        let view = view(&chosen(), vec![], 3, Loaded::Here(&plan), &WORDS);
        assert_eq!(view.chosen, 0);
        assert_eq!(
            (view.first_date.as_deref(), view.last_date.as_deref()),
            (Some("2026-12-10"), Some("2027-03-20"))
        );
        let o = &view.options[0];
        assert_eq!(o.heading, "8:15 → 9:40");
        assert_eq!(o.summary, "2 ferries · 45 min between boats · $20.00");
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
            ]
        );
        assert_eq!(
            o.out[2].details,
            [
                "Missed about 1 in 8, from 8 past sailings",
                "Few sailings to go on",
                "If missed, the next boat is at 11:00",
            ]
        );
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
        let view = view(&chosen(), vec![], 0, Loaded::Here(&plan), &WORDS);
        let o = &view.options[0];
        let kinds: Vec<StepKind> = o.out.iter().map(|s| s.kind).collect();
        use StepKind::*;
        assert_eq!(kinds, [Start, Ferry, Stop, Start, Ferry]);
        assert_eq!(o.out[2].text, "1 h 40 min at Vashon Island");
        assert_eq!(o.out[3].text, "Back in line at Vashon Island by 10:15");
        assert_eq!(o.summary, "2 ferries · $20.00");
        assert_eq!(o.risk, None);
    }

    #[test]
    fn says_how_it_stands() {
        let form = chosen();
        let status = |form: &TripForm, plan| view(form, vec![], 0, plan, &WORDS).status;
        assert!(status(&TripForm::default(), Loaded::Pending).starts_with("Choose"));
        assert!(status(&form, Loaded::Pending).starts_with("Finding"));
        assert!(status(&form, Loaded::Missing).starts_with("No plan"));
        let none = plan_of(vec![]);
        assert!(status(&form, Loaded::Here(&none)).starts_with("No way by car"));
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
        let view = view(&chosen(), vec![], 0, Loaded::Here(&plan), &WORDS);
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
        assert!(view(&form, vec![], 0, Loaded::Here(&plan), &WORDS).party_changed);
        assert!(!view(&chosen(), vec![], 0, Loaded::Here(&plan), &WORDS).party_changed);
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
