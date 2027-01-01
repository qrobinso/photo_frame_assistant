# Photo Frame Assistant

A Rust server that manages photo frames: uploads, playlists, plugin-generated images and delivery to e-paper, LCD and browser frames. One binary (`pfa`), SQLite, server-rendered pages. The 0.5 Python server was removed after `1dc46ea`.

## Layout

```
src/main.rs         CLI: render, init, prepare, serve, doctor, export-recovery
src/render/         Pure image work: decode, crop, faces, tone, dither, panel packing, tokens
src/store/          SQLite: schema.sql, playback.rs (selection, cursors), migration.rs (0.5 import, recovery)
src/server/         mod.rs (device routes, render worker, pre-render), devices.rs (wake protocol),
                    profiles.rs (per-frame render settings), cache.rs and disk.rs
src/server/web/     Management pages and API: frames, albums (playlists), library (photos), host (plugins),
                    schedule (cron), system (settings, logs), pages (templates)
src/plugins/        Built-in plugins: catalog.json, http.rs, layout.rs, photos.rs, boards.rs, weather.rs
src/lan/            mDNS discovery and the Home Assistant MQTT bridge
templates/          Jinja views, compiled in with include_str!
static/             Fonts (compiled in) and images
docker/             Dockerfile.rust and compose files
```

`config/`, `uploads/`, `logs/` and `app.db` are local data, not source. Never commit or delete them.

## Commands

```sh
cargo fmt --all -- --check
cargo clippy --locked --release --all-features --all-targets -- -D warnings
cargo test --locked --release --all-features
```

Run both with and without `--all-features`. It adds HEIC and AVIF (`libheif-rs`, needs libheif) and face detection (`tract-onnx`). See `docs/pfa-2-development.md` for the local toolchain.

## Rules that are easy to break

- **Frame protocol:** E-paper bodies are exactly 960,000 bytes with a `Content-Length`. Firmware compares `X-Photo-ID` as a string and skips the repaint when it is unchanged. It stores at most 31 characters. `tests/render_cli.rs` pins output bytes to 0.5.
- **Renderer changes:** bump `RENDERER_VERSION` in `src/render/mod.rs` when pixels change, or the disk cache serves old images.
- **Playback:** only explicit playlist edits may write `playlist_entry`. A device request moves only that frame's cursor, and only after a complete render.
- **Database:** tables added since 0.5 are prefixed `pfa_`. Most are created in `STATE` in `src/store/playback.rs`. Keep them additive.
- **Secrets:** plugin credentials are Fernet-encrypted and shown as `__set__`. Never log configuration, request URLs or provider responses.
- **Licensing:** Tesserae is AGPL. Borrow ideas only, never code.

## Adding a plugin

1. Write `fn name(run: &Run) -> Result<Snapshot, String>` in `src/plugins/`. Use `run.http` for requests and `run.now` for time. Return typed content, not pixels, so both orientations share one fetch.
2. Register it in `PLUGINS` in `src/plugins/mod.rs`, and increase the array size.
3. Add its entry to `catalog.json`: name, description, `default_cron` and `config_schema`. Mark credentials `"secret": true`.
4. Add offline tests in `src/plugins/tests.rs` with a fake transport, including a failure case. Update the plugin counts in `tests/`.

Due plugins wait until just before a sleeping frame wakes. See `asleep` in `src/server/web/host.rs`.
