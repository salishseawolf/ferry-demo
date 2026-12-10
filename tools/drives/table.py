"""Asks a running OSRM (see build.sh) for the drive times between WSF
terminals, and between them and PLACES (destinations that aren't
terminals), by road alone (no ferries), and writes the pairs within
MAX_MIN to crates/server/data/drives.json.

    python3 tools/drives/table.py http://127.0.0.1:5077

The terminals are WSF's terminal locations as the offline harness saves
them (tools/dev/offline/answers/), less Sidney B.C., outside the extract.
"""

import json
import os
import sys
import urllib.request

TERMINALS = "tools/dev/offline/answers/terminals_rest_terminallocations.json"
OUT = "crates/server/data/drives.json"
# Drives longer than this aren't offered.
MAX_MIN = 90
OUTSIDE = {19}
# Places a trip may end at, by id (from 1000, clear of WSF's terminal ids,
# as ferry_model::api::SEATAC), name, and where to drive to: SeaTac's
# departures drive (as SEATAC_LON_LAT, where the map draws it).
PLACES = [(1000, "SeaTac Airport", 47.4436, -122.3015)]


def main(osrm):
    with open(TERMINALS) as f:
        terminals = [t for t in json.load(f) if t["TerminalID"] not in OUTSIDE]
    terminals.sort(key=lambda t: t["TerminalID"])
    places = [
        {"TerminalID": id, "TerminalName": name, "Latitude": lat, "Longitude": lon}
        for id, name, lat, lon in PLACES
    ]
    place_ids = {p["TerminalID"] for p in places}
    terminals += places
    coords = ";".join(f"{t['Longitude']},{t['Latitude']}" for t in terminals)
    url = f"{osrm}/table/v1/driving/{coords}?annotations=duration&exclude=ferry"
    with urllib.request.urlopen(url) as r:
        table = json.load(r)
    if table.get("code") != "Ok":
        sys.exit(f"OSRM: {table}")
    pairs = []
    for i, a in enumerate(terminals):
        for j, b in enumerate(terminals):
            s = table["durations"][i][j]
            both_places = a["TerminalID"] in place_ids and b["TerminalID"] in place_ids
            if i != j and not both_places and s is not None and s / 60 <= MAX_MIN:
                pairs.append([a["TerminalID"], b["TerminalID"], round(s / 60, 1)])
    doc = {
        "about": "Free-flow drive minutes between WSF terminals by road alone, "
        "from OSRM's car profile (tools/drives/build.sh)",
        "attribution": "© OpenStreetMap contributors, ODbL",
        "extract": os.environ.get("EXTRACT_DATE", ""),
        "max_min": MAX_MIN,
        "places": {str(id): name for id, name, _, _ in PLACES},
        "minutes": pairs,
    }
    os.makedirs(os.path.dirname(OUT), exist_ok=True)
    with open(OUT, "w") as f:
        json.dump(doc, f, indent=1, ensure_ascii=False)
        f.write("\n")
    names = {t["TerminalID"]: t["TerminalName"].strip() for t in terminals}
    for a, b, m in pairs:
        if a < b:
            print(f"{names[a]:>18} – {names[b]:<18} {m:5.1f} min")
    print(f"{len(pairs)} drives written to {OUT}")


if __name__ == "__main__":
    main(sys.argv[1])
