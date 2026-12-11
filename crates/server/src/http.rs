//! The API under `/api/v1/`, the health checks Kubernetes probes, and
//! `/recording`, for monitoring.
//!
//! Every document is serialized once when it changes and served as is,
//! with a weak ETag (the body may be compressed on the way out), so
//! clients revalidating an unchanged document get an empty 304.

use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use ferry_model::api::{ApiError, ErrorBody, RouteSchedule, ScheduleDay};
use serde::Serialize;
use tower_http::compression::CompressionLayer;

use crate::advice;
use crate::calendar;
use crate::db;
use crate::fares::{self, FareSeasons};
use crate::live::{Feed, Published};
use crate::planning::{self, History};
use crate::stats;
use crate::wsf::now_ms;

/// Reference documents change rarely; revalidating hourly is plenty.
const REFERENCE_MAX_AGE_S: u32 = 3600;
/// Statistics move by a trip at a time: a few minutes' caching is fine.
const STATS_MAX_AGE_S: u32 = 300;
/// The advice self-check's window by default (days).
const ADVICE_CHECK_DAYS: u32 = 14;
/// A boat's latest loads change as it leaves a dock.
const LOADS_MAX_AGE_S: u32 = 60;
/// Sailings a boat's loads list by default, and at most.
const LOADS_LIMIT: u32 = 5;
const LOADS_MAX_LIMIT: u32 = 50;
/// Schedules are checked for changes every 10 minutes.
const SCHEDULE_MAX_AGE_S: u32 = 600;
/// Fares change by the season.
const FARES_MAX_AGE_S: u32 = 3600;
/// Plans for today follow the advice, worked out every minute; for days
/// ahead, the schedules, checked every 10 minutes.
const PLAN_TODAY_MAX_AGE_S: u32 = 60;
const PLAN_MAX_AGE_S: u32 = 600;
/// The most statistics and plans kept at once: plans asked many ways (or
/// many clients' worth) can't fill memory. Past it, the one going stale
/// soonest goes.
const MEMO_MAX: usize = 2_000;
/// Boat positions are fetched every 10 s and retried within the minute: an
/// answer older than this means recording has stopped.
const RECORDING_MAX_AGE_S: i64 = 120;

/// A document ready to serve: its JSON and its ETag.
pub struct Doc {
    body: Bytes,
    etag: HeaderValue,
}

impl Doc {
    pub fn json<T: Serialize>(value: &T) -> Arc<Self> {
        Self::raw(serde_json::to_vec(value).expect("API documents serialize"))
    }

    /// A document from JSON already written.
    fn raw(body: Vec<u8>) -> Arc<Self> {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        body.hash(&mut hasher);
        let etag = HeaderValue::from_str(&format!("W/\"{:016x}\"", hasher.finish()))
            .expect("hex is a valid header");
        Arc::new(Self {
            body: body.into(),
            etag,
        })
    }
}

/// Each route's schedule document, by route id.
type Schedules = HashMap<String, Arc<Doc>>;
/// Each route's schedule for each trip day after the next, by date and
/// route id.
pub type DaysAhead = BTreeMap<String, HashMap<String, RouteSchedule>>;
/// Each terminal's advice document, by WSF id.
type AdviceDocs = HashMap<u32, Arc<Doc>>;
/// The arrive-by lead (min) for each sailing, by terminal and departure.
pub type Leads = HashMap<(u32, i64), u32>;

/// What the server serves, as it stands.
#[derive(Default)]
pub struct AppState {
    network: RwLock<Option<Arc<Doc>>>,
    vessels: RwLock<Option<Arc<Doc>>>,
    /// Each route's schedule, by route id, once loaded:
    /// as served, and as data (for advice).
    schedules: RwLock<Option<Arc<Schedules>>>,
    schedule_data: RwLock<Option<Arc<HashMap<String, RouteSchedule>>>>,
    /// The days after the next, as served (by date, then route id), and
    /// as data; and the last day WSF has published.
    schedules_ahead: RwLock<Option<Arc<BTreeMap<String, Schedules>>>>,
    ahead_data: RwLock<Option<Arc<DaysAhead>>>,
    published_thru: RwLock<Option<String>>,
    /// Each terminal's arrival advice as last published, by WSF id, and
    /// when it's next due (epoch ms).
    advice: RwLock<Option<(Arc<AdviceDocs>, i64)>>,
    /// WSF's fares, by season, once loaded.
    fares: RwLock<Option<Arc<FareSeasons>>>,
    /// The arrive-by lead (min) the advice gives each sailing, by terminal
    /// and departure, for the planner.
    advice_leads: RwLock<Option<Arc<Leads>>>,
    /// The history the planner judges connections by, once summed up.
    plan_history: RwLock<Option<Arc<History>>>,
    /// Each live feed's latest document, by `Feed::index`.
    live: [RwLock<Option<Arc<Published>>>; 3],
    /// Whether the database answered at the last check.
    pub db_ok: AtomicBool,
    /// The database, for what's computed on request (statistics).
    pub db: std::sync::OnceLock<sqlx::PgPool>,
    /// Statistics as computed, by request (normalized), with when each
    /// stops being fresh (epoch ms): each is computed at most once in its
    /// max-age, however many ask.
    stats: Mutex<HashMap<String, (i64, Arc<Doc>)>>,
    /// Something the route network carries (a slip's direction) has been
    /// learned: it's worth rebuilding before the daily reload.
    pub network_dirty: tokio::sync::Notify,
}

impl AppState {
    pub fn set_network(&self, doc: Arc<Doc>) {
        *self.network.write().unwrap() = Some(doc);
    }

    pub fn set_vessels(&self, doc: Arc<Doc>) {
        *self.vessels.write().unwrap() = Some(doc);
    }

    pub fn set_schedules(&self, mut schedules: HashMap<String, RouteSchedule>) {
        let docs = self.schedule_docs(&mut schedules);
        *self.schedules.write().unwrap() = Some(Arc::new(docs));
        *self.schedule_data.write().unwrap() = Some(Arc::new(schedules));
    }

