//! Fetching the documents the finder shows, each kept a while once fetched.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::finder::{Fetched, Loaded};
use crate::live::{Update, get_json};
use ferry_model::api::{
    CrossingStats, LoadStats, NOT_READY, RouteSailings, RouteSchedule, TerminalAdvice, VesselLoads,
};
use serde::de::DeserializeOwned;

use super::dom::now_ms;

/// A fetch that failed is tried again, when next wanted, after this long.
const FAILED_KEEP_MS: f64 = 30_000.0;

/// Answers fetched in the background, by what they were for, waiting to be
/// taken in by the next frame.
type Arrivals<T> = Rc<RefCell<Vec<(String, Update<T>)>>>;

/// Documents fetched when they're wanted, by key (a route id): each
/// asked for once at a time, and kept `keep_ms` before it's asked for
/// again.
pub(super) struct Fetches<T> {
    /// What's come, or why it didn't, with when (ms). A failure is kept
    /// `FAILED_KEEP_MS`.
    got: HashMap<String, (Update<T>, f64)>,
    pending: HashSet<String>,
    arrived: Arrivals<T>,
    keep_ms: f64,
}

impl<T: DeserializeOwned + 'static> Fetches<T> {
    pub(super) fn new(keep_ms: f64) -> Self {
        Self {
            got: HashMap::new(),
            pending: HashSet::new(),
            arrived: Rc::default(),
            keep_ms,
        }
    }

    /// Asks for `key`'s document at `url`, unless it's here and recent,
    /// or already asked for.
    pub(super) fn want(&mut self, key: &str, url: String) {
        let recent = self.got.get(key).is_some_and(|(got, at)| {
            now_ms() - at
                < if got.is_ok() {
                    self.keep_ms
                } else {
                    FAILED_KEEP_MS
                }
        });
        if recent || !self.pending.insert(key.to_string()) {
            return;
        }
        let (key, arrived) = (key.to_string(), self.arrived.clone());
        wasm_bindgen_futures::spawn_local(async move {
            let got = get_json::<T>(&url).await;
            arrived.borrow_mut().push((key, got));
        });
    }

    /// Takes in what's come back; says whether anything new did. Failures
    /// are logged as `what` (asked for again when next wanted).
    pub(super) fn receive(&mut self, what: &str) -> bool {
        let arrived: Vec<_> = self.arrived.borrow_mut().drain(..).collect();
        let mut fresh = false;
        for (key, got) in arrived {
            self.pending.remove(&key);
            if let Err(e) = &got {
                log::warn!("{what} for {key}: {e}");
            }
            self.got.insert(key, (got, now_ms()));
            fresh = true;
        }
        fresh
    }

    /// Drops `key`'s answer if it was a failure, so it's asked for again
    /// when next wanted.
    pub(super) fn forget_failed(&mut self, key: &str) {
        if self.got.get(key).is_some_and(|(got, _)| got.is_err()) {
            self.got.remove(key);
        }
    }

    /// Why `key`'s fetch failed, if it did: the server's message.
    pub(super) fn error(&self, key: &str) -> Option<&str> {
        let (got, _) = self.got.get(key)?;
        let e = got.as_ref().err()?;
        // "url: why", from get_json.
        Some(e.split_once(": ").map_or(e.as_str(), |(_, why)| why))
    }

    /// Asks for `key` again at `url` if it failed with the server's
    /// "still loading" at least `wait_ms` ago.
    pub(super) fn retry_not_ready(&mut self, key: &str, url: String, wait_ms: f64) {
        let due = self.got.get(key).is_some_and(|(got, at)| {
            matches!(got, Err(e) if e.ends_with(NOT_READY)) && now_ms() - at >= wait_ms
        });
        if due {
            self.got.remove(key);
            self.want(key, url);
        }
    }

    pub(super) fn get(&self, key: &str) -> Option<&T> {
        self.got.get(key).and_then(|(got, _)| got.as_ref().ok())
    }

    pub(super) fn loaded(&self, key: &str) -> Loaded<'_, T> {
        match self.got.get(key) {
            None => Loaded::Pending,
            Some((Ok(doc), _)) => Loaded::Here(doc),
            Some((Err(_), _)) => Loaded::Missing,
        }
    }
}

/// What the finder's details show, fetched as wanted: by route id, by route
/// id and terminal ("id|terminal"), and by WSF id.
pub(super) struct FinderDocs {
    /// Each route's id, by the index the finder knows it by.
    pub(super) route_ids: Vec<String>,
    pub(super) crossings: Fetches<CrossingStats>,
    pub(super) schedules: Fetches<RouteSchedule>,
    pub(super) sailings: Fetches<RouteSailings>,
    pub(super) route_loads: Fetches<LoadStats>,
    pub(super) vessel_loads: Fetches<VesselLoads>,
    pub(super) advice: Fetches<TerminalAdvice>,
}

impl FinderDocs {
    /// Takes in what's come back; says whether anything new did.
    pub(super) fn receive(&mut self) -> bool {
        let fresh = [
            self.crossings.receive("crossing times"),
            self.schedules.receive("schedule"),
            self.sailings.receive("sailings"),
            self.route_loads.receive("car deck use"),
            self.vessel_loads.receive("boat's loads"),
            self.advice.receive("arrival advice"),
        ];
        fresh.contains(&true)
    }

    fn by_route<'a, T>(&'a self, route: usize, fetches: &'a Fetches<T>) -> Loaded<'a, T>
    where
        T: DeserializeOwned + 'static,
    {
        (self.route_ids.get(route)).map_or(Loaded::Missing, |id| fetches.loaded(id))
    }
}

impl Fetched for FinderDocs {
    fn crossings(&self, route: usize) -> Option<&CrossingStats> {
        (self.route_ids.get(route)).and_then(|id| self.crossings.get(id))
    }

    fn schedule(&self, route: usize) -> Loaded<'_, RouteSchedule> {
        self.by_route(route, &self.schedules)
    }

    fn sailings(&self, route: usize, terminal: u32) -> Loaded<'_, RouteSailings> {
        (self.route_ids.get(route)).map_or(Loaded::Missing, |id| {
            self.sailings.loaded(&format!("{id}|{terminal}"))
        })
    }

    fn vessel_loads(&self, vessel: u32) -> Loaded<'_, VesselLoads> {
        self.vessel_loads.loaded(&vessel.to_string())
    }

    fn route_loads(&self, route: usize) -> Loaded<'_, LoadStats> {
        self.by_route(route, &self.route_loads)
    }

    fn advice(&self, terminal: u32) -> Loaded<'_, TerminalAdvice> {
        self.advice.loaded(&terminal.to_string())
    }
}
