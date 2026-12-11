#!/usr/bin/env bash
# Builds crates/server/data/drives.json, the trip planner's free-flow
# drive times between terminals (docs/trip-planner.md, phase 2): routes
# Geofabrik's Washington extract with OSRM's official image, in podman,
# and asks it for the time between every pair of terminals by road alone,
# and the roads between them, then generalizes those for the map
# (generalize.py: GENERALIZE_ONLY=1 to redo just that, without OSRM).
#
#     tools/drives/build.sh        # REFRESH=1 to download the extract again
#
# The extract (about 370 MB) and OSRM's files stay under data/osrm/, out
# of git. Map data © OpenStreetMap contributors, under the ODbL.
set -euo pipefail
cd "$(dirname "$0")/../.."

IMAGE=ghcr.io/project-osrm/osrm-backend:v5.27.1
EXTRACT_URL=https://download.geofabrik.de/north-america/us/washington-latest.osm.pbf
DIR=data/osrm
PBF=$DIR/washington-latest.osm.pbf
PORT=${OSRM_PORT:-5077}
NAME=ferry-drives-osrm

if [ -n "${GENERALIZE_ONLY:-}" ]; then
  exec python3 tools/drives/generalize.py
fi
mkdir -p "$DIR"
if [ ! -f "$PBF" ] || [ -n "${REFRESH:-}" ]; then
  echo "Downloading the Washington extract"
  curl -sSfL -A "ferry-demo drive table" -o "$PBF.part" "$EXTRACT_URL"
  mv "$PBF.part" "$PBF"
  rm -f "$DIR"/washington-latest.osrm*
fi
osrm() { podman run --rm --user 0 -v "$PWD/$DIR:/data:Z" "$IMAGE" "$@"; }
if [ ! -f "$DIR/washington-latest.osrm.mldgr" ]; then
  echo "Routing the extract (a few minutes)"
  osrm osrm-extract -p /opt/car.lua /data/washington-latest.osm.pbf
  osrm osrm-partition /data/washington-latest.osrm
  osrm osrm-customize /data/washington-latest.osrm
fi

podman rm -f "$NAME" >/dev/null 2>&1 || true
podman run -d --rm --name "$NAME" --user 0 --network host -v "$PWD/$DIR:/data:Z" "$IMAGE" \
  osrm-routed --algorithm mld --port "$PORT" /data/washington-latest.osrm >/dev/null
trap 'podman stop "$NAME" >/dev/null 2>&1 || true' EXIT
for _ in $(seq 60); do
  curl -sf "http://127.0.0.1:$PORT/nearest/v1/driving/-122.34,47.60" >/dev/null && break
  sleep 1
done
EXTRACT_DATE=$(date -u -r "$PBF" +%F) python3 tools/drives/table.py "http://127.0.0.1:$PORT"
python3 tools/drives/generalize.py
