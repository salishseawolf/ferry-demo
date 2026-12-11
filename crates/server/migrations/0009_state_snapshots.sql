-- Snapshots of what the server holds in memory for planning: the
-- schedules, the days ahead, the fares, the history summary and the
-- advice leads, each saved as it's loaded and read back at start, before
-- anything is served, so a restart or deploy doesn't leave plans without
-- them while they load again (crates/server/src/snapshot.rs). One row a
-- snapshot, replaced each time.
CREATE TABLE state_snapshots (
    name text PRIMARY KEY,
    saved_at timestamptz NOT NULL,
    body jsonb NOT NULL
);