    pub fn set_schedules_ahead(&self, mut ahead: DaysAhead) {
        let docs = (ahead.iter_mut())
            .map(|(date, routes)| (date.clone(), self.schedule_docs(routes)))
            .collect();
        *self.schedules_ahead.write().unwrap() = Some(Arc::new(docs));
        *self.ahead_data.write().unwrap() = Some(Arc::new(ahead));
    }

    /// The last day WSF has published schedules for: noted in every
    /// schedule served from now on, those held included.
    pub fn set_published_thru(&self, thru: String) {
        *self.published_thru.write().unwrap() = Some(thru);
        if let Some(held) = self.route_schedules() {
            self.set_schedules((*held).clone());
        }
        if let Some(held) = self.schedules_ahead() {
            self.set_schedules_ahead((*held).clone());
        }
    }

    /// `schedules` as served, each noting the last day published.
    fn schedule_docs(&self, schedules: &mut HashMap<String, RouteSchedule>) -> Schedules {
        let thru = self.published_thru.read().unwrap().clone();
        (schedules.iter_mut())
            .map(|(route, s)| {
                s.published_thru.clone_from(&thru);
                (route.clone(), Doc::json(s))
            })
            .collect()
    }

    /// The schedules for the days after the next, by date, once loaded.
    pub fn schedules_ahead(&self) -> Option<Arc<DaysAhead>> {
        self.ahead_data.read().unwrap().clone()
    }

    pub fn set_advice(&self, docs: HashMap<u32, Arc<Doc>>, next_ms: i64) {
        *self.advice.write().unwrap() = Some((Arc::new(docs), next_ms));
    }

    pub fn set_advice_leads(&self, leads: Leads) {
        *self.advice_leads.write().unwrap() = Some(Arc::new(leads));
    }

    pub fn advice_leads(&self) -> Option<Arc<Leads>> {
        self.advice_leads.read().unwrap().clone()
    }

    pub fn set_plan_history(&self, history: History) {
        *self.plan_history.write().unwrap() = Some(Arc::new(history));
    }

    pub fn plan_history(&self) -> Option<Arc<History>> {
        self.plan_history.read().unwrap().clone()
    }

    /// The last day WSF has published schedules for, once known.
    pub fn published_thru(&self) -> Option<String> {
        self.published_thru.read().unwrap().clone()
    }

    /// Every route's schedule for the trip day `date`, by route id: from
    /// the two days held whole, or the days ahead. None when neither has
    /// it (still loading, gone, or not published).
    pub fn day_schedules(&self, date: &str) -> Option<Vec<(String, ScheduleDay)>> {
        let pick = |routes: &HashMap<String, RouteSchedule>| -> Vec<(String, ScheduleDay)> {
            (routes.iter())
                .filter_map(|(route, s)| {
                    let day = s.days.iter().find(|d| d.trip_date == date)?;
                    Some((route.clone(), day.clone()))
                })
                .collect()
        };
        let near = self.route_schedules().map(|held| pick(&held));
        if let Some(found) = near.filter(|f| !f.is_empty()) {
            return Some(found);
        }
        let ahead = self.schedules_ahead()?;
        ahead.get(date).map(pick)
    }

    pub fn set_fares(&self, fares: FareSeasons) {
        *self.fares.write().unwrap() = Some(Arc::new(fares));
    }

    /// WSF's fares, once loaded.
    pub fn fares(&self) -> Option<Arc<FareSeasons>> {
        self.fares.read().unwrap().clone()
    }

    /// The published schedules, by route id, once loaded.
    pub fn route_schedules(&self) -> Option<Arc<HashMap<String, RouteSchedule>>> {
        self.schedule_data.read().unwrap().clone()
    }

    pub fn set_live(&self, feed: Feed, published: Published) {
        *self.live[feed.index()].write().unwrap() = Some(Arc::new(published));
    }

    fn live(&self, feed: Feed) -> Option<Arc<Published>> {
        self.live[feed.index()].read().unwrap().clone()
    }

    /// The statistics document for `key`, if computed less than its
    /// max-age ago, and the seconds it stays fresh.
    fn cached_stats(&self, key: &str) -> Option<(Arc<Doc>, u32)> {
        let now = now_ms();
        let stats = self.stats.lock().unwrap();
        let (fresh_until_ms, doc) = stats.get(key)?;
        let left_s = (fresh_until_ms - now + 999) / 1000;
        (left_s > 0).then(|| (doc.clone(), left_s as u32))
    }

    /// Keeps a statistics document (or a plan) for `max_age_s`; those gone
    /// stale go, and past `MEMO_MAX`, the one going stale soonest.
    fn cache_stats(&self, key: String, doc: Arc<Doc>, max_age_s: u32) {
        let now = now_ms();
        let mut stats = self.stats.lock().unwrap();
        stats.retain(|_, (fresh_until_ms, _)| *fresh_until_ms > now);
        if stats.len() >= MEMO_MAX && !stats.contains_key(&key) {
            let soonest = (stats.iter())
                .min_by_key(|(_, (fresh_until_ms, _))| *fresh_until_ms)
                .map(|(k, _)| k.clone());
            if let Some(soonest) = soonest {
                stats.remove(&soonest);
            }
        }
        stats.insert(key, (now + i64::from(max_age_s) * 1000, doc));
    }

    fn network(&self) -> Option<Arc<Doc>> {
        self.network.read().unwrap().clone()
    }

    fn vessels(&self) -> Option<Arc<Doc>> {
        self.vessels.read().unwrap().clone()
    }
}

