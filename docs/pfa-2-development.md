# PFA 2.0 development

The Rust binary now supports offline rendering and a loopback-only device trial. Keep using the existing server for frames. See the [approved removals](superpowers/specs/2027-01-01-pfa-2-0-design.md#approved-removals) and [migration map](superpowers/specs/2027-01-01-pfa-2-0-route-map.md) for the release scope.

From the repository root, use stable Rust with Cargo. For the optional project-local toolchain in this checkout, set the following variables in the current shell first.

```sh
export CARGO_HOME="$PWD/.pfa-tools/cargo"
export RUSTUP_HOME="$PWD/.pfa-tools/rustup"
export PATH="$CARGO_HOME/bin:$PATH"
```

## Build and inspect a backup

```sh
cargo build --release --locked
target/release/pfa doctor --db /path/to/backup/app.db --config /path/to/backup/config
```

Use a consistent SQLite backup. The command counts video records by media type or MP4/MOV suffix, memberships, video-only playlists and affected frames. It checks only the presence of the retired network locations file. Omit `--config` to skip that check. A successful run means the inventory completed. Full migration checks, media inspection and schema upgrades are still pending.

## Run the isolated HTTP trial

Use a consistent 0.5 SQLite snapshot and a matching private copy of its uploads. The server uses numeric image IDs, UTC and nominal inks. It listens only on 127.0.0.1. Do not proxy it to the LAN or expose it to the internet. Trial endpoints accept writes without authentication.

```sh
target/release/pfa prepare --snapshot /path/to/backup/app.db --output target/trial.db
target/release/pfa serve --db target/trial.db --uploads /path/to/backup/uploads --port 5050
```

In another terminal, replace 001 with an existing ordered frame ID from the snapshot.

```sh
curl -fsS http://127.0.0.1:5050/health/ready
curl -fsS 'http://127.0.0.1:5050/api/settings?device_id=001'
curl -fsS -D - 'http://127.0.0.1:5050/api/next_photo?device_id=001&type=epaper' -o target/trial.bin
```

Preparation copies committed data with SQLite backup, validates the playback queries, and creates the trial marker, ordered index and cursor table. The destination must be new. It may contain private settings and encrypted secrets. Reuse the trial database on restart to keep cursors. Stop with Ctrl-C. The trial reads media as flat filenames and rejects symbolic links. Keep media read-only and run a single server per trial database.

- Registration, settings, next photo and diagnostics support simulated wake sequences. There is also a deprecated JPEG current-photo route, server time, liveness and readiness. Frame discovery, management, MQTT and scheduling are pending.
- Playback commits one offer per frame after a complete render. Requests within 15 seconds reuse the entry, including across restart. The requested format still selects the encoder. A failed render leaves the cursor untouched. Legacy video records are excluded. Empty and unknown frames receive a generic placeholder with ID 0.
- The single worker has a bounded 32-job queue and a 16 MiB memory cache shared across frames. Cache entries use file metadata and output format. Check `X-PFA-Cache` for hits and misses. A slow render can delay other frames. Persistent content-addressed caching, lookahead and per-frame parallelism remain pending.
- This trial requires ordered playlists. Shuffle returns 501. It uses existing orientation variants when listed, with no automatic regeneration. Device output does not yet apply per-frame photo adjustments, custom profiles or revision tokens. A missing or corrupt selected file returns 503 until repaired. The trial is separate from the production migration and has no rollback automation.

See the [color accuracy plan](pfa-2-color-accuracy.md) for measured profiles and physical release gates.

## Render to new files

```sh
target/release/pfa render input.png --type compressed --output v2.bin --preview v2.png
target/release/pfa render input.png --type epaper --orientation landscape --output v3.bin --preview v3.png
target/release/pfa render input.png --type rgb565 --size 320x240 --fit --output lcd.bin
target/release/pfa render input.png --type jpeg --size 800x600 --output proof.jpg
```

Use JPEG, PNG or a GIF first frame up to 50 MiB, 51 megapixels and 16,384 pixels per side. The tool defaults to center fill. Fit adds black borders. Both e-paper types produce 960,000 bytes. Their optional preview decodes the actual payload. The printed token is a diagnostic for refresh counter zero. Running the CLI never contacts a frame.

E-paper defaults to nominal inks and Floyd–Steinberg diffusion. Use `--nearest` to disable diffusion. An optional `--palette` takes a preset name (`spectra6`, `spectra6_legacy`, `boeber`, `aitjcize`) or a quoted comma-separated list of six distinct `#RRGGBB` measurements in black, white, yellow, red, blue, green order and enables Lab tone mapping. The driver codes stay fixed. HEIF/AVIF decoding, embedded color profiles, face-aware cropping, remaining adjustments and physical panel trials are pending.

## Verify locally

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --release
cargo build --locked --release
python scripts/check_render_parity.py
```

The last command requires Pillow and NumPy in the selected Python environment. It compares native-size six-ink charts in both orientations and one RGB565 ramp with the 0.5 converters. It checks packing and rotation. Photographic dithering and JPEG output can differ from 0.5.

## Measure rendering and server performance

See the [benchmark procedure and local results](pfa-2-benchmarks.md). The benchmark compares the 0.5 Python converters with the release build of the Rust library. Its optional Flask baseline uses an isolated SQLite database and requires the existing Python application dependencies.
