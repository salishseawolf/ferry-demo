"""Generalizes the drives' roads for the map, for looks over accuracy:
roads running near each other (within MERGE_M) become one line, as an
atlas would draw them. Reads data/osrm/drive-roads-exact.json (table.py)
and writes crates/server/data/drive-roads.json, the roads and the ones
each pair of ends takes, as the server serves them.

    python3 tools/drives/generalize.py

Each road is walked in steps of STEP_M, and each step snapped to the
nearest anchor within MERGE_M, or made an anchor itself: longer roads
first, so the main roads place the anchors, and the terminals (and
SeaTac) pinned as anchors, so lines still end at them. Roads that snap to
the same anchors in turn are then one line; each anchor moves to the
middle of the points it caught (pinned ones stay), and the lines are
simplified to within SIMPLIFY_M and smoothed (Chaikin, SMOOTHING rounds).
"""

import json
import math
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from table import OUTSIDE, PLACES, TERMINALS, chains  # noqa: E402

EXACT = "data/osrm/drive-roads-exact.json"
OUT = "crates/server/data/drive-roads.json"
# Roads closer than this become one (m); the steps they're walked in; how
# far a line may stray from its anchors once simplified; smoothing rounds.
MERGE_M = 2500.0
STEP_M = 400.0
SIMPLIFY_M = 250.0
SMOOTHING = 3

# A flat projection about the middle of the Sound, near enough at this size.
LAT0 = math.radians(47.8)
KX, KY = 111_320 * math.cos(LAT0), 110_540


def flat(p):
    return (p[0] * KX, p[1] * KY)


def lonlat(p):
    return (p[0] / KX, p[1] / KY)


def walk(points):
    """`points` (flat) with a point every STEP_M or so along it."""
    out = [points[0]]
    for (x1, y1), (x2, y2) in zip(points, points[1:]):
        n = max(1, math.ceil(math.hypot(x2 - x1, y2 - y1) / STEP_M))
        out += [(x1 + (x2 - x1) * k / n, y1 + (y2 - y1) * k / n) for k in range(1, n + 1)]
    return out


