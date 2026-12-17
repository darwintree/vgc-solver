"""Run single-threaded macOS proof slices under the daytime budget."""

import argparse
from collections import deque
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import tempfile
import time


def read(*args):
    return subprocess.check_output(args, text=True)


def swap_bytes():
    stats = read("vm_stat")
    page = int(re.search(r"page size of (\d+)", stats)[1])
    return int(re.search(r"Swapouts:\s+(\d+)", stats)[1]) * page


MIB = 1 << 20
SWAP_BURST_MIB = 512
SWAP_STEADY_MIB_S = 4


class SwapWatch:
    """Host-wide counters. Keep the same history across short plans."""

    def __init__(self, now, written):
        self.last = now, written
        self.rates = deque(maxlen=6)

    def observe(self, now, written):
        t, before = self.last
        dt = now - t
        delta = (written - before) / MIB
        if dt <= 0 or delta < 0:
            self.rates.clear()
            self.last = now, written
            return None
        # A plan can finish a few milliseconds after a poll. Carry short
        # tails into the next sample instead of extrapolating a tiny delta.
        if dt < 2 and delta < SWAP_BURST_MIB:
            return None
        self.last = now, written
        rate = delta / dt
        self.rates.append(rate)
        recent = list(self.rates)
        if delta >= SWAP_BURST_MIB:
            return "burst"
        if len(recent) >= 2 and min(recent[-2:]) >= 32:
            return "rapid"
        if sum(r >= 16 for r in recent[-4:]) >= 3:
            return "sustained"
        if len(recent) == 6 and min(recent) >= SWAP_STEADY_MIB_S:
            return "steady"
        return None


def wait_for_swap(windows=10):
    """Admit small background writes during recovery, below the steady rate."""
    for _ in range(windows):
        start, before = time.monotonic(), swap_bytes()
        time.sleep(8)
        now, written = time.monotonic(), swap_bytes()
        delta = (written - before) / MIB
        if 0 <= delta < SWAP_STEADY_MIB_S * min(8, now - start):
            return SwapWatch(now, written)
        print(f"Swap cooldown: {delta:.2f} MiB in {now-start:.1f}s", flush=True)
    raise SystemExit("deferring on sustained swap")


