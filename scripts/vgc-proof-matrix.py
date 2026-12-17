"""Cross-check the root strategy arithmetic on a vgc-proof inspect --cells dump.

The dump supplies the cell bounds. This check complements the independent
transition replay, which is still required for their provenance.
"""

import argparse
import json
from pathlib import Path


def read_dump(path, rows, cols):
    with path.open() as stream:
        summary = dict(token.split("=", 1) for token in next(stream).split() if "=" in token)
        size = int(summary["scale"])
        if size != 1 << 63 or (int(summary["rows"]), int(summary["cols"])) != (rows, cols):
            raise ValueError("unexpected dimensions or scale")
        weights = []
        for name, count in (("rows", rows), ("cols", cols)):
            key, data = next(stream).split("=", 1)
            axis = json.loads(data)
            if (key != name or len(axis) != count
                    or any(type(w) is not int or w < 0 for w in axis) or not sum(axis)):
                raise ValueError("invalid strategy weights")
            weights.append(axis)
        cells = {}
        for line in stream:
            tag, *entries = line.split()
            i, j, lo, hi, opened, total, mass, work, upper_work, group = map(int, entries)
            if (tag != "cell" or (i, j) in cells or not 0 <= i < rows or not 0 <= j < cols
                    or not 0 <= lo <= hi <= size or not 0 <= opened <= total
                    or not 0 <= mass <= size or not 0 <= upper_work <= work or group < 1):
                raise ValueError(f"invalid cell {i} {j}")
            cells[i, j] = lo, hi
    return summary, weights, cells


def evaluate(manifest, dump):
    actions = manifest["actions"]
    m, n = map(len, actions)
    summary, (x, y), cells = read_dump(dump, m, n)
    scale = int(summary["scale"])
    # Use direct ceil on the upper sum, distinct from the optimizer's
    # floor of the complementary score. Missing cells have full uncertainty.
    lo = [[cells.get((i, j), (0, scale))[0] for j in range(n)] for i in range(m)]
    hi = [[cells.get((i, j), (0, scale))[1] for j in range(n)] for i in range(m)]
    lower = [sum(x[i] * lo[i][j] for i in range(m)) // sum(x) for j in range(n)]
    upper = [-(-sum(y[j] * hi[i][j] for j in range(n)) // sum(y)) for i in range(m)]
    best_row = max(range(m), key=lambda i: min(lo[i]))
    best_col = min(range(n), key=lambda j: max(row[j] for row in hi))
    if min(lo[best_row]) > min(lower):
        x = [int(i == best_row) for i in range(m)]
        lower = lo[best_row]
    if max(row[best_col] for row in hi) < max(upper):
        y = [int(j == best_col) for j in range(n)]
        upper = [row[best_col] for row in hi]
    left, right = min(lower), max(upper)
    if left > right:
        raise ValueError("contradictory strategies")

    def witness(side, axis, replies, bound):
        return {
            "denominator": sum(axis),
            "strategy": [{"index": k, "weight": w, **actions[side][k]}
                         for k, w in enumerate(axis) if w],
            "binding": [{"index": k, **actions[1-side][k]}
                        for k, score in enumerate(replies) if score == bound],
            "replyTicks": replies,
        }

    published = [int(summary[k]) for k in ("lower", "upper")]
    return {
        "proof": int(summary["proof"]), "scale": scale, "published": published,
        "current": [left, right],
        "supportsPublished": published[0] <= left <= right <= published[1],
        "currentWidthLt20pct": 5 * (right - left) < scale,
        "p1": witness(0, x, lower, left), "p2": witness(1, y, upper, right),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path)
    parser.add_argument("dump", type=Path)
    args = parser.parse_args()
    result = evaluate(json.loads(args.manifest.read_text()), args.dump)
    print(json.dumps(result, indent=2))
    if not result["supportsPublished"]:
        raise SystemExit("Current weights alone do not recover both historical guarantees. Verify the history.")


if __name__ == "__main__":
    main()