class Anchors:
    """Points steps snap to, found by a grid of MERGE_M cells."""

    def __init__(self):
        self.at = []  # each anchor's place
        self.pinned = []
        self.caught = []  # the points it caught
        self.grid = {}
        # The anchor each point went to: where roads meet, the same point
        # ends both, and must snap the same for them to stay joined.
        self.snapped = {}

    def cell(self, p):
        return (int(p[0] // MERGE_M), int(p[1] // MERGE_M))

    def add(self, p, pinned=False):
        i = len(self.at)
        self.at.append(p)
        self.pinned.append(pinned)
        self.caught.append([])
        self.grid.setdefault(self.cell(p), []).append(i)
        return i

    def snap(self, p):
        if p in self.snapped:
            return self.snapped[p]
        cx, cy = self.cell(p)
        near = [
            (math.hypot(p[0] - self.at[i][0], p[1] - self.at[i][1]), i)
            for dx in (-1, 0, 1)
            for dy in (-1, 0, 1)
            for i in self.grid.get((cx + dx, cy + dy), [])
        ]
        d, i = min(near, default=(math.inf, None))
        if i is None or d > MERGE_M:
            i = self.add(p)
        self.caught[i].append(p)
        self.snapped[p] = i
        return i

    def settle(self):
        """Each anchor to the middle of what it caught; pinned ones stay."""
        for i, caught in enumerate(self.caught):
            if caught and not self.pinned[i]:
                n = len(caught)
                self.at[i] = (sum(x for x, _ in caught) / n, sum(y for _, y in caught) / n)


def simplify(points):
    """Douglas-Peucker to within SIMPLIFY_M (flat points)."""
    if len(points) < 3:
        return points
    keep = [False] * len(points)
    keep[0] = keep[-1] = True
    stack = [(0, len(points) - 1)]
    while stack:
        i, j = stack.pop()
        (x1, y1), (x2, y2) = points[i], points[j]
        dx, dy = x2 - x1, y2 - y1
        length = math.hypot(dx, dy)
        far, far_k = -1.0, None
        for k in range(i + 1, j):
            x, y = points[k]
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


def smooth(points):
    """Chaikin's corner cutting, the ends kept where they are."""
    for _ in range(SMOOTHING):
        if len(points) < 3:
            return points
        cuts = []
        for (x1, y1), (x2, y2) in zip(points, points[1:]):
            cuts += [
                (0.75 * x1 + 0.25 * x2, 0.75 * y1 + 0.25 * y2),
                (0.25 * x1 + 0.75 * x2, 0.25 * y1 + 0.75 * y2),
            ]
        points = [points[0]] + cuts[1:-1] + [points[-1]]
    return points


def trim(edges, anchors, end_at):
    """Takes each pair off the dead ends of its roads but its own two ends
    (the anchors on them nearest its terminals, `end_at`), again until
    there are none: where a drive overshot and came back (one-way streets
    by a terminal), merging leaves a spur. Roads no pair is over any more
    go."""
    for pair in {p for pairs in edges.values() for p in pairs}:
        mine = {e for e, pairs in edges.items() if pair in pairs}
        nodes = {n for e in mine for n in e}
        keep = {min(nodes, key=lambda n: math.dist(anchors.at[n], end_at[end])) for end in pair}
        while True:
            degree = {}
            for u, v in mine:
                degree[u] = degree.get(u, 0) + 1
                degree[v] = degree.get(v, 0) + 1
            spurs = {e for e in mine if any(degree[n] == 1 and n not in keep for n in e)}
            if not spurs:
                break
            mine -= spurs
            for e in spurs:
                edges[e].discard(pair)
    for e in [e for e, pairs in edges.items() if not pairs]:
        del edges[e]


def check(doc):
    """Each pair's roads, end to end: just two dead ends, its own."""
    def key(p):
        return (round(p[0], 4), round(p[1], 4))

    bad = []
    for a, b, roads in doc["pairs"]:
        ends = {}
        for r in roads:
            for p in (doc["roads"][r][0], doc["roads"][r][-1]):
                ends[key(p)] = ends.get(key(p), 0) + 1
        if sum(1 for n in ends.values() if n == 1) != 2:
            bad.append((a, b))
    if bad:
        sys.exit(f"roads with spurs or gaps for {bad}")


def main():
    with open(EXACT) as f:
        exact = json.load(f)
    with open(TERMINALS) as f:
        ends = [
            (t["TerminalID"], (t["Longitude"], t["Latitude"]))
            for t in json.load(f)
            if t["TerminalID"] not in OUTSIDE
        ]
    ends += [(id, (lon, lat)) for id, _, lat, lon in PLACES]

    # The pairs over each exact road.
    over = [set() for _ in exact["roads"]]
    for a, b, roads in exact["pairs"]:
        for r in roads:
            over[r].add((a, b))

    anchors = Anchors()
    for _, at in ends:
        anchors.add(flat(at), pinned=True)
    end_at = {id: flat(at) for id, at in ends}
    order = sorted(
        range(len(exact["roads"])),
        key=lambda r: -sum(
            math.dist(flat(p), flat(q)) for p, q in zip(exact["roads"][r], exact["roads"][r][1:])
        ),
    )
    # Each road as the anchors it passes, in turn.
    passes = {}
    for r in order:
        steps = walk([flat(p) for p in exact["roads"][r]])
        ids = [anchors.snap(p) for p in steps]
        passes[r] = [i for k, i in enumerate(ids) if k == 0 or i != ids[k - 1]]
    anchors.settle()

    edges = {}
    for r, ids in passes.items():
        for u, v in zip(ids, ids[1:]):
            if u != v:
                edges.setdefault((min(u, v), max(u, v)), set()).update(over[r])
    trim(edges, anchors, end_at)
    lines = chains(edges)
    roads = []
    for line, _ in lines:
        points = smooth(simplify([anchors.at[i] for i in line]))
        roads.append([[round(x, 5), round(y, 5)] for x, y in map(lonlat, points)])
    taken = {}
    for i, (_, pairs) in enumerate(lines):
        for pair in pairs:
            taken.setdefault(tuple(pair), []).append(i)
    pairs = sorted({tuple(p[:2]) for p in exact["pairs"]})
    missing = [p for p in pairs if p not in taken]
    if missing:
        sys.exit(f"no roads left for {missing}")
    doc = {
        "about": "The roads of the drives in drives.json, generalized for the map "
        f"(tools/drives/generalize.py): roads within {MERGE_M:.0f} m merged, "
        "simplified and smoothed; and the roads each pair's drive takes",
        "attribution": exact.get("attribution", ""),
        "extract": exact.get("extract", ""),
        "roads": roads,
        "pairs": [[a, b, taken[(a, b)]] for a, b in pairs],
    }
    check(doc)
    with open(OUT, "w") as f:
        json.dump(doc, f, separators=(",", ":"))
        f.write("\n")
    points = sum(len(r) for r in roads)
    print(f"{len(roads)} roads, {points} points, for {len(pairs)} pairs, to {OUT}")


if __name__ == "__main__":
    main()