pub fn router(state: Arc<AppState>) -> Router {
    let api = Router::new()
        .route("/network", get(network))
        .route("/vessels", get(vessels))
        .route("/stats/crossings", get(crossings))
        .route("/schedule", get(schedule))
        .route("/sailings", get(sailings))
        .route("/loads", get(loads))
        .route("/advice", get(advice))
        .route("/fares", get(fares))
        .route("/plan", get(plan))
        .route("/stats/advice", get(advice_check))
        .route("/stats/loads", get(load_stats))
        .route("/live", get(live_all))
        .route("/live/vessels", get(|s, h| live(Feed::Vessels, s, h)))
        .route("/live/sailings", get(|s, h| live(Feed::Sailings, s, h)))
        .route("/live/notices", get(|s, h| live(Feed::Notices, s, h)))
        .fallback(not_found);
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/readyz", get(ready))
        .route("/recording", get(recording))
        .nest("/api/v1", api)
        .layer(CompressionLayer::new())
        .with_state(state)
}

async fn network(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    serve(state.network(), REFERENCE_MAX_AGE_S, &headers)
}

async fn vessels(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    serve(state.vessels(), REFERENCE_MAX_AGE_S, &headers)
}

/// A live document, cached by clients until its next update is due.
async fn live(feed: Feed, State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let published = state.live(feed);
    let max_age = published
        .as_ref()
        .map_or(1, |p| seconds_until(p.next_update_ms));
    serve(published.map(|p| p.doc.clone()), max_age, &headers)
}

/// All three live documents in one, for a client's first load: ready once
/// each is, and cached until the first of them is due.
async fn live_all(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let parts: Option<Vec<Arc<Published>>> = Feed::ALL.iter().map(|&f| state.live(f)).collect();
    let Some(parts) = parts else {
        return serve(None, 1, &headers);
    };
    let mut body = Vec::new();
    for (i, (name, part)) in ["vessels", "sailings", "notices"]
        .iter()
        .zip(&parts)
        .enumerate()
    {
        body.extend_from_slice(if i == 0 { b"{\"" } else { b",\"" });
        body.extend_from_slice(name.as_bytes());
        body.extend_from_slice(b"\":");
        body.extend_from_slice(&part.doc.body);
    }
    body.push(b'}');
    let due = parts.iter().map(|p| p.next_update_ms).min().unwrap_or(0);
    serve(Some(Doc::raw(body)), seconds_until(due), &headers)
}

/// `/stats/crossings?route=…&days=…`: crossing times on a route.
async fn crossings(
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let Some(route) = params.get("route").filter(|r| !r.is_empty()) else {
        return error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "Give a route, as ?route=…",
        );
    };
    let Some(days) = stats::parse_days(params.get("days").map(String::as_str)) else {
        let message = format!("days is a whole number from 1 to {}", stats::MAX_DAYS);
        return error(StatusCode::BAD_REQUEST, "bad_request", &message);
    };
    let key = format!("crossings?route={route}&days={days}");
    if let Some((doc, left_s)) = state.cached_stats(&key) {
        return serve(Some(doc), left_s, &headers);
    }
    let Some(pool) = state.db.get() else {
        return serve(None, 1, &headers);
    };
    match stats::crossings(pool, route, days).await {
        Ok(Some(found)) => serve_stats(&state, key, Doc::json(&found), &headers),
        Ok(None) => error(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("No route {route:?}"),
        ),
        Err(e) => {
            tracing::warn!("crossing stats for {route}: {e:#}");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "Couldn't compute these statistics",
            )
        }
    }
}

/// `/advice?terminal=…`: when to arrive by car for a terminal's sailings
/// today, as last published (advice::publish), fresh until the next.
async fn advice(
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let Some(terminal) = params.get("terminal").and_then(|t| t.parse::<u32>().ok()) else {
        return error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "Give a terminal by its WSF id, as ?terminal=…",
        );
    };
    let Some((docs, next_ms)) = state.advice.read().unwrap().clone() else {
        return serve(None, 1, &headers);
    };
    match docs.get(&terminal) {
        Some(doc) => serve(Some(doc.clone()), seconds_until(next_ms), &headers),
        None => error(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("No sailings from terminal {terminal} published"),
        ),
    }
}

/// `/fares?from=…&to=…&date=…`: the fares from one terminal to another
/// on a trip date (today by default), and what the party pays (see
/// `fares::parse_party`).
async fn fares(
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let terminal = |name| params.get(name).and_then(|t| t.parse::<u32>().ok());
    let (Some(from), Some(to)) = (terminal("from"), terminal("to")) else {
        return error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "Give two terminals by their WSF ids, as ?from=…&to=…",
        );
    };
    let now = now_ms();
    let date = match params.get("date") {
        None => calendar::pacific_date(now),
        Some(date) if calendar::is_date(date) => date.clone(),
        Some(_) => {
            return error(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "Give the date as ?date=2026-12-24",
            );
        }
    };
    let party = match fares::parse_party(&params) {
        Ok(party) => party,
        Err(why) => return error(StatusCode::BAD_REQUEST, "bad_request", &why),
    };
    let Some(held) = state.fares() else {
        return serve(None, 1, &headers);
    };
    match held.fares(from, to, &date, party, calendar::pacific_day(now)) {
        Ok(found) => serve(Some(Doc::json(&found)), FARES_MAX_AGE_S, &headers),
        Err(why) => error(StatusCode::NOT_FOUND, why.code, &why.message),
    }
}

/// `/plan?from=…&to=…`: ways to go (see `planning::parse` for the rest of
/// the query), each worked out at most once while fresh.
async fn plan(
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let now = now_ms();
    let asked = match planning::parse(&params, now) {
        Ok(asked) => asked,
        Err(why) => return error(StatusCode::BAD_REQUEST, "bad_request", &why),
    };
    let key = asked.key();
    if let Some((doc, left_s)) = state.cached_stats(&key) {
        return serve(Some(doc), left_s, &headers);
    }
    // A plan wants the fares, the history and the advice leads as well as
    // the schedules: until all are here (restored from their snapshots at
    // start, or on a first start loaded), it's still loading, and the page
    // asks again shortly.
    let complete =
        state.fares().is_some() && state.plan_history().is_some() && state.advice_leads().is_some();
    if !complete {
        return serve(None, 1, &headers);
    }
    match planning::answer(&state, &asked, now) {
        Ok(found) => {
            let max_age_s = if asked.date == calendar::trip_date(now) {
                PLAN_TODAY_MAX_AGE_S
            } else {
                PLAN_MAX_AGE_S
            };
            let doc = Doc::json(&found);
            state.cache_stats(key, doc.clone(), max_age_s);
            serve(Some(doc), max_age_s, &headers)
        }
        Err(planning::Refused::Loading) => serve(None, 1, &headers),
        Err(planning::Refused::NotPublished(why)) => {
            error(StatusCode::NOT_FOUND, "not_published", &why)
        }
    }
}

