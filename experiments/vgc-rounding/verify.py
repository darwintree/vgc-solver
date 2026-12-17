"""Replay one proof with a separately compiled interval version of the pinned engine."""
import argparse
from hashlib import sha256
import os
from pathlib import Path
import shutil
import subprocess

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
SRC = ROOT / "native/vgc-core/src"
WORK = ROOT / ".pruning-cache/rounding-audit"
RULES = "1bf704cf1f30851c632ae68dee9635018c341ddac179a698baf79abd13ece886"
INPUT = {
    "ctx.bin": "53fcd715eee3d569adc059fa03eabe4c0e714c5478f3351e1546f6b211ef0f42",
    "state.bin": "8483390db724e0ab6aad238a487ff0d56b0d86dc3818b1bc2bf37ecec22c612b",
}


def run(*args, cwd=WORK):
    subprocess.run(args, cwd=cwd, check=True)


def generate():
    files = [Path(f"{n}.rs") for n in ("context", "state", "abi")]
    for module in ("engine", "state"):
        files.extend(f.relative_to(SRC) for f in (SRC / module).rglob("*.rs")
                     if f.name != "tests.rs")
    sources = {name: (SRC / name).read_bytes() for name in sorted(files)}
    digest = sha256()
    for name, data in sources.items():
        digest.update(str(name).encode() + b"\0" + sha256(data).digest())
    if digest.hexdigest() != RULES:
        raise ValueError("native sources changed, review primitive laws and interval instrumentation")
    # Patch only the independent copy. The production engine keeps its own
    # original rule fingerprint and reconstructs the complete stored prefix.
    for name, data in sources.items():
        dest = WORK / "src" / name
        dest.parent.mkdir(exist_ok=True, parents=True)
        dest.write_bytes(data)
    run("patch", "-s", "-p1", "-i", HERE / "probability.patch", cwd=WORK / "src")
    for name in ("Cargo.toml", "Cargo.lock"):
        shutil.copyfile(HERE / f"{name}.in", WORK / name)
    for name in ("lib.rs", "main.rs", "probability.rs"):
        shutil.copyfile(HERE / name, WORK / "src" / name)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()
    directory = args.directory.resolve()
    if os.getpriority(os.PRIO_PROCESS, 0) < 10:
        os.nice(15)
    for filename, digest in INPUT.items():
        if sha256((directory / "input" / filename).read_bytes()).hexdigest() != digest:
            raise ValueError(f"incompatible witness {filename}")
    generate()
    run("cargo", "build", "--release", "--offline", "--locked", "-j1")
    run(WORK / "target/release/vgc-rounding", directory)


if __name__ == "__main__":
    main()
