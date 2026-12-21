"""Reprice two frozen root mixtures. Rebuild the recursive prices separately."""

import csv
import io
import json
import tarfile
from pathlib import Path

W = 2**32
DATA = Path(__file__).parent


def read(experiment, name):
    with tarfile.open(DATA / f"13-bulk-{experiment}-2026-12-20.tar.gz") as f:
        return f.extractfile(name).read().decode("utf-8")


def check(rows, weights):
    assert len(rows) == len(set(rows)) and all(i in range(100) for i in rows)
    assert set(weights) <= set(rows) and sum(weights.values()) == W
    assert all(type(x) is int and 0 <= x <= W for x in weights.values())
    assert all(len(row) == 100 for row in rows.values())
    assert all(type(x) is int and 0 <= x <= W for row in rows.values() for x in row)
    scores = [sum(w * rows[i][j] for i, w in weights.items()) // W for j in range(100)]
    return scores


def p1():
    raw = read("pha-relay", "relay/expected/full")
    plan, price = map(json.loads, raw.splitlines()[:2])
    assert plan["mode"] == price["matrix"] == "full"
    assert plan["side"] == price["side"] == 0
    assert len(price["rows"]) == len(set(price["rows"])) == 4
    assert len(price["prices"]) == 400
    rows = {
        i: [4 * x for x in price["prices"][100 * k : 100 * (k + 1)]]
        for k, i in enumerate(price["rows"])
    }
    assert len(plan["root"]) == len(dict(plan["root"]))
    scores = check(rows, dict(plan["root"]))
    assert [x // 4 for x in scores] == plan["scores"]
    assert min(scores) // 4 == plan["units"]
    return rows, scores


def p2():
    raw = read("four-mix", "four-mix/expected/protected/matrix.tsv")
    data = list(csv.DictReader(io.StringIO(raw), delimiter="\t"))
    rows = {int(r["row"]): [int(r[f"p{i}"]) for i in range(100)] for r in data}
    assert len(rows) == len(data) == 20
    scores = check(rows, {int(r["row"]): int(r["weight"]) for r in data})
    raw = read("four-mix", "four-mix/expected/protected/columns.tsv")
    columns = list(csv.DictReader(io.StringIO(raw), delimiter="\t"))
    assert len(columns) == 100
    assert {int(c["col"]): int(c["q32"]) for c in columns} == dict(enumerate(scores))
    return rows, scores


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Enable Python assertions")
    left, a = p1()
    right, b = p2()
    assert all(left[i][j] + right[j][i] <= W for i in left for j in right)
    for name, values in [("P1", a), ("P2", b)]:
        print(name, min(values), [j for j, x in enumerate(values) if x - min(values) < 4])
    lo, hi = min(a), W - min(b)
    print(lo, hi, hi - lo, W)
    print(lo / W, hi / W, (hi - lo) / W)