/// `/stats/advice?days=…`: how the advice held lately, per terminal.
async fn advice_check(
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let days = match params.get("days").map(|d| d.parse::<u32>()) {
        None => ADVICE_CHECK_DAYS,
        Some(Ok(d)) if (1..=advice::CHECK_MAX_DAYS).contains(&d) => d,
        Some(_) => {
            let message = format!(
                "days is a whole number from 1 to {}",
                advice::CHECK_MAX_DAYS
            );
            return error(StatusCode::BAD_REQUEST, "bad_request", &message);
        }
    };
    let key = format!("advice?days={days}");
    if let Some((doc, left_s)) = state.cached_stats(&key) {
        return serve(Some(doc), left_s, &headers);
    }
    let Some(pool) = state.db.get() else {
        return serve(None, 1, &headers);
    };
    match advice::check(pool, days, now_ms()).await {
        Ok(found) => serve_stats(&state, key, Doc::json(&found), &headers),
        Err(e) => {
            tracing::warn!("advice check: {e:#}");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "Couldn't check the advice",
            )
        }
    }
}

/// `/loads?vessel=…&limit=…`: how full a boat's latest sailings left.
async fn loads(
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let Some(vessel) = params.get("vessel").and_then(|v| v.parse::<u32>().ok()) else {
        return error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "Give a boat by its WSF id, as ?vessel=…",
        );
    };
    let limit = match params.get("limit").map(|l| l.parse::<u32>()) {
        None => LOADS_LIMIT,
        Some(Ok(l)) if (1..=LOADS_MAX_LIMIT).contains(&l) => l,
        Some(_) => {
            let message = format!("limit is a whole number from 1 to {LOADS_MAX_LIMIT}");
            return error(StatusCode::BAD_REQUEST, "bad_request", &message);
        }
    };
    let Some(pool) = state.db.get() else {
        return serve(None, 1, &headers);
    };
    match stats::vessel_loads(pool, vessel, limit).await {
        Ok(found) => serve(Some(Doc::json(&found)), LOADS_MAX_AGE_S, &headers),
        Err(e) => {
            tracing::warn!("loads for boat {vessel}: {e:#}");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "Couldn't look up these loads",
            )
        }
    }
}

/// `/stats/loads?route=…` or `?vessel=…`, with `&days=…`: how full car
/// decks leave, by direction and hour.
async fn load_stats(
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let route = params.get("route").filter(|r| !r.is_empty());
    let vessel = params.get("vessel");
    let scope = match (route, vessel) {
        (Some(route), None) => stats::LoadScope::Route(route),
        (None, Some(v)) => match v.parse() {
            Ok(id) => stats::LoadScope::Vessel(id),
            Err(_) => {
                return error(
                    StatusCode::BAD_REQUEST,
                    "bad_request",
                    "vessel is a boat's WSF id",
                );
            }
        },
        _ => {
            return error(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "Give a route or a boat, as ?route=… or ?vessel=…",
            );
        }
    };
    let Some(days) = stats::parse_days(params.get("days").map(String::as_str)) else {
        let message = format!("days is a whole number from 1 to {}", stats::MAX_DAYS);
        return error(StatusCode::BAD_REQUEST, "bad_request", &message);
    };
    let key = match &scope {
        stats::LoadScope::Route(route) => format!("loads?route={route}&days={days}"),
        stats::LoadScope::Vessel(id) => format!("loads?vessel={id}&days={days}"),
    };
    if let Some((doc, left_s)) = state.cached_stats(&key) {
        return serve(Some(doc), left_s, &headers);
    }
    let Some(pool) = state.db.get() else {
        return serve(None, 1, &headers);
    };
    match stats::load_stats(pool, scope, days).await {
        Ok(Some(found)) => serve_stats(&state, key, Doc::json(&found), &headers),
        Ok(None) => error(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("No route {:?}", route.map_or("", |r| r.as_str())),
        ),
        Err(e) => {
            tracing::warn!("load stats: {e:#}");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "Couldn't compute these statistics",
            )
        }
    }
}

/// `/schedule?route=…`: a route's sailings for the trip day and the next.
async fn schedule(
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let Some(route) = params.get("route").filter(|r| !r.is_empty()) else {
        return error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "Give a route, as ?route=…",
        );
    };
    let Some(all) = state.schedules.read().unwrap().clone() else {
        return serve(None, 1, &headers);
    };
    let Some(doc) = all.get(route) else {
        return error(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("No route {route:?}"),
        );
    };
    let Some(date) = params.get("date") else {
        return serve(Some(doc.clone()), SCHEDULE_MAX_AGE_S, &headers);
    };
    if !calendar::is_date(date) {
        return error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "Give the date as ?date=2026-12-24",
        );
    }
    match day_schedule(&state, route, date) {
        Ok(doc) => serve(doc, SCHEDULE_MAX_AGE_S, &headers),
        Err(why) => error(StatusCode::NOT_FOUND, "not_published", &why),
    }
}

