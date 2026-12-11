"""Asks a running OSRM (see build.sh) for the drive times between WSF
terminals, and between them and PLACES (destinations that aren't
terminals), by road alone (no ferries), and writes the pairs within
MAX_MIN to crates/server/data/drives.json, with those that pay the
Tacoma Narrows Bridge's toll (eastbound, into Tacoma). Then the roads each
of those drives takes: shared stretches merged into one line each (by
OpenStreetMap node), simplified to within SIMPLIFY_M, to
data/osrm/drive-roads-exact.json (out of git), with the lines each pair
takes; generalize.py makes the map's from them.

    python3 tools/drives/table.py http://127.0.0.1:5077

The terminals are WSF's terminal locations as the offline harness saves
them (tools/dev/offline/answers/), less Sidney B.C., outside the extract.
"""

import json
import math
import os
import sys
import urllib.request

TERMINALS = "tools/dev/offline/answers/terminals_rest_terminallocations.json"
OUT = "crates/server/data/drives.json"
ROADS_OUT = "data/osrm/drive-roads-exact.json"
# How far a simplified road may stray from OpenStreetMap's (m).
SIMPLIFY_M = 20.0
# Drives longer than this aren't offered.
MAX_MIN = 300
# The Tacoma Narrows bridges (lon, lat box): a drive through it heading
# east pays the toll (westbound is free).
NARROWS = ((-122.560, 47.262), (-122.543, 47.276))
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
    eastbound = write_roads(osrm, terminals, {(min(a, b), max(a, b)) for a, b, _ in pairs})
    doc = {
        "about": "Free-flow drive minutes between WSF terminals by road alone, "
        "from OSRM's car profile (tools/drives/build.sh), and those that cross the "
        "Tacoma Narrows eastbound (tolled)",
        "attribution": "© OpenStreetMap contributors, ODbL",
        "extract": os.environ.get("EXTRACT_DATE", ""),
        "max_min": MAX_MIN,
        "places": {str(id): name for id, name, _, _ in PLACES},
        "minutes": pairs,
        "narrows_east": sorted(eastbound),
    }
    os.makedirs(os.path.dirname(OUT), exist_ok=True)
    with open(OUT, "w") as f:
        json.dump(doc, f, indent=1, ensure_ascii=False)
        f.write("\n")
    names = {t["TerminalID"]: t["TerminalName"].strip() for t in terminals}
    for a, b, m in pairs:
        if a < b:
            print(f"{names[a]:>18} – {names[b]:<18} {m:5.1f} min")
    print(f"{len(pairs)} drives written to {OUT}, {len(eastbound)} crossing the Narrows eastbound")


