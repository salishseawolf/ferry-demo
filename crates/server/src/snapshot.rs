//! Snapshots of what the server holds in memory for planning (the
//! `state_snapshots` table): the schedules, the days ahead, the fares, the
//! history summary and the advice leads. Each is saved as it's loaded, and
//! all are read back at start, before anything is served or loaded again,
//! so a restart or a deploy doesn't leave plans without schedules, fares or
//! records while the loaders catch up (they then refresh as ever).

use std::collections::HashMap;

use ferry_model::api::RouteSchedule;
use serde::Serialize;
use serde::de::DeserializeOwned;
use sqlx::PgPool;

use crate::calendar;
use crate::db;
use crate::fares::{FareSeasons, FaresSnapshot};
use crate::http::{AppState, DaysAhead, Leads};
use crate::planning::{History, HistorySnapshot};

/// The snapshots, by name.
pub const SCHEDULES: &str = "schedules";
pub const SCHEDULES_AHEAD: &str = "schedules_ahead";
pub const FARES: &str = "fares";
pub const HISTORY: &str = "plan_history";
pub const LEADS: &str = "advice_leads";

/// Saves `value` as snapshot `name`, in the background; a failure is
/// logged, and the server carries on with what it holds. Nothing is saved
/// without a database (tests).
pub fn keep<T: Serialize>(state: &AppState, name: &'static str, value: &T) {
    let Some(pool) = state.db.get().cloned() else {
        return;
    };
    let body = match serde_json::to_value(value) {
        Ok(body) => body,
        Err(e) => {
            tracing::warn!(name, "snapshot not made: {e}");
            return;
        }
    };
    tokio::spawn(async move {
        if let Err(e) = db::save_snapshot(&pool, name, &body).await {
            tracing::warn!(name, "snapshot not saved: {e:#}");
        }
    });
}

/// The advice leads as kept: as pairs, JSON's keys being text.
pub fn leads(leads: &Leads) -> Vec<((u32, i64), u32)> {
    leads.iter().map(|(k, v)| (*k, *v)).collect()
}

/// Puts each snapshot saved back into `state`, at `now_ms`: the days ahead
/// but those gone by. One that can't be read is skipped (and logged), to be
/// loaded afresh.
pub async fn restore(pool: &PgPool, state: &AppState, now_ms: i64) {
    let mut restored = Vec::new();
    if let Some(schedules) = load::<HashMap<String, RouteSchedule>>(pool, SCHEDULES).await {
        // The last day published, as the schedules noted it.
        let thru = schedules.values().find_map(|s| s.published_thru.clone());
        if let Some(thru) = thru {
            state.set_published_thru(thru);
        }
        state.set_schedules(schedules);
        restored.push(SCHEDULES);
    }
    if let Some(mut ahead) = load::<DaysAhead>(pool, SCHEDULES_AHEAD).await {
        let today = calendar::trip_date(now_ms);
        ahead.retain(|date, _| *date >= today);
        state.set_schedules_ahead(ahead);
        restored.push(SCHEDULES_AHEAD);
    }
    if let Some(fares) = load::<FaresSnapshot>(pool, FARES).await {
        state.set_fares(FareSeasons::from_snapshot(fares));
        restored.push(FARES);
    }
    if let Some(history) = load::<HistorySnapshot>(pool, HISTORY).await {
        state.set_plan_history(History::from_snapshot(history));
        restored.push(HISTORY);
    }
    if let Some(leads) = load::<Vec<((u32, i64), u32)>>(pool, LEADS).await {
        state.set_advice_leads(leads.into_iter().collect());
        restored.push(LEADS);
    }
    tracing::info!(?restored, "snapshots restored");
}