/// A route's schedule for the trip day `date`: from the two days held
/// whole, or the days ahead; None while those are still loading. Why not,
/// for a day before today's or after the last WSF has published.
fn day_schedule(state: &AppState, route: &str, date: &str) -> Result<Option<Arc<Doc>>, String> {
    let today = calendar::trip_date(now_ms());
    if date < today.as_str() {
        return Err(format!(
            "Schedules are served from today's ({today}) on; {date} has gone"
        ));
    }
    let thru = state.published_thru.read().unwrap().clone();
    if let Some(thru) = thru.as_ref().filter(|thru| date > thru.as_str()) {
        return Err(format!(
            "WSF hasn't published schedules for {date} yet; they run through {thru}"
        ));
    }
    let held = state.route_schedules();
    let near = held.as_ref().and_then(|h| h.get(route)).and_then(|s| {
        let day = s.days.iter().find(|d| d.trip_date == date)?;
        Some(Doc::json(&RouteSchedule {
            route: route.to_string(),
            days: vec![day.clone()],
            published_thru: thru.clone(),
        }))
    });
    if near.is_some() {
        return Ok(near);
    }
    let ahead = state.schedules_ahead.read().unwrap().clone();
    Ok(ahead.and_then(|a| a.get(date)?.get(route).cloned()))
}

/// `/sailings?route=…&terminal=…[&before_ms=…&limit=…]`: how sailings went.
async fn sailings(
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let route = params.get("route").filter(|r| !r.is_empty());
    let terminal = params.get("terminal").and_then(|t| t.parse::<u32>().ok());
    let (Some(route), Some(terminal)) = (route, terminal) else {
        return error(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "Give a route and a terminal's WSF id, as ?route=…&terminal=…",
        );
    };
    let before_ms = match params.get("before_ms").map(|b| b.parse::<i64>()) {
        None => None,
        Some(Ok(ms)) => Some(ms),
        Some(Err(_)) => {
            return error(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "before_ms is epoch ms",
            );
        }
    };
    let limit = match params.get("limit").map(|l| l.parse::<u32>()) {
        None => crate::sailings::PAGE,
        Some(Ok(l)) if (1..=crate::sailings::PAGE_MAX).contains(&l) => l,
        Some(_) => {
            let message = format!(
                "limit is a whole number from 1 to {}",
                crate::sailings::PAGE_MAX
            );
            return error(StatusCode::BAD_REQUEST, "bad_request", &message);
        }
    };
    let Some(pool) = state.db.get() else {
        return serve(None, 1, &headers);
    };
    match crate::sailings::for_terminal(pool, route, terminal, before_ms, limit, now_ms()).await {
        Ok(Some(found)) => serve(Some(Doc::json(&found)), LOADS_MAX_AGE_S, &headers),
        Ok(None) => error(
            StatusCode::NOT_FOUND,
            "not_found",
            &format!("No route {route:?}"),
        ),
        Err(e) => {
            tracing::warn!("couldn't read the sailings: {e:#}");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "Couldn't read the sailings",
            )
        }
    }
}

/// Whole seconds from now until `ms` (epoch), at least 1: a document
/// that's due is worth a second's caching while the poll lands.
fn seconds_until(ms: i64) -> u32 {
    let left = ms - now_ms();
    (left.max(0) as u64).div_ceil(1000).max(1) as u32
}

/// Whether boat positions are still being recorded: 200 while the latest
/// useful answer from WSF is under `RECORDING_MAX_AGE_S` old, 503 with its
/// age otherwise. For monitoring, not a probe: the server still serves
/// what it holds while WSF is down. Read from the database, so a recorder
/// that fetches but can't write fails it too.
async fn recording(State(state): State<Arc<AppState>>) -> Response {
    let latest = match state.db.get() {
        Some(pool) => db::latest_recorded_ms(pool, Feed::Vessels.path()).await,
        None => Err(anyhow::anyhow!("no database yet")),
    };
    let (status, text) = match latest {
        Ok(Some(ms)) => {
            let age_s = (now_ms() - ms).max(0) / 1000;
            if age_s < RECORDING_MAX_AGE_S {
                (
                    StatusCode::OK,
                    format!("recording: boat positions {age_s} s ago"),
                )
            } else {
                let text = format!("not recording: boat positions last {age_s} s ago");
                (StatusCode::SERVICE_UNAVAILABLE, text)
            }
        }
        Ok(None) => (
            StatusCode::SERVICE_UNAVAILABLE,
            "not recording: no boat positions recorded".to_string(),
        ),
        Err(e) => (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("not recording: the database didn't answer ({e:#})"),
        ),
    };
    (
        status,
        [(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        text,
    )
        .into_response()
}

/// Ready once the database answers and the route network has loaded.
async fn ready(State(state): State<Arc<AppState>>) -> Response {
    let db = state.db_ok.load(Ordering::Relaxed);
    let network = state.network().is_some();
    if db && network {
        (StatusCode::OK, "ready").into_response()
    } else {
        let why = match (db, network) {
            (false, false) => "database unreachable; route network not loaded",
            (false, true) => "database unreachable",
            _ => "route network not loaded",
        };
        (StatusCode::SERVICE_UNAVAILABLE, why).into_response()
    }
}

async fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "not_found", "No such endpoint")
}

/// `doc`, or a 304 if the client already has it, or a 503 if it hasn't
/// loaded yet.
/// A statistics document just computed, kept to serve again while fresh.
fn serve_stats(state: &AppState, key: String, doc: Arc<Doc>, headers: &HeaderMap) -> Response {
    state.cache_stats(key, doc.clone(), STATS_MAX_AGE_S);
    serve(Some(doc), STATS_MAX_AGE_S, headers)
}

fn serve(doc: Option<Arc<Doc>>, max_age_s: u32, headers: &HeaderMap) -> Response {
    let Some(doc) = doc else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "not_ready",
            ferry_model::api::NOT_READY,
        );
    };
    let cache =
        HeaderValue::from_str(&format!("public, max-age={max_age_s}")).expect("a valid header");
    let cached = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|tags| {
            tags.split(',')
                .map(str::trim)
                .any(|t| t == "*" || weak_eq(t, doc.etag.to_str().unwrap_or("")))
        });
    let common = [
        (header::ETAG, doc.etag.clone()),
        (header::CACHE_CONTROL, cache),
    ];
    if cached {
        return (StatusCode::NOT_MODIFIED, common).into_response();
    }
    (
        StatusCode::OK,
        common,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )],
        doc.body.clone(),
    )
        .into_response()
}