def pressure(path, light):
    if "AC Power" not in read("pmset", "-g", "batt").splitlines()[0]:
        return "battery"
    if shutil.disk_usage(path).free < 8704 * MIB:
        return "disk reserve"
    therm = read("pmset", "-g", "therm")
    if re.search(r"CPU_Speed_Limit\s*=\s*(?!100)\d", therm):
        return "thermal throttling"
    level = int(read("sysctl", "-n", "kern.memorystatus_vm_pressure_level"))
    if level != 1 and not (light and level == 2):
        return "memory pressure"
    return None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("seconds", type=int)
    parser.add_argument("--ram-mib", type=int, default=512)
    parser.add_argument("--max-disk-mib", type=int, default=2048)
    parser.add_argument("--upper-column", type=int)
    plans = parser.add_mutually_exclusive_group()
    plans.add_argument("--upper-plan", metavar="R,C,M,N,J[:m,n,j...]",
                       help="try P2 column J against all M rows, then optional third-turn columns")
    plans.add_argument("--lower-plan", metavar="R,C,M,N,I[:m,n,i...]",
                       help="try P1 row I against all N columns, then optional third-turn rows")
    plans.add_argument("--upper-sweep", metavar="C,P[:r,r,...]",
                       help="deepen the first P upper corners in column C for all or listed rows")
    plans.add_argument("--lower-sweep", metavar="R,P[:c,c,...]",
                       help="deepen the first P lower corners in row R for all or listed columns")
    plans.add_argument("--plan-list", type=Path, metavar="FILE",
                       help='JSON rows [seconds, "upper" or "lower", plan, optional path]. Seconds is the combined search limit.')
    parser.add_argument("--path", metavar="R,C,E,S[:r,c,e,s...]",
                        help="start the plan at this stored position on resume")
    parser.add_argument("--refine-plan", type=int, metavar="P",
                        help="deepen the first P events per final decision cell for each plan (1..1024)")
    parser.add_argument("--upper-mix", action="store_true")
    parser.add_argument("--short-lines", action="store_true")
    parser.add_argument("--repeat", type=int, default=1, help="maximum number of slices")
    args = parser.parse_args()
    if args.path and not (args.upper_plan or args.lower_plan):
        parser.error("--path needs a single upper or lower plan")
    if args.refine_plan is not None:
        if not 1 <= args.refine_plan <= 1024:
            parser.error("--refine-plan requires 1..1024 events")
        if args.upper_plan is None and args.lower_plan is None and args.plan_list is None:
            parser.error("--refine-plan requires --upper-plan, --lower-plan or --plan-list")
    if not (args.repeat > 0 and 0 < args.seconds and 0 < args.ram_mib <= 2048 and 0 < args.max_disk_mib <= 4608):
        parser.error("budget out of range")
    if args.plan_list:
        rows = json.loads(args.plan_list.read_bytes())
        if args.repeat != 1 or not isinstance(rows, list) or not rows:
            parser.error("--plan-list needs one nonempty list and --repeat 1")
        if not all(isinstance(row, list) and len(row) in (3, 4) and
                   (len(row) == 3 or (isinstance(row[3], str) and
                    re.fullmatch(r"\d+,\d+,\d+,[01](?::\d+,\d+,\d+,[01]){0,15}", row[3]))) and
                   type(row[0]) is int and 0 < row[0] <= 60 and row[1] in ("upper", "lower") and
                   isinstance(row[2], str) and re.fullmatch(r"\d+(?:,\d+){4}(?::\d+,\d+,\d+){0,16}", row[2])
                   for row in rows):
            parser.error("invalid plan or slice outside 1..60 seconds")
        if sum(row[0] for row in rows) > args.seconds:
            parser.error("plan list exceeds the combined search limit")
        args.repeat = len(rows)
    if os.getpriority(os.PRIO_PROCESS, 0) < 10:
        os.nice(15)
    with (args.directory / "writer.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        watch = None if args.repeat > 1 or args.plan_list else SwapWatch(time.monotonic(), swap_bytes())
        for batch in range(args.repeat):
            if args.plan_list:
                args.seconds, side, plan, *route = rows[batch]
                args.path = route[0] if route else None
                args.upper_plan = plan if side == "upper" else None
                args.lower_plan = plan if side == "lower" else None
            remaining = args.seconds
            for attempt in range(3):
                if watch is None:
                    watch = wait_for_swap()
                print(time.strftime("%Y-%m-%d %H:%M:%S"),
                      f"batch={batch + 1} attempt={attempt + 1} remaining_s={remaining:.3f}", flush=True)
                if args.plan_list:
                    print(side, plan, *route, flush=True)
                result, wall = run_slice(args, watch, remaining)
                if result == "stop":
                    return
                if result == "done":
                    break
                # A swap checkpoint preserves completed work. Resume this
                # plan with only its unused budget, not a fresh time slice.
                watch = None
                remaining -= wall
                if remaining < 3:
                    break
                if attempt == 2:
                    raise SystemExit("deferring after repeated swap checkpoints")


def run_slice(args, watch, remaining):
    base = args.directory
    inp, store = base / "input", base / "store"
    manifest = json.loads((inp / "manifest.json").read_bytes())
    for name, key in [("ctx.bin", "contextSha256"), ("state.bin", "stateSha256")]:
        if hashlib.sha256((inp / name).read_bytes()).hexdigest() != manifest[key]:
            raise ValueError(f"input hash mismatch: {name}")
    cmd = ["native/vgc-core/target/release/vgc-proof"]
    if store.exists():
        if (store / "ctx.bin").read_bytes() != (inp / "ctx.bin").read_bytes():
            raise ValueError("context mismatch")
        cmd += ["resume", "--state", inp / "state.bin"]
    else:
        cmd += ["start", "--context", inp / "ctx.bin", "--state", inp / "state.bin",
                "--target-score", "0.02"]
    cmd += ["--store", store, "--budget-seconds", str(remaining),
            "--max-disk-mib", str(args.max_disk_mib), "--ram-mib", str(args.ram_mib),
            "--checkpoint-every-seconds", "60", "--report-every-seconds", "600"]
    if args.repeat > 1 or args.plan_list:
        cmd += ["--quick-status"]
    if args.upper_column is not None:
        cmd += ["--upper-column", str(args.upper_column)]
    if args.upper_plan is not None:
        cmd += ["--upper-plan", args.upper_plan]
    if args.path is not None:
        cmd += ["--path", args.path]
    if args.lower_plan is not None:
        cmd += ["--lower-plan", args.lower_plan]
    if args.refine_plan is not None:
        cmd += ["--refine-plan", str(args.refine_plan)]
    if args.upper_sweep is not None:
        cmd += ["--upper-sweep", args.upper_sweep]
    if args.lower_sweep is not None:
        cmd += ["--lower-sweep", args.lower_sweep]
    if args.short_lines:
        cmd += ["--short-lines"]
    if args.upper_mix:
        cmd += ["--upper-mix"]
    # A warning admits only a short single-core slice with a small cache.
    # Critical pressure stops even a light slice.
    light = args.ram_mib <= 96 and args.seconds <= 60
    reason = pressure(base, light)
    if reason:
        raise SystemExit(reason)
    initial = swap_bytes()
    peak = 0
    swap_stop = None
    start = time.monotonic()
    with tempfile.TemporaryFile(mode="w+") as log, subprocess.Popen(cmd, stdout=log) as child:
        try:
            while child.poll() is None:
                try:
                    child.wait(timeout=3)
                    break
                except subprocess.TimeoutExpired:
                    pass
                rss = subprocess.run(["ps", "-o", "rss=", "-p", str(child.pid)],
                                     text=True, capture_output=True).stdout.strip()
                if not rss and child.poll() is not None:
                    break
                peak = max(peak, int(rss) / 1024)
                swap_stop = watch.observe(time.monotonic(), swap_bytes())
                reason = pressure(base, light)
                if swap_stop and not reason:
                    reason = f"swap {swap_stop} ({watch.rates[-1]:.2f} MiB/s)"
                if peak > (256 if light else 2560):
                    reason = "resident memory"
                if reason:
                    print(f"Checkpoint requested: {reason}", flush=True)
                    break
        finally:
            if child.poll() is None:
                child.send_signal(signal.SIGTERM)
            child.wait()
        log.seek(0)
        output = log.read()
    print(output, end="")
    wall = time.monotonic() - start
    end = swap_bytes()
    swap_stop = swap_stop or watch.observe(time.monotonic(), end)
    print(f"swap_mib={max(0, end-initial)/MIB:.2f} swap_stop={swap_stop or 'none'}", flush=True)
    print(f"wall_s={wall:.3f} sampled_peak_mib={peak:.1f}", flush=True)
    if child.returncode != 0:
        raise SystemExit(child.returncode)
    final = output.splitlines()[-1]
    bounds = re.search(r"lower=(\d+) upper=(\d+) scale=(\d+)", final)
    if not bounds:
        raise ValueError("no final interval")
    lower, upper, scale = map(int, bounds.groups())
    if (upper - lower) * 5 < scale:
        print("Target width reached in model. Run independent verification.", flush=True)
        return "stop", wall
    if reason and not reason.startswith("swap "):
        return "stop", wall
    if swap_stop and final.startswith(("stop=signal ", "stop=budget ")):
        return "swap", wall
    return ("done" if final.startswith("stop=budget ") else "stop"), wall


if __name__ == "__main__":
    main()
