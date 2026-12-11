//! WSF's fares: each pair of terminals' one-way fares for every trip date
//! WSF has published fares for, served as `/fares?from=…&to=…&date=…` with
//! what a party pays, and kept for the trip planner.
//!
//! Fares change by season, not by day, so rather than fetching every date
//! (a large answer each) the dates are sampled a week apart and each change
//! between samples narrowed down to its day; a change that's undone within
//! the week between two samples would be missed. Loaded when the server
//! starts, and again when the last date published moves, or WSF's fares
//! flush date does (at most every few hours).
//!
//! A round trip costs the two one-way fares: WSF collects each fare on one
//! side of a crossing only (the other direction's items are 0), and its own
//! round-trip fares are the two one-way fares added (checked against its
//! answer of 2026-12-09).

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail};
use ferry_model::api::{FareItem, Fares, Party, Quote, QuoteLine, Vehicle};
use serde::{Deserialize, Serialize};

use crate::calendar::{date_of, day_of, pacific_day};
use crate::http::AppState;
use crate::snapshot;
use crate::wsf::{self, Wsf};

/// How often to look for changed fares, and after a failed load, how soon
/// to try again.
const CHECK: Duration = Duration::from_secs(3600);
const RETRY: Duration = Duration::from_secs(300);
/// The soonest a moved flush date reloads the fares.
const RELOAD_MS: i64 = 6 * 3_600_000;
/// Days between the dates sampled for a change of fares.
const SAMPLE_DAYS: i64 = 7;
/// A pause between dates, to go easy on WSF.
const PAUSE: Duration = Duration::from_secs(1);
/// The most passengers of each kind a party can name.
pub const MAX_PASSENGERS: u32 = 20;

/// WSF's fare line item ids: passengers, and each vehicle with its driver
/// (and with a senior or disabled driver).
const ADULT: u32 = 1;
const SENIOR: u32 = 2;
const YOUTH: u32 = 3;
const PASSENGER: &str = "Passenger";

/// One day's fares, by (from, to) terminal.
pub type Table = BTreeMap<(u32, u32), Crossing>;

/// The fares from one terminal to another.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Crossing {
    /// Where WSF collects which fares, in its words.
    pub collection: String,
    pub items: Vec<FareItem>,
}

/// The days from `first` on that one table of fares holds for.
#[derive(Debug)]
pub struct Season {
    pub first: i64,
    pub table: Arc<Table>,
}

/// The fares as loaded: each season's, through the last day published.
#[derive(Debug)]
pub struct FareSeasons {
    pub seasons: Vec<Season>,
    /// The last day fares are published for (a day number).
    pub thru: i64,
    /// WSF's fares flush date when loaded, and when that was (epoch ms).
    flushed_ms: Option<i64>,
    at_ms: i64,
}

/// A season as kept: its first day, and its table as pairs.
type SeasonSnapshot = (i64, Vec<((u32, u32), Crossing)>);

/// Fares as snapshot.rs keeps them: each season's first day and table (as
/// pairs, JSON's keys being text), and the rest of `FareSeasons`.
#[derive(Serialize, Deserialize)]
pub struct FaresSnapshot {
    seasons: Vec<SeasonSnapshot>,
    thru: i64,
    flushed_ms: Option<i64>,
    at_ms: i64,
}

impl FareSeasons {
    pub fn snapshot(&self) -> FaresSnapshot {
        FaresSnapshot {
            seasons: (self.seasons.iter())
                .map(|s| {
                    (
                        s.first,
                        s.table.iter().map(|(k, v)| (*k, v.clone())).collect(),
                    )
                })
                .collect(),
            thru: self.thru,
            flushed_ms: self.flushed_ms,
            at_ms: self.at_ms,
        }
    }

    pub fn from_snapshot(snapshot: FaresSnapshot) -> Self {
        FareSeasons {
            seasons: (snapshot.seasons.into_iter())
                .map(|(first, table)| Season {
                    first,
                    table: Arc::new(table.into_iter().collect()),
                })
                .collect(),
            thru: snapshot.thru,
            flushed_ms: snapshot.flushed_ms,
            at_ms: snapshot.at_ms,
        }
    }
}

