"""Isolated 0.5 timing workers and fixture builder used by benchmark.py."""
import io
import os
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
from time import perf_counter_ns

from PIL import Image, ImageOps

from check_render_parity import (
    ROOT, img_to_array, img_to_epaper_4bit, img_to_rgb565, ink_chart, lcd_ramp,
)


def fixtures(folder):
    ink_chart(1200, 1600).save(folder / "chart.png")
    lcd_ramp().save(folder / "lcd.png")
    jpeg = ROOT / "static/images/overlay_default_image.jpg"
    (folder / "sample.jpg").write_bytes(jpeg.read_bytes())
    with Image.open(jpeg) as image:
        wide = image.transpose(Image.Transpose.ROTATE_90)
        ImageOps.fit(wide, (4000, 3000), method=Image.Resampling.LANCZOS).save(
            folder / "large.jpg", quality=92
        )


def render(source, output, kind, orientation, iterations):
    data = Path(source).read_bytes()
    encode = {"compressed": img_to_array, "epaper": img_to_epaper_4bit, "rgb565": img_to_rgb565}[kind]
    args = () if kind == "rgb565" else (orientation,)
    for i in range(iterations):
        start = perf_counter_ns()
        with Image.open(io.BytesIO(data)) as image:
            body = encode(image, *args)
        print(perf_counter_ns() - start)
        if i + 1 == iterations:
            Path(output).write_bytes(body)
        del body


def fixture_app(folder, entries, devices):
    # Register just the production device blueprint. No app startup, broker or mDNS.
    os.environ["CONFIG_PATH"] = str(folder)
    from flask import Flask
    from model import Photo, PhotoFrame, Playlist, PlaylistEntry, db
    from routes.frame_client import frame_client_bp

    app = Flask(__name__)
    app.config.update(
        TESTING=True, UPLOAD_FOLDER=str(folder),
        SQLALCHEMY_DATABASE_URI=f"sqlite:///{folder / 'baseline.db'}",
    )
    db.init_app(app)
    app.register_blueprint(frame_client_bp)
    with app.app_context():
        db.create_all()
        db.session.add(Playlist(id=1, name="baseline"))
        db.session.add(Photo(id=1, filename="chart.png"))
        db.session.add_all(PhotoFrame(id=device, playlist_id=1, shuffle_enabled=False)
                           for device in devices)
        db.session.add_all(PlaylistEntry(playlist_id=1, photo_id=1, order=i) for i in range(entries))
        db.session.commit()

    return app


def server(folder, entries, iterations):
    from model import db
    from sqlalchemy import event

    app = fixture_app(folder, entries, ["bench"])
    updates = 0
    with app.app_context():
        @event.listens_for(db.engine, "before_cursor_execute")
        def count_updates(conn, cursor, statement, params, context, many):
            nonlocal updates
            if statement.upper().startswith("UPDATE PLAYLIST_ENTRY SET"):
                updates += len(params) if many else 1

    client = app.test_client()
    for _ in range(iterations):
        updates = 0
        start = perf_counter_ns()
        with client.get("/api/next_photo?device_id=bench&type=epaper") as response:
            body = response.get_data()
            elapsed = perf_counter_ns() - start
            if (response.status_code != 200 or response.headers.get("X-Photo-ID") != "1"
                    or len(body) != 960000):
                raise RuntimeError(f"Invalid baseline response {response.status_code}")
        print(elapsed, updates, len(list(folder.glob("temp_*.jpg"))))
        del body, response


if __name__ == "__main__":
    if sys.argv[1] == "fixtures":
        fixtures(Path(sys.argv[2]))
    elif sys.argv[1] == "server":
        with TemporaryDirectory() as temp:
            folder = Path(temp).resolve()
            (folder / "chart.png").write_bytes(Path(sys.argv[2]).read_bytes())
            server(folder, int(sys.argv[3]), int(sys.argv[4]))
    else:
        render(*sys.argv[1:5], int(sys.argv[5]))
