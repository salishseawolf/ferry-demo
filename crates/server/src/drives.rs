//! Drives between terminals for the trip planner (docs/trip-planner.md,
//! phase 2): free-flow minutes routed by us over OpenStreetMap
//! (`tools/drives/build.sh` writes `data/drives.json`), padded for traffic
//! by when the drive starts: more at the busy times the ferry advice knows
//! (weekday commutes, Friday afternoons, weekend days, holidays).

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use ferry_model::api::{NetworkDrive, NetworkRoad};
use serde::Deserialize;

use crate::calendar::{busy, holiday, pacific_day, pacific_minute};

/// Free-flow times this many times over at busy times, and otherwise.
const BUSY_FACTOR: f64 = 1.4;
const OTHER_FACTOR: f64 = 1.0;
/// To get off one boat and into the next line, on top of the drive.
const DOCK_MIN: f64 = 10.0;
const MINUTE_MS: i64 = 60_000;

/// A drive as planned: how long, padded, whether for a busy time (served
/// as `rush`), and its toll.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Drive {
    pub ms: i64,
    pub rush: bool,
    pub toll_cents: u32,
}

/// The Tacoma Narrows Bridge's toll, eastbound only, for a car (two axles)
/// without a pass, paid at the booth: $5.50 since October 2022 (WSTC;
/// $4.50 with a Good To Go! pass, $6.50 by mail).
pub const NARROWS_TOLL_CENTS: u32 = 550;

/// The drives between terminals, by road alone.
#[derive(Clone, Debug, Default)]
pub struct Drives {
    /// Free-flow minutes from each terminal to each one within reach.
    from: HashMap<u32, Vec<(u32, f64)>>,
    /// The drives (from, to) across the Narrows eastbound, so tolled.
    narrows_east: HashSet<(u32, u32)>,
}

#[derive(Deserialize)]
struct File {
    /// From, to, free-flow minutes.
    minutes: Vec<(u32, u32, f64)>,
    #[serde(default)]
    narrows_east: Vec<(u32, u32)>,
}

impl Drives {
    /// The table built into the server.
    pub fn built_in() -> &'static Self {
        static BUILT_IN: LazyLock<Drives> = LazyLock::new(|| {
            Drives::parse(include_str!("../data/drives.json")).expect("data/drives.json")
        });
        &BUILT_IN
    }

    pub fn parse(json: &str) -> serde_json::Result<Self> {
        let file: File = serde_json::from_str(json)?;
        let mut drives = Self::new(&file.minutes);
        drives.narrows_east = file.narrows_east.into_iter().collect();
        Ok(drives)
    }

    pub fn new(minutes: &[(u32, u32, f64)]) -> Self {
        let mut from: HashMap<u32, Vec<(u32, f64)>> = HashMap::new();
        for &(a, b, min) in minutes {
            from.entry(a).or_default().push((b, min));
        }
        Self {
            from,
            narrows_east: HashSet::new(),
        }
    }

    /// The toll from `from` to `to`: the Narrows', eastbound.
    fn toll_cents(&self, from: u32, to: u32) -> u32 {
        match self.narrows_east.contains(&(from, to)) {
            true => NARROWS_TOLL_CENTS,
            false => 0,
        }
    }

    /// The drives from `terminal` starting at `start_ms`, padded.
    pub fn from(&self, terminal: u32, start_ms: i64) -> Vec<(u32, Drive)> {
        (self.from.get(&terminal).into_iter().flatten())
            .map(|&(to, min)| {
                let drive = Drive {
                    toll_cents: self.toll_cents(terminal, to),
                    ..padded(min, start_ms)
                };
                (to, drive)
            })
            .collect()
    }

    /// The drive from `from` to `to` all the way, with no boat to get off
    /// (padded for traffic, but without `DOCK_MIN`), starting at
    /// `start_ms`; if they're within reach.
    pub fn all_the_way(&self, from: u32, to: u32, start_ms: i64) -> Option<Drive> {
        let &(_, min) = (self.from.get(&from)?.iter()).find(|&&(t, _)| t == to)?;
        let drive = padded(min, start_ms);
        Some(Drive {
            ms: drive.ms - (DOCK_MIN * MINUTE_MS as f64).round() as i64,
            toll_cents: self.toll_cents(from, to),
            ..drive
        })
    }
}

/// The credit the drive data's license (ODbL) asks for, with the map.
pub const CREDIT: &str = "Drive routes and times © OpenStreetMap contributors (ODbL)";

#[derive(Deserialize)]
struct RoadsFile {
    roads: Vec<Vec<[f64; 2]>>,
    /// Ends (lower id first), and the roads between them.
    pairs: Vec<(u32, u32, Vec<u32>)>,
}