/// Why there are no fares to show: a code for `ApiError` and why.
#[derive(Debug, PartialEq)]
pub struct NoFares {
    pub code: &'static str,
    pub message: String,
}

impl FareSeasons {
    /// The table for the day `day`, if it's one fares are published for.
    pub fn table(&self, day: i64) -> Option<&Table> {
        if day > self.thru {
            return None;
        }
        let season = self.seasons.iter().rev().find(|s| s.first <= day)?;
        Some(&season.table)
    }

    /// The fares from `from` to `to` on `date`, and what `party` pays,
    /// asked on the day `today`.
    pub fn fares(
        &self,
        from: u32,
        to: u32,
        date: &str,
        party: Party,
        today: i64,
    ) -> Result<Fares, NoFares> {
        let thru = date_of(self.thru);
        let day = day_of(date).filter(|&day| day >= today);
        let Some(table) = day.and_then(|day| self.table(day)) else {
            let message = format!("Fares are published from {} through {thru}", date_of(today));
            return Err(NoFares {
                code: "no_fares",
                message,
            });
        };
        let Some(crossing) = table.get(&(from, to)) else {
            return Err(NoFares {
                code: "not_found",
                message: format!("No fares from terminal {from} to {to}"),
            });
        };
        Ok(Fares {
            from,
            to,
            date: date.to_string(),
            collection: crossing.collection.clone(),
            items: crossing.items.clone(),
            quote: quote(&crossing.items, &party),
            party,
            fares_thru: thru,
        })
    }
}

/// The item a vehicle and its driver pay.
fn vehicle_item(vehicle: Vehicle, senior_driver: bool) -> u32 {
    match (vehicle, senior_driver) {
        (Vehicle::Car, false) => 178,
        (Vehicle::Car, true) => 189,
        (Vehicle::SmallCar, false) => 168,
        (Vehicle::SmallCar, true) => 188,
        (Vehicle::Motorcycle, false) => 13,
        (Vehicle::Motorcycle, true) => 14,
    }
}

/// What `party` pays for a crossing with fares `items`; None when one it
/// needs isn't sold there. Where no passenger fares are sold at all
/// (between the San Juan islands) passengers ride free.
pub fn quote(items: &[FareItem], party: &Party) -> Option<Quote> {
    let find = |id| items.iter().find(|i| i.id == id);
    let vehicle = find(vehicle_item(party.vehicle, party.senior_driver))?;
    let mut lines = vec![QuoteLine {
        item: Some(vehicle.id),
        name: vehicle.name.clone(),
        count: 1,
        cents: vehicle.cents,
    }];
    let sold = items.iter().any(|i| i.category == PASSENGER);
    let passengers = [
        (ADULT, party.adults, "Adult"),
        (SENIOR, party.seniors, "Senior / Disability"),
        (YOUTH, party.youth, "Youth"),
    ];
    for (id, count, name) in passengers {
        if count == 0 {
            continue;
        }
        lines.push(match find(id) {
            Some(item) => QuoteLine {
                item: Some(id),
                name: item.name.clone(),
                count,
                cents: item.cents * count,
            },
            None if !sold => QuoteLine {
                item: None,
                name: name.to_string(),
                count,
                cents: 0,
            },
            None => return None,
        });
    }
    let cents = lines.iter().map(|l| l.cents).sum();
    Some(Quote { lines, cents })
}

/// The party asked about: `vehicle` (`car`, `small_car` or `motorcycle`),
/// `senior_driver`, and passengers besides the driver (`adults`, `seniors`,
/// `youth`). A car with its driver alone unless said otherwise.
pub fn parse_party(params: &HashMap<String, String>) -> Result<Party, String> {
    let vehicle = match params.get("vehicle").map(String::as_str) {
        None | Some("car") => Vehicle::Car,
        Some("small_car") => Vehicle::SmallCar,
        Some("motorcycle") => Vehicle::Motorcycle,
        Some(_) => return Err("vehicle is car, small_car or motorcycle".to_string()),
    };
    let senior_driver = match params.get("senior_driver").map(String::as_str) {
        None | Some("false") => false,
        Some("true") => true,
        Some(_) => return Err("senior_driver is true or false".to_string()),
    };
    let count = |name: &str| match params.get(name) {
        None => Ok(0),
        Some(n) => (n.parse().ok())
            .filter(|&n| n <= MAX_PASSENGERS)
            .ok_or_else(|| format!("{name} is a whole number from 0 to {MAX_PASSENGERS}")),
    };
    Ok(Party {
        vehicle,
        senior_driver,
        adults: count("adults")?,
        seniors: count("seniors")?,
        youth: count("youth")?,
    })
}

