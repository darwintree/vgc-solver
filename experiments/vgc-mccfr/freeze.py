"""Reduce sampled policies to action numbers for vgc-proof. No scores are exported."""

import argparse
import math
from pathlib import Path


def shape(text):
    m, n = map(int, text.split(","))
    if min(m, n) < 1:
        raise ValueError("empty action set")
    return m, n


def actions(path, side):
    with path.open() as stream:
        kind, *metadata = next(stream).split()
        if kind != "training":
            raise ValueError("expected a training log")
        header = dict(pair.split("=") for pair in metadata)
        totals = {}
        for line in stream:
            label, layer, node, player, m, n, visits, *policy = line.split()
            if label != "candidate" or int(player) not in (0, 1):
                raise ValueError("invalid training row")
            if int(player) != side:
                continue
            dims = int(m), int(n)
            count = dims[side]
            values = {}
            for entry in policy[:count]:
                index, p = entry.split("=")
                values[int(index)] = float(p)
            if (set(values) != set(range(count)) or int(visits) < 1
                    or any(not 0 <= p <= 1 for p in values.values())
                    or not math.isclose(sum(values.values()), 1, abs_tol=count * 1e-8)):
                raise ValueError(f"invalid sampled strategy at node {node}")
            group = totals.setdefault((int(layer), dims), [0.] * count)
            for index, p in values.items():
                group[index] += int(visits) * p
    order = {key: sorted(range(len(v)), key=lambda i: (-v[i], i))
             for key, v in totals.items()}
    return header, order


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path)
    parser.add_argument("direction", choices=("lower", "upper"))
    parser.add_argument("--rank", type=int, default=1, help="one-based first decision rank")
    parser.add_argument("--follow", metavar="M,N,K", action="append", default=[],
                        help="top K actions for the next M by N matrix")
    args = parser.parse_args()
    side = int(args.direction == "upper")
    header, order = actions(args.log, side)

    def check(dims, k):
        if dims[1-side] > 128 or not 1 <= k <= dims[side]:
            parser.error("rank or number of replies exceeds plan limits")

    dims = shape(header["shape"])
    check(dims, args.rank)
    r, c = map(int, header["root"].split(","))
    i = order[0, dims][args.rank-1]
    plan = [f"{r},{c},{dims[0]},{dims[1]},{i}"]
    for hint in args.follow:
        pair, k = hint.rsplit(",", 1)
        dims = shape(pair)
        check(dims, int(k))
        for j in order[1, dims][:int(k)]:
            plan.append(f"{dims[0]},{dims[1]},{j}")
    if len(plan) > 17:
        parser.error("at most 16 follow-up actions are supported")
    print(":".join(plan))


if __name__ == "__main__":
    main()