/// The roads the drives take, for the map (`data/drive-roads.json`, from
/// `tools/drives/build.sh`): each stretch once, and each pair's.
pub fn roads() -> &'static (Vec<NetworkRoad>, Vec<NetworkDrive>) {
    static ROADS: LazyLock<(Vec<NetworkRoad>, Vec<NetworkDrive>)> = LazyLock::new(|| {
        let file: RoadsFile = serde_json::from_str(include_str!("../data/drive-roads.json"))
            .expect("data/drive-roads.json");
        let roads = (file.roads.into_iter())
            .map(|points| NetworkRoad { points })
            .collect();
        let drives = (file.pairs.into_iter())
            .map(|(a, b, roads)| NetworkDrive {
                ends: [a, b],
                roads,
            })
            .collect();
        (roads, drives)
    });
    &ROADS
}

/// A drive of `free_min` free-flow minutes starting at `start_ms`, padded
/// for traffic then.
pub fn padded(free_min: f64, start_ms: i64) -> Drive {
    let rush = is_busy(start_ms);
    let factor = if rush { BUSY_FACTOR } else { OTHER_FACTOR };
    let min = free_min * factor + DOCK_MIN;
    Drive {
        ms: (min * MINUTE_MS as f64).round() as i64,
        rush,
        toll_cents: 0,
    }
}

/// Whether `utc_ms` is a busy time to travel, Pacific time, as the ferry
/// advice has it (`calendar::busy`, and holidays all day).
fn is_busy(utc_ms: i64) -> bool {
    let day = pacific_day(utc_ms);
    holiday(day).is_some() || busy(day, pacific_minute(utc_ms))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-12-10, a Thursday, at `h:m` Pacific (PST, UTC-8).
    fn thursday(h: i64, m: i64) -> i64 {
        1_796_860_800_000 + (h + 8) * 3_600_000 + m * MINUTE_MS
    }

    #[test]
    fn tolls_the_narrows_eastbound() {
        let drives = Drives::parse(
            r#"{"minutes": [[4, 1000, 80.0], [1000, 4, 75.0]], "narrows_east": [[4, 1000]]}"#,
        )
        .unwrap();
        let toll = |from, to| {
            let all = drives.from(from, thursday(12, 0));
            all.iter()
                .find(|(t, _)| *t == to)
                .map(|(_, d)| d.toll_cents)
        };
        assert_eq!(toll(4, 1000), Some(NARROWS_TOLL_CENTS));
        assert_eq!(toll(1000, 4), Some(0));
        let all_the_way = |from, to| drives.all_the_way(from, to, thursday(12, 0));
        assert_eq!(all_the_way(4, 1000).unwrap().toll_cents, NARROWS_TOLL_CENTS);
        // The table built in: Bremerton to SeaTac crosses it, east.
        let built_in = Drives::built_in().all_the_way(4, 1000, thursday(12, 0));
        assert_eq!(built_in.unwrap().toll_cents, NARROWS_TOLL_CENTS);
    }

    #[test]
    fn pads_for_busy_times() {
        assert_eq!(crate::calendar::pacific_date(thursday(12, 0)), "2026-12-10");
        let drive = |at| padded(30.0, at);
        // 30 min times 1.4, plus 10.
        assert_eq!(
            drive(thursday(8, 0)),
            Drive {
                ms: 52 * MINUTE_MS,
                rush: true,
                toll_cents: 0,
            }
        );
        assert_eq!(drive(thursday(17, 0)).ms, 52 * MINUTE_MS);
        // Times 1.0, plus 10.
        assert_eq!(
            drive(thursday(12, 0)),
            Drive {
                ms: 40 * MINUTE_MS,
                rush: false,
                toll_cents: 0,
            }
        );
        // The weekday commutes: 6 to 9 AM, 3 to 7 PM.
        assert!(drive(thursday(6, 0)).rush);
        assert!(!drive(thursday(9, 0)).rush);
        assert!(!drive(thursday(19, 0)).rush);
        // Friday afternoon, and Saturday by day but not first thing.
        let days = |n: i64| n * 86_400_000;
        assert!(drive(thursday(14, 0) + days(1)).rush);
        assert!(drive(thursday(12, 0) + days(2)).rush);
        assert!(!drive(thursday(8, 0) + days(2)).rush);
        // Christmas, a Friday, all day.
        assert!(drive(thursday(22, 0) + days(15)).rush);
        assert!(!drive(thursday(22, 0) + days(14)).rush);
    }

    #[test]
    fn reads_the_table() {
        let drives = Drives::parse(r#"{"minutes": [[12, 20, 70.5], [20, 12, 71]]}"#).unwrap();
        let from = drives.from(12, thursday(12, 0));
        assert_eq!(from.len(), 1);
        assert_eq!(from[0].0, 20);
        assert!(drives.from(9, 0).is_empty());
        assert!(!Drives::built_in().from.is_empty());
        // Every pair's roads, each one there.
        let (roads, drives) = roads();
        assert!(!drives.is_empty());
        for drive in drives {
            assert!(!drive.roads.is_empty(), "{:?}", drive.ends);
            assert!(drive.roads.iter().all(|&r| (r as usize) < roads.len()));
        }
    }
}