/// The seasons from day `first` through `last`, with each day's table from
/// `fetch`: days `SAMPLE_DAYS` apart and the last, then between any two
/// that differ, the day halfway, until each change is down to its day.
async fn seasons<F, Fut>(first: i64, last: i64, mut fetch: F) -> Result<Vec<Season>>
where
    F: FnMut(i64) -> Fut,
    Fut: Future<Output = Result<Table>>,
{
    if last < first {
        bail!("no days with fares");
    }
    let mut known: BTreeMap<i64, Arc<Table>> = BTreeMap::new();
    let samples = (first..last).step_by(SAMPLE_DAYS as usize).chain([last]);
    for day in samples {
        known.insert(day, Arc::new(fetch(day).await?));
    }
    loop {
        let days: Vec<(&i64, &Arc<Table>)> = known.iter().collect();
        let between = days
            .windows(2)
            .find(|w| w[1].0 - w[0].0 > 1 && w[0].1 != w[1].1)
            .map(|w| (w[0].0 + w[1].0) / 2);
        let Some(day) = between else { break };
        known.insert(day, Arc::new(fetch(day).await?));
    }
    let mut seasons: Vec<Season> = Vec::new();
    for (day, table) in known {
        if seasons.last().is_none_or(|s| s.table != table) {
            seasons.push(Season { first: day, table });
        }
    }
    Ok(seasons)
}

/// Whether to load the fares, the last day published being `last` and
/// WSF's flush date `flushed_ms`, at `now_ms`: the first time, when that
/// last day moves, and when the flush date does, but not within
/// `RELOAD_MS` of the last load.
fn due(held: Option<&FareSeasons>, last: i64, flushed_ms: Option<i64>, now_ms: i64) -> bool {
    match held {
        None => true,
        Some(h) if h.thru != last => true,
        Some(h) => {
            flushed_ms.is_some() && flushed_ms != h.flushed_ms && now_ms - h.at_ms >= RELOAD_MS
        }
    }
}

/// The fares, if they're due (see `due`).
async fn check(wsf: &Wsf, held: Option<&FareSeasons>, now_ms: i64) -> Result<Option<FareSeasons>> {
    let range = wsf.get("fares/rest/validdaterange").await?;
    let Some((from_ms, thru_ms)) = wsf::parse_valid_range(&range.body) else {
        bail!("fares/rest/validdaterange: no dates");
    };
    let (first, last) = (pacific_day(from_ms), pacific_day(thru_ms));
    let flushed_ms = match wsf.get("fares/rest/cacheflushdate").await {
        Ok(f) => wsf::parse_flush_date(&f.body),
        Err(e) => {
            tracing::warn!("couldn't check the fares: {e:#}");
            None
        }
    };
    if !due(held, last, flushed_ms, now_ms) {
        return Ok(None);
    }
    let seasons = seasons(first, last, |day| async move {
        let path = format!("fares/rest/farelineitemsverbose/{}", date_of(day));
        let table = wsf::parse_fares(&wsf.get(&path).await?.body)?;
        tokio::time::sleep(PAUSE).await;
        Ok(table)
    })
    .await?;
    Ok(Some(FareSeasons {
        seasons,
        thru: last,
        flushed_ms,
        at_ms: now_ms,
    }))
}