def write_roads(osrm, terminals, pairs):
    """The roads of each pair's drive (one way, from the lower id: the
    other is near enough the same on a map), merged and simplified; and
    the drives (each way) that cross the Narrows eastbound."""
    at = {t["TerminalID"]: (t["Longitude"], t["Latitude"]) for t in terminals}
    coords = {}  # OSM node: (lon, lat)
    edges = {}  # (node, node), lower first: the pairs over it
    eastbound = []
    for a, b in sorted(pairs):
        (alon, alat), (blon, blat) = at[a], at[b]
        url = (
            f"{osrm}/route/v1/driving/{alon},{alat};{blon},{blat}"
            "?overview=full&geometries=geojson&annotations=nodes&exclude=ferry"
        )
        with urllib.request.urlopen(url) as r:
            route = json.load(r)
        if route.get("code") != "Ok":
            sys.exit(f"OSRM, {a} to {b}: {route}")
        points = route["routes"][0]["geometry"]["coordinates"]
        # Across the Narrows: east, a to b pays; west, b to a does (the
        # way back takes the same bridge).
        (w, s_), (e, n) = NARROWS
        on = [x for x, y in points if w <= x <= e and s_ <= y <= n]
        if len(on) >= 2 and abs(on[-1] - on[0]) > 0.004:
            eastbound.append([a, b] if on[-1] > on[0] else [b, a])
        nodes = [n for leg in route["routes"][0]["legs"] for n in leg["annotation"]["nodes"]]
        # Legs repeat the node they meet at; the geometry has one point
        # per node.
        nodes = [n for i, n in enumerate(nodes) if i == 0 or n != nodes[i - 1]]
        if len(nodes) != len(points):
            sys.exit(f"{a} to {b}: {len(nodes)} nodes for {len(points)} points")
        for n, p in zip(nodes, points):
            coords[n] = tuple(p)
        for u, v in zip(nodes, nodes[1:]):
            if u != v:
                edges.setdefault((min(u, v), max(u, v)), set()).add((a, b))
    lines = chains(edges)
    roads = [
        [[round(x, 5), round(y, 5)] for x, y in simplify([coords[n] for n in line])]
        for line, _ in lines
    ]
    taken = {pair: [] for pair in pairs}
    for i, (_, over) in enumerate(lines):
        for pair in over:
            taken[pair].append(i)
    doc = {
        "about": "The roads of the drives in drives.json, from OSRM's car profile "
        "(tools/drives/build.sh): each shared stretch once, simplified to within "
        f"{SIMPLIFY_M:.0f} m, and the roads each pair's drive takes",
        "attribution": "© OpenStreetMap contributors, ODbL",
        "extract": os.environ.get("EXTRACT_DATE", ""),
        "roads": roads,
        "pairs": [[a, b, taken[(a, b)]] for a, b in sorted(pairs)],
    }
    with open(ROADS_OUT, "w") as f:
        json.dump(doc, f, separators=(",", ":"))
        f.write("\n")
    points = sum(len(r) for r in roads)
    print(f"{len(roads)} roads, {points} points, for {len(pairs)} pairs, to {ROADS_OUT}")
    return eastbound


def chains(edges):
    """The edges joined into lines that break where roads meet or part, or
    where the pairs over them change; each with the pairs over it."""
    links = {}
    for u, v in edges:
        links.setdefault(u, []).append(v)
        links.setdefault(v, []).append(u)

    def key(u, v):
        return (min(u, v), max(u, v))

    def through(n):
        # A node a line runs through: two edges, and the same pairs on both.
        return len(links[n]) == 2 and edges[key(n, links[n][0])] == edges[key(n, links[n][1])]

    done = set()
    lines = []
    starts = [n for n in links if not through(n)] + list(links)
    for start in starts:
        for nxt in links[start]:
            if key(start, nxt) in done:
                continue
            line, prev, cur = [start], start, nxt
            done.add(key(prev, cur))
            while True:
                line.append(cur)
                if not through(cur) or cur == start:
                    break
                step = next(n for n in links[cur] if n != prev)
                if key(cur, step) in done:
                    break
                done.add(key(cur, step))
                prev, cur = cur, step
            lines.append((line, edges[key(line[0], line[1])]))
    return lines


def simplify(points):
    """Douglas-Peucker to within SIMPLIFY_M, measured on a local flat
    projection."""
    if len(points) < 3:
        return points
    lat0 = math.radians(points[0][1])
    kx, ky = 111_320 * math.cos(lat0), 110_540

    def flat(p):
        return (p[0] * kx, p[1] * ky)

    xy = [flat(p) for p in points]
    keep = [False] * len(points)
    keep[0] = keep[-1] = True
    stack = [(0, len(points) - 1)]
    while stack:
        i, j = stack.pop()
        (x1, y1), (x2, y2) = xy[i], xy[j]
        dx, dy = x2 - x1, y2 - y1
        length = math.hypot(dx, dy)
        far, far_k = -1.0, None
        for k in range(i + 1, j):
            x, y = xy[k]
            d = (
                abs(dy * (x - x1) - dx * (y - y1)) / length
                if length > 0
                else math.hypot(x - x1, y - y1)
            )
            if d > far:
                far, far_k = d, k
        if far_k is not None and far > SIMPLIFY_M:
            keep[far_k] = True
            stack += [(i, far_k), (far_k, j)]
    return [p for p, k in zip(points, keep) if k]


if __name__ == "__main__":
    main(sys.argv[1])