/// Snapshot `name`, if it was saved and still reads.
async fn load<T: DeserializeOwned>(pool: &PgPool, name: &str) -> Option<T> {
    match db::load_snapshot(pool, name).await {
        Ok(Some((saved_ms, body))) => match serde_json::from_str(&body) {
            Ok(value) => {
                let age_min = (crate::wsf::now_ms() - saved_ms) / 60_000;
                tracing::debug!(name, age_min, "snapshot read");
                Some(value)
            }
            Err(e) => {
                tracing::warn!(name, "snapshot unreadable, loading afresh: {e}");
                None
            }
        },
        Ok(None) => None,
        Err(e) => {
            tracing::warn!(name, "snapshot not read: {e:#}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fares::Crossing;
    use ferry_model::api::FareItem;

    /// Saved, then read back into a fresh state: all of it, but days ahead
    /// gone by. Against a real Postgres (see db::tests).
    #[tokio::test]
    async fn restores_what_was_saved() {
        let Some(db) = crate::db::tests::Scratch::new().await else {
            eprintln!("DATABASE_URL isn't set: skipping");
            return;
        };
        let pool = &db.pool;
        let now = crate::wsf::now_ms();
        let today = calendar::trip_date(now);
        let yesterday = calendar::trip_date_after(now, -1);
        let route = |thru: Option<&str>| RouteSchedule {
            route: "seattle-bremerton".into(),
            days: Vec::new(),
            published_thru: thru.map(str::to_string),
        };
        let near = HashMap::from([("seattle-bremerton".to_string(), route(Some("2027-03-20")))]);
        let ahead: DaysAhead = [yesterday.clone(), today.clone()]
            .into_iter()
            .map(|d| {
                (
                    d,
                    HashMap::from([("seattle-bremerton".to_string(), route(None))]),
                )
            })
            .collect();
        let leads_held: Leads = HashMap::from([((7, now), 45)]);
        for (name, body) in [
            (SCHEDULES, serde_json::to_value(&near).unwrap()),
            (SCHEDULES_AHEAD, serde_json::to_value(&ahead).unwrap()),
            (LEADS, serde_json::to_value(leads(&leads_held)).unwrap()),
            (
                HISTORY,
                serde_json::to_value(History::default().snapshot()).unwrap(),
            ),
        ] {
            db::save_snapshot(pool, name, &body).await.unwrap();
        }
        // Saved again: replaced, not added.
        db::save_snapshot(pool, SCHEDULES, &serde_json::to_value(&near).unwrap())
            .await
            .unwrap();

        let state = AppState::default();
        restore(pool, &state, now).await;
        assert!(
            state
                .route_schedules()
                .unwrap()
                .contains_key("seattle-bremerton")
        );
        assert_eq!(state.published_thru().as_deref(), Some("2027-03-20"));
        let days: Vec<String> = state.schedules_ahead().unwrap().keys().cloned().collect();
        assert_eq!(days, [today]);
        assert_eq!(*state.advice_leads().unwrap(), leads_held);
        assert!(state.plan_history().is_some());
        // Never saved: still to load.
        assert!(state.fares().is_none());
        db.finish().await;
    }

    /// Each snapshot through JSON and back is what it was.
    #[test]
    fn snapshots_survive_json() {
        let round = |json: serde_json::Value| json.to_string();
        let leads: Leads = HashMap::from([((9, 1_000), 20), ((22, 2_000), 45)]);
        let kept = serde_json::to_value(super::leads(&leads)).unwrap();
        let back: Vec<((u32, i64), u32)> = serde_json::from_str(&round(kept)).unwrap();
        assert_eq!(back.into_iter().collect::<Leads>(), leads);

        let crossing = Crossing {
            collection: "At Fauntleroy".into(),
            items: vec![FareItem {
                id: 1,
                name: "Adult".into(),
                category: "Passenger".into(),
                cents: 1135,
            }],
        };
        let fares = FareSeasons::from_snapshot(
            serde_json::from_value(serde_json::json!({
                "seasons": [[20_000, [[[9, 22], crossing]]]],
                "thru": 20_100, "flushed_ms": 5, "at_ms": 6
            }))
            .unwrap(),
        );
        let again = FareSeasons::from_snapshot(
            serde_json::from_str(&round(serde_json::to_value(fares.snapshot()).unwrap())).unwrap(),
        );
        assert_eq!(again.thru, 20_100);
        let table = again.table(20_050).unwrap();
        assert_eq!(table.get(&(9, 22)).unwrap().items[0].cents, 1135);

        let history: History =
            History::from_snapshot(serde_json::from_str(r#"{"sailings": [[[9, 22], [[600, 3], [660, null]]]], "crossing_min": [[[9, 22], 20.5]]}"#).unwrap());
        let again = History::from_snapshot(
            serde_json::from_str(&round(serde_json::to_value(history.snapshot()).unwrap()))
                .unwrap(),
        );
        assert_eq!(again.crossing_min.get(&(9, 22)), Some(&20.5));
    }
}
