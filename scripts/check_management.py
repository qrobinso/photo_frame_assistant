"""Run the Rust management UI on an isolated 0.5 fixture and parse its inline scripts."""
from pathlib import Path
from tempfile import TemporaryDirectory
from urllib.request import urlopen, Request
from subprocess import run
import re
import json

from benchmark_legacy import fixture_app, ink_chart, ROOT
from benchmark_delivery import rust


def check():
    binary = ROOT / "target/release/pfa"
    with TemporaryDirectory() as folder:
        path = Path(folder).resolve()
        fixture_app(path, 2, ["fixture"])
        ink_chart(1200, 1600).save(path / "chart.png")
        db = path / "trial.db"
        run([binary, "prepare", "--snapshot", path / "baseline.db",
             "--output", db], check=True)
        with rust(binary, path, db) as port:
            base = f"http://127.0.0.1:{port}"
            def read(route, data=None):
                req = Request(base + route, method="GET" if data is None else "POST",
                              data=None if data is None else json.dumps(data).encode(),
                              headers={"Content-Type": "application/json"})
                with urlopen(req, timeout=10) as response:
                    return response.read()

            assert len(read("/api/next_photo?device_id=fixture&type=epaper")) == 960000
            read("/api/server/settings", {"timezone": "America/New_York"})
            assert json.loads(read("/api/settings?device_id=fixture"))["timezone"] == "America/New_York"
            pages = ["/manage_frames", "/frame/fixture", "/frames/fixture/playlist",
                     "/frames/fixture/settings", "/upload", "/playlists", "/playlists/1/edit",
                     "/info", "/integrations", "/plugins"]
            for route in pages:
                html = read(route).decode()
                assert "<html" in html.lower(), route
                for retired in ("peek_next", "install-playwright", 'id="colorMap"',
                                'id="networkLocationForm"', 'id="playwrightRow"', "video/*"):
                    assert retired not in html, (route, retired)
                for i, script in enumerate(re.findall(r"<script\b[^>]*>(.*?)</script>", html,
                                                       re.DOTALL | re.IGNORECASE)):
                    if script.strip():
                        result = run(["node", "--check"], input=script, text=True, capture_output=True)
                        assert result.returncode == 0, (route, i, result.stderr[:600])
                print(route, "OK")


if __name__ == "__main__":
    check()