/// Keeps the fares current (see the top of this file).
pub fn spawn(wsf: Arc<Wsf>, state: Arc<AppState>) {
    tokio::spawn(async move {
        loop {
            let held = state.fares();
            let wait = match check(&wsf, held.as_deref(), wsf::now_ms()).await {
                Ok(Some(fares)) => {
                    let starts: Vec<String> =
                        (fares.seasons.iter()).map(|s| date_of(s.first)).collect();
                    tracing::info!(
                        thru = date_of(fares.thru),
                        seasons = ?starts,
                        "fares loaded"
                    );
                    snapshot::keep(&state, snapshot::FARES, &fares.snapshot());
                    state.set_fares(fares);
                    CHECK
                }
                Ok(None) => CHECK,
                Err(e) => {
                    tracing::warn!("fares not loaded: {e:#}; retrying in {RETRY:?}");
                    RETRY
                }
            };
            tokio::time::sleep(wait).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calendar::days_from_civil;

    /// WSF's answer for 2026-12-10, saved on 2026-12-09.
    const ANSWER: &str =
        include_str!("../../../tools/dev/offline/answers/fares_rest_farelineitemsverbose.json");

    fn table() -> Table {
        wsf::parse_fares(ANSWER).unwrap()
    }

    fn cents(items: &[FareItem], id: u32) -> Option<u32> {
        items.iter().find(|i| i.id == id).map(|i| i.cents)
    }

    fn party(vehicle: Vehicle, adults: u32) -> Party {
        Party {
            vehicle,
            adults,
            ..Party::default()
        }
    }

    #[test]
    fn reads_wsfs_fares() {
        let table = table();
        assert_eq!(table.len(), 38);
        let edmonds = &table[&(8, 12)];
        assert_eq!(cents(&edmonds.items, ADULT), Some(1135));
        assert_eq!(cents(&edmonds.items, 178), Some(2025));
        let adult = edmonds.items.iter().find(|i| i.id == ADULT).unwrap();
        assert_eq!(adult.name, "Adult (age 19 - 64)");
        // Markup dropped from the names, passes left out.
        let senior = edmonds.items.iter().find(|i| i.id == SENIOR).unwrap();
        assert_eq!(senior.name, "Senior (age 65 & over) / Disability");
        assert!(!edmonds.items.iter().any(|i| i.name.contains("Pass")));
        // Passengers pay going west only; cars both ways.
        let kingston = &table[&(12, 8)];
        assert_eq!(cents(&kingston.items, ADULT), Some(0));
        assert_eq!(cents(&kingston.items, 178), Some(2025));
        let coupeville = &table[&(11, 17)];
        assert!(
            coupeville
                .collection
                .contains("collected at Coupeville, while")
        );
    }

    #[test]
    fn quotes_a_party() {
        let table = table();
        let edmonds = &table[&(8, 12)].items;
        let alone = quote(edmonds, &Party::default()).unwrap();
        assert_eq!(alone.cents, 2025);
        assert_eq!(alone.lines.len(), 1);
        let family = Party {
            senior_driver: true,
            adults: 1,
            youth: 2,
            ..Party::default()
        };
        let quoted = quote(edmonds, &family).unwrap();
        assert_eq!(quoted.cents, 1740 + 1135);
        assert_eq!(quoted.lines[2].count, 2);
        // Back the other way, only the car pays.
        assert_eq!(quote(&table[&(12, 8)].items, &family).unwrap().cents, 1740);
        assert_eq!(
            quote(edmonds, &party(Vehicle::SmallCar, 0)).unwrap().cents,
            1605
        );
        // Between the islands, no passenger fares are sold: they ride free.
        let orcas = quote(&table[&(15, 10)].items, &party(Vehicle::Car, 2)).unwrap();
        assert_eq!(orcas.cents, 3065);
        assert_eq!((orcas.lines[1].item, orcas.lines[1].cents), (None, 0));
        // A passenger fare missing where others are sold isn't free.
        let mut items = edmonds.clone();
        items.retain(|i| i.id != ADULT);
        assert_eq!(quote(&items, &party(Vehicle::Car, 1)), None);
        items.retain(|i| i.id != 178);
        assert_eq!(quote(&items, &Party::default()), None);
    }

    #[test]
    fn round_trips_cost_the_two_one_way_fares() {
        // WSF's own round trip, Fauntleroy to Vashon, is $25.65 by car:
        // paid going over, nothing coming back.
        let table = table();
        let going = quote(&table[&(9, 22)].items, &Party::default()).unwrap();
        let back = quote(&table[&(22, 9)].items, &Party::default()).unwrap();
        assert_eq!((going.cents, back.cents), (2565, 0));
    }

    #[test]
    fn reads_the_party_asked_about() {
        let params = |pairs: &[(&str, &str)]| -> HashMap<String, String> {
            (pairs.iter())
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        assert_eq!(parse_party(&params(&[])), Ok(Party::default()));
        let asked = params(&[
            ("vehicle", "motorcycle"),
            ("senior_driver", "true"),
            ("adults", "1"),
            ("seniors", "2"),
            ("youth", "3"),
        ]);
        let expected = Party {
            vehicle: Vehicle::Motorcycle,
            senior_driver: true,
            adults: 1,
            seniors: 2,
            youth: 3,
        };
        assert_eq!(parse_party(&asked), Ok(expected));
        assert!(parse_party(&params(&[("vehicle", "boat")])).is_err());
        assert!(parse_party(&params(&[("adults", "-1")])).is_err());
        assert!(parse_party(&params(&[("youth", "21")])).is_err());
        assert!(parse_party(&params(&[("senior_driver", "yes")])).is_err());
    }

    /// A table telling fares apart by the adult fare alone.
    fn priced(cents: u32) -> Table {
        let item = FareItem {
            id: ADULT,
            name: "Adult".into(),
            category: PASSENGER.into(),
            cents,
        };
        let crossing = Crossing {
            collection: String::new(),
            items: vec![item],
        };
        Table::from([((8, 12), crossing)])
    }

    #[tokio::test]
    async fn finds_the_days_fares_change() {
        let first = days_from_civil(2026, 12, 9);
        let last = first + 100;
        // Up on day 30, and again on day 31; then down on day 71.
        let price = |day: i64| match day - first {
            ..30 => 100,
            30 => 120,
            31..71 => 130,
            _ => 110,
        };
        let mut asked = Vec::new();
        let found = seasons(first, last, |day| {
            asked.push(day);
            std::future::ready(Ok(priced(price(day))))
        })
        .await
        .unwrap();
        let starts: Vec<(i64, u32)> = (found.iter())
            .map(|s| (s.first - first, s.table[&(8, 12)].items[0].cents))
            .collect();
        assert_eq!(starts, [(0, 100), (30, 120), (31, 130), (71, 110)]);
        // 16 samples, and a few more to narrow each change down.
        assert!(asked.len() < 30, "{}", asked.len());
        let held = FareSeasons {
            seasons: found,
            thru: last,
            flushed_ms: None,
            at_ms: 0,
        };
        let on = |d: i64| held.table(first + d).map(|t| t[&(8, 12)].items[0].cents);
        assert_eq!(
            (on(29), on(30), on(31), on(100)),
            (Some(100), Some(120), Some(130), Some(110))
        );
        assert_eq!(on(101), None);
    }

    #[test]
    fn serves_fares_for_published_days_only() {
        let today = days_from_civil(2026, 12, 9);
        let held = FareSeasons {
            seasons: vec![Season {
                first: today,
                table: Arc::new(table()),
            }],
            thru: today + 100,
            flushed_ms: None,
            at_ms: 0,
        };
        let fares = held.fares(8, 12, "2026-12-24", Party::default(), today);
        assert_eq!(fares.unwrap().quote.map(|q| q.cents), Some(2025));
        let code = |date, from| {
            held.fares(from, 12, date, Party::default(), today)
                .unwrap_err()
                .code
        };
        assert_eq!(code("2026-12-08", 8), "no_fares");
        assert_eq!(code("2027-03-20", 8), "no_fares");
        assert_eq!(code("2026-12-24", 3), "not_found");
    }

    #[test]
    fn reloads_when_the_fares_move() {
        let held = FareSeasons {
            seasons: Vec::new(),
            thru: 100,
            flushed_ms: Some(1),
            at_ms: 0,
        };
        assert!(due(None, 100, None, 0));
        assert!(due(Some(&held), 101, Some(1), 1));
        assert!(!due(Some(&held), 100, Some(1), RELOAD_MS));
        assert!(!due(Some(&held), 100, Some(2), RELOAD_MS - 1));
        assert!(due(Some(&held), 100, Some(2), RELOAD_MS));
        // Not knowing the flush date isn't taken for a move.
        assert!(!due(Some(&held), 100, None, RELOAD_MS));
    }
}
