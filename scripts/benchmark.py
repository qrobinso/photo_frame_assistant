"""Compare warmed PFA renderers on macOS/Linux, optionally measure the 0.5 route."""
import argparse
from hashlib import sha256
from importlib.metadata import version
import json
import math
import os
from pathlib import Path
import platform
from statistics import median
import subprocess
import sys
from tempfile import TemporaryDirectory, TemporaryFile

ROOT = Path(__file__).resolve().parents[1]
LEGACY = [sys.executable, str(ROOT / "scripts/benchmark_legacy.py")]
CASES = [
    ("chart.png", "portrait", ("compressed", "epaper")),
    ("sample.jpg", "portrait", ("compressed", "epaper")),
    ("large.jpg", "landscape", ("compressed", "epaper")),
    ("lcd.png", "portrait", ("rgb565",)),
    ("sample.jpg", "portrait", ("rgb565",)),
]


def summarize(samples):
    ordered = sorted(samples)
    return {
        "p50_ms": median(ordered) / 1e6,
        "p95_ms": ordered[math.ceil(0.95 * len(ordered)) - 1] / 1e6,
        "p99_ms": ordered[math.ceil(0.99 * len(ordered)) - 1] / 1e6,
    }


def validate_pair(kind, python, rust, exact):
    size = 153600 if kind == "rgb565" else 960000
    for body in (python, rust):
        if len(body) != size:
            raise ValueError(f"Expected {size} bytes for {kind}, got {len(body)}")
        if kind != "rgb565":
            codes = {0, 1, 2, 3, 5, 6} if kind == "compressed" else {15, 0, 11, 6, 13, 2}
            if any(b >> 4 not in codes or b & 15 not in codes for b in set(body)):
                raise ValueError(f"Invalid {kind} ink code")
    if exact and python != rust:
        raise ValueError(f"{kind} chart failed byte parity")
    return python == rust


def measure(command, args):
    # One fresh worker per engine and case. wait4 isolates peak RSS per worker.
    command = [*command, str(args.warmups + args.runs)]
    with TemporaryFile() as log:
        pid = os.posix_spawn(command[0], command, os.environ,
                             file_actions=[(os.POSIX_SPAWN_DUP2, log.fileno(), 1)])
        _, status, usage = os.wait4(pid, 0)
        if status:
            raise subprocess.CalledProcessError(os.waitstatus_to_exitcode(status), command)
        log.seek(0)
        rows = [list(map(int, line.split())) for line in log]
    if len(rows) != args.runs + args.warmups:
        raise ValueError("Incomplete timing data")
    samples = [row[0] for row in rows[args.warmups:]]
    result = {
        **summarize(samples),
        "samples_ns": samples,
        "peak_mib": usage.ru_maxrss / (1024 ** 2 if sys.platform == "darwin" else 1024),
        "worker_cpu_s": usage.ru_utime + usage.ru_stime,
    }
    if len(rows[0]) == 3:
        before = rows[args.warmups - 1][2] if args.warmups else 0
        result["playlist_updates_per_request"] = sum(r[1] for r in rows[args.warmups:]) / args.runs
        result["net_temp_jpegs"] = rows[-1][2] - before
    return result


def compare(folder, binary, args):
    results = []
    print("Input        Format      Python p50/p95 ms    Rust p50/p95 ms   Python/Rust   Peak MiB Py/Rs")
    for filename, orientation, formats in CASES:
        source = folder / filename
        for kind in formats:
            row = {"source": filename, "orientation": orientation, "format": kind,
                   "input_sha256": sha256(source.read_bytes()).hexdigest()}
            bodies = {}
            workers = [("python", LEGACY), ("rust", [str(binary)])]
            if len(results) % 2:
                workers.reverse()
            for name, worker in workers:
                target = folder / f"{name}.bin"
                row[name] = measure([*worker, str(source), str(target), kind, orientation], args)
                bodies[name] = target.read_bytes()
                row[name]["body_sha256"] = sha256(bodies[name]).hexdigest()
                target.unlink()
            row["equal_bytes"] = validate_pair(kind, **bodies, exact=filename.endswith(".png"))
            py, rs = row["python"], row["rust"]
            row["median_ratio"] = py["p50_ms"] / rs["p50_ms"]
            results.append(row)
            print(f"{filename:12} {kind:10} {py['p50_ms']:8.2f}/{py['p95_ms']:7.2f}    "
                  f"{rs['p50_ms']:8.2f}/{rs['p95_ms']:7.2f}       {row['median_ratio']:5.2f}x"
                  f"      {py['peak_mib']:6.1f}/{rs['peak_mib']:5.1f}", flush=True)
    return results


def baseline(folder, args):
    rows = []
    print("0.5 Flask     p50/p95 ms          playlist updates/GET    net temp JPEGs")
    for count in (1, 100, 1000, 10000):
        row = measure([*LEGACY, "server", str(folder / "chart.png"), str(count)], args)
        rows.append({"entries": count, **row})
        print(f"{count:6}   {row['p50_ms']:8.2f}/{row['p95_ms']:7.2f}"
              f"{row['playlist_updates_per_request']:22.1f}{row['net_temp_jpegs']:18}", flush=True)
    return rows


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--runs", type=int, default=20)
    parser.add_argument("--warmups", type=int, default=2)
    parser.add_argument("--server", action="store_true", help="include the Python handler baseline")
    parser.add_argument("--output", type=Path, help="new JSON file for raw timings and hashes")
    args = parser.parse_args()
    if args.runs < 1 or args.warmups < 0:
        parser.error("runs must be positive and warmups nonnegative")
    if args.output and args.output.exists():
        parser.error("output already exists")
    if sys.platform not in ("linux", "darwin"):
        parser.error("requires Linux or macOS for per-worker memory reporting")
    subprocess.run(["cargo", "build", "--locked", "--release", *(["--all-features"] if os.getenv("PFA_FULL_BUILD") else []), "--example", "render_bench"],
                   cwd=ROOT, check=True)
    binary = ROOT / os.environ.get("CARGO_TARGET_DIR", "target") / "release/examples/render_bench"
    report = {
        "platform": platform.platform(), "python": platform.python_version(),
        "rustc": subprocess.check_output(["rustc", "--version"], text=True).strip(),
        "pillow": version("pillow"), "numpy": version("numpy"),
        "legacy_converter_sha256": sha256((ROOT / "core/image_conversion.py").read_bytes()).hexdigest(),
        "rust_worker_sha256": sha256(binary.read_bytes()).hexdigest(),
        "runs": args.runs, "warmups": args.warmups,
    }
    with TemporaryDirectory() as temp:
        folder = Path(temp).resolve()
        subprocess.run([*LEGACY, "fixtures", temp], check=True)
        report["render"] = compare(folder, binary, args)
        if args.server:
            report["flask"] = baseline(folder, args)
    if args.output:
        with args.output.open("x") as output:
            json.dump(report, output, indent=2)
            output.write("\n")


if __name__ == "__main__":
    main()
