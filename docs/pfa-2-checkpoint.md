# PFA 2.0 development checkpoint · 1 January 2027

Paused by request on the local branch `pfa-2-rust`. This is a development build. Production, the ESP32 sketches and the 0.5 service are unchanged. The UX redesign remains deferred. Keep trial databases, configuration and uploads separate from 0.5. The earlier development guide describes an older milestone.

## Local evidence

- All ten native plugin generators have offline fixtures. Plugin lifecycle, masking, HEIF decoding, per-frame color management, resend, shuffle, shared playback, LAN command handling, corrupt cache rejection and restart reuse have targeted checks.
- The last migration run passed 13 tests covering the device server, doctor and recovery. The earlier full run had a doctor regression that was fixed afterward. The final reserved-filename guard was added after the scoped run. Rerun the entire suite on the combined checkpoint.
- Five synthetic frame bodies matched 0.5 byte for byte. Ten management pages loaded from a synthetic 0.5 fixture and passed inline JavaScript syntax checks. Browser interactions still need coverage.
- The offline qualification example passed CIEDE2000 reference pairs and chart round trips for both drivers. No physical color improvement has been established.
- On the M5 Max, a 10,000-entry playlist repeating a single chart had warm loopback full-response p95 of 189.91 ms for 0.5 and 0.83 ms for Rust across 20 requests each. Four Rust frames reached 1.37 ms p95 across 1,000 warm responses. These samples precede the last integration edits. The 12 MP V3 renderer median was 86.68 ms in Python and 68.05 ms in Rust. The smaller JPEG V3 and LCD cases were slower in Rust. Local raw runs are in `target/http2.json`, `target/quad2.json` and `target/render3.json`.

## Changes after the checkpoint

- Playback skips a photo after three failed renders of the same file, retries it daily or as soon as the file changes, and keeps the current picture when nothing is readable.
- E-paper requests (`compressed`, `epaper`, `epd`) receive content tokens by default. Every frame repaints once after the upgrade. Set `tokens` to `false` through the render settings API for a client that needs numeric IDs.
- Snap to hour now reaches the boards. In 0.5 the device endpoint never applied it. Uploads up to 50 MiB and 51 megapixels are accepted.
- The frame settings page offers measured ink presets, dithering, tone and edge options, and previews what the panel will show. Standard colors remain the default until a preset is chosen per frame. The presets are third-party measurements, not measurements of these panels.
- The Immich plugin is removed, leaving nine. An Immich instance imported from 0.5 keeps its last photo, never runs, and can be deleted on the Plugins page.
- Saving a custom playlist is one request and all or nothing. Surviving entries keep their IDs, so frames keep their place. Moving a photo to the top queues it next.
- A due plugin waits until about 90 seconds before the first sleeping frame that shows it is expected, allowing for that board's measured clock error. It keeps its plain schedule when it is on no playlist, a virtual frame shows it, a frame is overdue, or a board has not yet completed a timed wake. No run waits more than 12 hours. The last run on the Plugins page is therefore older than the schedule suggests.
- Face results are remembered by the detector's thumbnail instead of every decoded pixel.
- The 0.5 Python server, its tests, Docker files and docs are removed. Restore them from `1dc46ea`. Output hashes from 0.5 are kept in `tests/render_cli.rs`.

## Resume here

1. Review the migration and LAN fixes, then run formatting, Clippy and the full release suite with all features. The local Rust environment is described in [the development guide](pfa-2-development.md). On this Mac without pkg-config, set `SYSTEM_DEPS_LIBHEIF_NO_PKG_CONFIG=1`, `SYSTEM_DEPS_LIBHEIF_LIB=heif` and `SYSTEM_DEPS_LIBHEIF_SEARCH_NATIVE=/opt/homebrew/opt/libheif/lib`.
2. Exercise the remaining route contracts. Test upload, edit, deletion and collection after the grace period, including failed writes. Check virtual timers, stale job recovery, token retries and long-running resource use.
3. Update CI, runtime docs and benchmark reports. Use `prepare --uploads` for complete baseline checksums and `--config` with the separately backed-up matching key. Rehearse recovery on a disposable copy. Keep `--online` off during local rehearsal.
4. Build the new Rust container for Linux AMD64 and ARM64, verify broker and discovery behavior, run the Pi benchmarks and soak test, and qualify both unchanged boards using the [physical color plan](pfa-2-color-accuracy.md). Docker was unavailable locally. No live provider credentials, broker or physical panels were used.

```sh
cargo fmt --all -- --check
cargo clippy --locked --release --all-features --all-targets -- -D warnings
cargo test --locked --release --all-features --all-targets
cargo build --locked --release --all-features
```
