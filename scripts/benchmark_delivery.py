"""Measure complete HTTP frame transfers over loopback on disposable 0.5 fixtures."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import sqlite3
import subprocess
from tempfile import TemporaryDirectory
from threading import Thread
from time import perf_counter_ns
from urllib.parse import urlsplit

from werkzeug.serving import make_server, WSGIRequestHandler

from benchmark import ROOT, summarize
from benchmark_legacy import fixture_app, ink_chart


class QuietHandler(WSGIRequestHandler):
    def log_request(self, *args, **kwargs):
        pass


@contextmanager
def legacy(app):
    with make_server("127.0.0.1", 0, app, request_handler=QuietHandler) as server:
        worker = Thread(target=server.serve_forever)
        worker.start()
        try:
            yield server.server_port
        finally:
            server.shutdown()
            worker.join()


@contextmanager
def rust(binary, folder, trial):
    with subprocess.Popen([binary, "serve", "--db", trial, "--uploads", folder, "--port", "0"],
                          stdout=subprocess.PIPE, text=True) as server:
        try:
            url = urlsplit(server.stdout.readline().strip())
            if url.hostname != "127.0.0.1" or not url.port:
                raise RuntimeError("Trial server failed to bind")
            yield url.port
        finally:
            server.terminate()


def fetch(port, device):
    with closing(HTTPConnection("127.0.0.1", port, timeout=12)) as client:
        start = perf_counter_ns()
        client.request("GET", f"/api/next_photo?device_id={device}&type=epaper",
                       headers={"Connection": "close"})
        response = client.getresponse()
        headers = perf_counter_ns() - start
        body = response.read()
        total = perf_counter_ns() - start
        if (response.status != 200 or not (response.getheader("X-Photo-ID") or "").startswith(("1", "r2-"))
                or response.getheader("Content-Length") != "960000" or len(body) != 960000):
            raise RuntimeError(f"Bad device response {response.status}")
        return headers, total, response.getheader("X-PFA-Cache")


def stats(samples):
    return {"headers": summarize([s[0] for s in samples]),
            "full": summarize([s[1] for s in samples]),
            "samples_ns": [s[:2] for s in samples]}


def compare(folder, binary, entries, runs, clients):
    devices = [f"frame{i}" for i in range(clients)]
    ink_chart(1200, 1600).save(folder / "chart.png")
    app = fixture_app(folder, entries, devices)
    trial = folder / "trial.db"
    subprocess.run([binary, "prepare", "--snapshot", folder / "baseline.db",
                    "--output", trial], check=True)
    # Guard against accidentally reintroducing any playlist rewrite.
    with closing(sqlite3.connect(trial, isolation_level=None)) as db:
        db.execute("""CREATE TRIGGER forbid_reorder BEFORE UPDATE ON playlist_entry
                      BEGIN SELECT RAISE(ABORT,'unexpected playlist update'); END""")
        with rust(binary, folder, trial) as port, ThreadPoolExecutor(clients) as pool:
            def batch():
                return list(pool.map(lambda device: fetch(port, device), devices))

            first = batch()
            if sum(s[2] == "miss" for s in first) != 1:
                raise RuntimeError("Expected one cold render for a shared recipe")
            warm = []
            for _ in range(runs):
                # Simulate a new wake on every frame outside the measured interval.
                db.execute("UPDATE pfa_playback SET offered_ms=0")
                warm.extend(batch())
            if any(s[2] != "hit" for s in warm) or list(folder.glob("temp_*.jpg")):
                raise RuntimeError("Unexpected cold render or temporary JPEG")
            offers = db.execute("SELECT count(*) FROM event_log").fetchone()[0]
            if offers != clients * (runs + 1):
                raise RuntimeError(f"Expected new offers on every wake, got {offers}")
    result = {"entries": entries, "clients": clients, "rust_first": stats(first),
              "rust_warm": stats(warm)}
    if clients == 1:
        with legacy(app) as port:
            result["python_first"] = stats([fetch(port, devices[0])])
            result["python_warm"] = stats([fetch(port, devices[0]) for _ in range(runs)])
    for name in ("python_first", "python_warm", "rust_first", "rust_warm"):
        if name in result:
            data = result[name]
            print(f"{entries:5} {name:13} n={len(data['samples_ns']):4}  "
                  f"headers p95 {data['headers']['p95_ms']:7.2f} ms  "
                  f"full p50/p95 {data['full']['p50_ms']:7.2f}/{data['full']['p95_ms']:7.2f} ms",
                  flush=True)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--runs", type=int, default=20)
    parser.add_argument("--four-frames", action="store_true",
                        help="Rust-only concurrent batches on 10,000 entries")
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    if args.runs < 1 or (args.output and args.output.exists()):
        parser.error("choose a positive run count and a new output path")
    subprocess.run(["cargo", "build", "--locked", "--release", *(["--all-features"] if os.getenv("PFA_FULL_BUILD") else []), "--bin", "pfa"], cwd=ROOT, check=True)
    binary = ROOT / os.environ.get("CARGO_TARGET_DIR", "target") / "release/pfa"
    results = []
    for size in ([10000] if args.four_frames else [1, 100, 1000, 10000]):
        with TemporaryDirectory() as temp:
            results.append(compare(Path(temp).resolve(), binary, size, args.runs,
                                   4 if args.four_frames else 1))
    if args.output:
        with args.output.open("x") as output:
            json.dump(results, output, indent=2)


if __name__ == "__main__":
    main()