/// ETags compared as If-None-Match does: weakly, ignoring `W/`.
fn weak_eq(a: &str, b: &str) -> bool {
    a.trim_start_matches("W/") == b.trim_start_matches("W/")
}

fn error(status: StatusCode, code: &str, message: &str) -> Response {
    let body = ApiError {
        error: ErrorBody {
            code: code.to_string(),
            message: message.to_string(),
        },
    };
    (status, axum::Json(body)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use ferry_model::api::ScheduleDay;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    async fn get(
        state: &Arc<AppState>,
        path: &str,
        etag: Option<&str>,
    ) -> (StatusCode, HeaderMap, String) {
        let mut request = Request::get(path);
        if let Some(tag) = etag {
            request = request.header(header::IF_NONE_MATCH, tag);
        }
        let response = router(state.clone())
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let (parts, body) = response.into_parts();
        let bytes = body.collect().await.unwrap().to_bytes();
        (
            parts.status,
            parts.headers,
            String::from_utf8(bytes.to_vec()).unwrap(),
        )
    }

    #[tokio::test]
    async fn serves_documents_with_etags_and_304s() {
        let state = Arc::new(AppState::default());
        let (status, _, body) = get(&state, "/api/v1/network", None).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(body.contains("\"not_ready\""));

        state.set_network(Doc::json(&serde_json::json!({"terminals": []})));
        let (status, headers, body) = get(&state, "/api/v1/network", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, r#"{"terminals":[]}"#);
        assert_eq!(headers[header::CACHE_CONTROL], "public, max-age=3600");
        assert_eq!(headers[header::CONTENT_TYPE], "application/json");
        let etag = headers[header::ETAG].to_str().unwrap().to_string();
        assert!(etag.starts_with("W/\""));

        // The same version, by its tag (weak or not), or any version.
        for tag in [etag.as_str(), etag.trim_start_matches("W/"), "\"x\", *"] {
            let (status, headers, body) = get(&state, "/api/v1/network", Some(tag)).await;
            assert_eq!(status, StatusCode::NOT_MODIFIED, "{tag}");
            assert_eq!(headers[header::ETAG], etag.as_str());
            assert!(body.is_empty());
        }
        // A new version gets a new tag.
        state.set_network(Doc::json(&serde_json::json!({"terminals": [1]})));
        let (status, headers, _) = get(&state, "/api/v1/network", Some(&etag)).await;
        assert_eq!(status, StatusCode::OK);
        assert_ne!(headers[header::ETAG], etag.as_str());
    }

    #[tokio::test]
    async fn serves_live_documents_until_their_next_update() {
        let state = Arc::new(AppState::default());
        assert_eq!(
            get(&state, "/api/v1/live/vessels", None).await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        let publish = |feed, json: serde_json::Value, due_in_ms: i64| {
            state.set_live(
                feed,
                Published {
                    doc: Doc::json(&json),
                    next_update_ms: now_ms() + due_in_ms,
                },
            );
        };
        publish(Feed::Vessels, serde_json::json!({"vessels": [1]}), 9_400);
        let (status, headers, body) = get(&state, "/api/v1/live/vessels", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, r#"{"vessels":[1]}"#);
        assert_eq!(headers[header::CACHE_CONTROL], "public, max-age=10");
        // Overdue: a second, while the poll lands.
        publish(Feed::Vessels, serde_json::json!({"vessels": [2]}), -5_000);
        let (_, headers, _) = get(&state, "/api/v1/live/vessels", None).await;
        assert_eq!(headers[header::CACHE_CONTROL], "public, max-age=1");

        // All three together once each has loaded, due with the soonest.
        assert_eq!(
            get(&state, "/api/v1/live", None).await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        publish(Feed::Vessels, serde_json::json!({"vessels": [3]}), 4_000);
        publish(Feed::Sailings, serde_json::json!({"sailings": []}), 50_000);
        publish(Feed::Notices, serde_json::json!({"notices": []}), 290_000);
        let (status, headers, body) = get(&state, "/api/v1/live", None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CACHE_CONTROL], "public, max-age=4");
        let all: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(all["vessels"]["vessels"][0], 3);
        assert_eq!(all["notices"]["notices"], serde_json::json!([]));
        let etag = headers[header::ETAG].to_str().unwrap().to_string();
        assert_eq!(
            get(&state, "/api/v1/live", Some(&etag)).await.0,
            StatusCode::NOT_MODIFIED
        );
    }

    #[tokio::test]
    async fn checks_what_crossing_stats_are_asked_for() {
        let state = Arc::new(AppState::default());
        for (path, status, code) in [
            (
                "/api/v1/stats/crossings",
                StatusCode::BAD_REQUEST,
                "bad_request",
            ),
            (
                "/api/v1/stats/crossings?route=",
                StatusCode::BAD_REQUEST,
                "bad_request",
            ),
            (
                "/api/v1/stats/crossings?route=x&days=0",
                StatusCode::BAD_REQUEST,
                "bad_request",
            ),
            (
                "/api/v1/stats/crossings?route=x",
                StatusCode::SERVICE_UNAVAILABLE,
                "not_ready",
            ),
        ] {
            let (got, _, body) = get(&state, path, None).await;
            assert_eq!(got, status, "{path}");
            let error: ApiError = serde_json::from_str(&body).unwrap();
            assert_eq!(error.error.code, code, "{path}");
        }

        let Some(db) = crate::db::tests::Scratch::new().await else {
            eprintln!("DATABASE_URL isn't set: skipping the rest");
            return;
        };
        crate::stats::tests::seed(&db.pool).await;
        let _ = state.db.set(db.pool.clone());
        let (status, headers, body) = get(
            &state,
            "/api/v1/stats/crossings?route=seattle-bremerton&days=7",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CACHE_CONTROL], "public, max-age=300");
        let stats: ferry_model::api::CrossingStats = serde_json::from_str(&body).unwrap();
        assert_eq!((stats.route.as_str(), stats.days), ("seattle-bremerton", 7));
        assert_eq!(stats.pairs[0].trips, 4);
        let etag = headers[header::ETAG].to_str().unwrap().to_string();
        assert_eq!(
            get(
                &state,
                "/api/v1/stats/crossings?route=seattle-bremerton&days=7",
                Some(&etag)
            )
            .await
            .0,
            StatusCode::NOT_MODIFIED
        );
        let (status, _, body) = get(&state, "/api/v1/stats/crossings?route=nowhere", None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body.contains("nowhere"));
        db.finish().await;
    }

    #[tokio::test]
    async fn serves_schedules_by_route() {
        let state = Arc::new(AppState::default());
        let path = "/api/v1/schedule?route=seattle-bremerton";
        let (status, _, _) = get(&state, path, None).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        let now = now_ms();
        let date = |days| calendar::trip_date_after(now, days);
        let day = |days| ScheduleDay {
            trip_date: date(days),
            season: "Winter 2027".into(),
            pdf_url: None,
            terminals: vec![],
        };
        let route = |days: Vec<ScheduleDay>| {
            let schedule = RouteSchedule {
                route: "seattle-bremerton".into(),
                days,
                published_thru: None,
            };
            HashMap::from([("seattle-bremerton".to_string(), schedule)])
        };
        state.set_schedules(route(vec![day(0), day(1)]));
        let (status, headers, body) = get(&state, path, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CACHE_CONTROL], "public, max-age=600");
        assert!(body.contains("seattle-bremerton"));
        // A day ahead: still loading, then served alone, noting the last
        // day published.
        let ahead = format!("{path}&date={}", date(5));
        assert_eq!(
            get(&state, &ahead, None).await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        state.set_schedules_ahead(BTreeMap::from([(date(5), route(vec![day(5)]))]));
        state.set_published_thru(date(30));
        let (status, _, body) = get(&state, &ahead, None).await;
        assert_eq!(status, StatusCode::OK);
        let doc: RouteSchedule = serde_json::from_str(&body).unwrap();
        assert_eq!(doc.days, vec![day(5)]);
        assert_eq!(doc.published_thru, Some(date(30)));
        // Today's, from the two days held whole; and they note it too.
        let (_, _, body) = get(&state, &format!("{path}&date={}", date(0)), None).await;
        let doc: RouteSchedule = serde_json::from_str(&body).unwrap();
        assert_eq!(doc.days, vec![day(0)]);
        let (_, _, body) = get(&state, path, None).await;
        assert!(body.contains(&date(30)), "{body}");
        let gone = format!("{path}&date={}", date(-1));
        let unpublished = format!("{path}&date={}", date(31));
        for (path, status) in [
            ("/api/v1/schedule?route=nowhere", StatusCode::NOT_FOUND),
            ("/api/v1/schedule", StatusCode::BAD_REQUEST),
            (&format!("{path}&date=2027-02-30"), StatusCode::BAD_REQUEST),
            (&gone, StatusCode::NOT_FOUND),
            (&unpublished, StatusCode::NOT_FOUND),
        ] {
            assert_eq!(get(&state, path, None).await.0, status, "{path}");
        }
        let (_, _, body) = get(&state, &unpublished, None).await;
        assert!(body.contains("not_published"), "{body}");
    }

    #[tokio::test]
    async fn serves_plans() {
        use ferry_model::api::{Departure, Loading, Plan, Stop, TerminalDepartures};
        let state = Arc::new(AppState::default());
        let path = "/api/v1/plan?from=9&to=22";
        assert_eq!(
            get(&state, path, None).await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        // Boats from Fauntleroy to Vashon in an hour and in two.
        let now = now_ms();
        let departure = |hours: i64| Departure {
            departs_ms: now + hours * calendar::HOUR_MS,
            vessel_id: Some(1),
            vessel: "Cathlamet".into(),
            stops: vec![Stop {
                terminal: 22,
                arrives_ms: Some(now + hours * calendar::HOUR_MS + 20 * 60_000),
            }],
            loading: Loading::Both,
            notes: vec![],
        };
        let day = ScheduleDay {
            trip_date: calendar::trip_date(now),
            season: "Winter 2026".into(),
            pdf_url: None,
            terminals: vec![TerminalDepartures {
                terminal: 9,
                departures: vec![departure(1), departure(2)],
                notes: vec![],
            }],
        };
        let schedule = RouteSchedule {
            route: "fauntleroy-vashon-southworth".into(),
            days: vec![day],
            published_thru: None,
        };
        state.set_schedules(HashMap::from([(schedule.route.clone(), schedule)]));
        // Still loading until the leads, history and fares are here too.
        for set in 0..3 {
            assert_eq!(
                get(&state, path, None).await.0,
                StatusCode::SERVICE_UNAVAILABLE
            );
            match set {
                0 => state.set_advice_leads(Leads::new()),
                1 => state.set_plan_history(History::default()),
                _ => state.set_fares(FareSeasons::from_snapshot(
                    serde_json::from_value(serde_json::json!({
                        "seasons": [], "thru": 0, "flushed_ms": null, "at_ms": 0
                    }))
                    .unwrap(),
                )),
            }
        }
        let (status, headers, body) = get(&state, path, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(headers[header::CACHE_CONTROL], "public, max-age=60");
        let plan: Plan = serde_json::from_str(&body).unwrap();
        let departs: Vec<i64> = plan.options.iter().map(|o| o.there[0].departs_ms).collect();
        assert_eq!(
            departs,
            [now + calendar::HOUR_MS, now + 2 * calendar::HOUR_MS]
        );
        // No season of fares for the day: not known.
        assert_eq!(plan.options[0].fare_cents, None);
        // Asked again while fresh: the same document.
        let (_, again, _) = get(&state, path, None).await;
        assert_eq!(again[header::ETAG], headers[header::ETAG]);
        let gone = format!("{path}&date={}", calendar::trip_date_after(now, -1));
        for (path, status) in [
            ("/api/v1/plan?from=9", StatusCode::BAD_REQUEST),
            (
                "/api/v1/plan?from=9&to=22&stay_min=99999",
                StatusCode::BAD_REQUEST,
            ),
            (gone.as_str(), StatusCode::NOT_FOUND),
        ] {
            assert_eq!(get(&state, path, None).await.0, status, "{path}");
        }
    }

    #[tokio::test]
    async fn serves_published_advice() {
        let state = Arc::new(AppState::default());
        let path = "/api/v1/advice?terminal=7";
        assert_eq!(
            get(&state, path, None).await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        let doc = Doc::json(&serde_json::json!({"terminal": 7}));
        state.set_advice(HashMap::from([(7, doc)]), now_ms() + 30_000);
        let (status, headers, body) = get(&state, path, None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("\"terminal\":7"));
        // Fresh until the next publish, about 30 s away.
        let age = headers[header::CACHE_CONTROL].to_str().unwrap().to_string();
        assert!(
            age == "public, max-age=30" || age == "public, max-age=29",
            "{age}"
        );
        for (path, status) in [
            ("/api/v1/advice?terminal=9", StatusCode::NOT_FOUND),
            ("/api/v1/advice", StatusCode::BAD_REQUEST),
        ] {
            assert_eq!(get(&state, path, None).await.0, status, "{path}");
        }
    }

    #[tokio::test]
    async fn serves_statistics_again_while_fresh() {
        // No database: only what's kept can answer.
        let state = Arc::new(AppState::default());
        let path = "/api/v1/stats/crossings?route=edmonds-kingston";
        assert_eq!(
            get(&state, path, None).await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        let doc = Doc::json(&serde_json::json!({"route": "edmonds-kingston"}));
        state.cache_stats("crossings?route=edmonds-kingston&days=30".into(), doc, 300);
        // The same request however it's written: days as given or by default.
        for path in [
            path,
            "/api/v1/stats/crossings?route=edmonds-kingston&days=030",
        ] {
            let (status, headers, body) = get(&state, path, None).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert!(body.contains("edmonds-kingston"));
            assert_eq!(headers[header::CACHE_CONTROL], "public, max-age=300");
        }
        // A different window is a different document.
        let other = "/api/v1/stats/crossings?route=edmonds-kingston&days=7";
        assert_eq!(
            get(&state, other, None).await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        // Gone once stale.
        let doc = Doc::json(&serde_json::json!({}));
        state.cache_stats("advice?days=14".into(), doc, 0);
        assert!(state.cached_stats("advice?days=14").is_none());
        // Kept to MEMO_MAX: the one going stale soonest goes first.
        let doc = Doc::json(&serde_json::json!({}));
        state.cache_stats("short".into(), doc.clone(), 60);
        for i in 0..MEMO_MAX {
            state.cache_stats(format!("plan{i}"), doc.clone(), 600);
        }
        assert_eq!(state.stats.lock().unwrap().len(), MEMO_MAX);
        assert!(state.cached_stats("short").is_none());
        assert!(
            state
                .cached_stats("crossings?route=edmonds-kingston&days=30")
                .is_none()
        );
        assert!(state.cached_stats("plan0").is_some());
        assert!(
            state
                .cached_stats(&format!("plan{}", MEMO_MAX - 1))
                .is_some()
        );
    }

    #[tokio::test]
    async fn says_whether_boat_positions_are_being_recorded() {
        let state = Arc::new(AppState::default());
        let (status, _, body) = get(&state, "/recording", None).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(body.contains("database"), "{body}");

        let Some(db) = crate::db::tests::Scratch::new().await else {
            eprintln!("DATABASE_URL isn't set: skipping");
            return;
        };
        let _ = state.db.set(db.pool.clone());
        let path = Feed::Vessels.path();
        let boats = serde_json::json!([{"VesselID": 1}]);
        let recorded = |ms: i64, body: serde_json::Value| {
            let pool = db.pool.clone();
            async move {
                crate::db::insert_raw(&pool, path, ms, Some(200), Some(&body), None)
                    .await
                    .unwrap();
            }
        };
        let (status, _, body) = get(&state, "/recording", None).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(body.contains("no boat positions"), "{body}");

        // Ten minutes ago: stopped since.
        recorded(now_ms() - 600_000, boats.clone()).await;
        let (status, headers, body) = get(&state, "/recording", None).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(body.contains("last 600 s ago"), "{body}");
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");

        // WSF answering, but with nothing in it, isn't recording.
        recorded(now_ms() - 5_000, serde_json::json!([])).await;
        assert_eq!(
            get(&state, "/recording", None).await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );

        recorded(now_ms() - 5_000, boats).await;
        let (status, _, body) = get(&state, "/recording", None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("recording: boat positions 5 s ago"), "{body}");
        db.finish().await;
    }

    #[tokio::test]
    async fn answers_health_and_unknown_paths() {
        let state = Arc::new(AppState::default());
        assert_eq!(get(&state, "/healthz", None).await.0, StatusCode::OK);
        let (status, _, body) = get(&state, "/readyz", None).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(body.contains("database unreachable"));
        state.db_ok.store(true, Ordering::Relaxed);
        state.set_network(Doc::json(&serde_json::json!({})));
        assert_eq!(get(&state, "/readyz", None).await.0, StatusCode::OK);

        let (status, headers, body) = get(&state, "/api/v1/nope", None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(headers[header::CONTENT_TYPE], "application/json");
        let error: ApiError = serde_json::from_str(&body).unwrap();
        assert_eq!(error.error.code, "not_found");
    }
}
