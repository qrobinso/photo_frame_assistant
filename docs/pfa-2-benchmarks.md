# PFA 0.5 and 2.0 benchmarks

**Historical record.** These comparisons need the 0.5 Python server, which was removed after commit `1dc46ea`. Check out that commit to repeat them.

## Reproduce the run

Use a quiet machine with stable power and run the two versions on the same host. From the repository root, activate the Python environment and [Rust toolchain](pfa-2-development.md). The renderer benchmark needs Python 3.11 or later, Pillow, NumPy and stable Rust on Linux or macOS. Add the 0.5 server dependencies for the optional Flask baseline.

```sh
python scripts/benchmark.py --runs 50 --warmups 3 --server --output results.json
```

Omit `--server` for the converter comparison alone. Use a fresh output path. The JSON contains per-iteration timings, environment versions, input and output hashes, process resource use and the Flask counters. The command builds a locked release example. It uses no personal photos, live configuration or production database. CI runs a single iteration to check the benchmark and its outputs. Performance thresholds require controlled hardware.

## What the numbers mean

Each engine runs in its own process for each case. The runner alternates which engine runs first across cases. The worker reads the input bytes once and fully decodes and renders them on every iteration. The timed interval includes decode, any resize, center fill, rotation, quantization and packing. It includes the Rust artifact digest. Process launch, imports, fixture generation, reading the input file, writing the final frame and checking results are outside that interval. No rendered result is cached.

- **p50** is the median wall time. **p95** and **p99** use nearest rank. With 50 runs p99 is the maximum and is only a rough tail estimate.
- **Peak MiB** is the worker's peak resident memory, including its runtime and imports, from `wait4`. **Worker CPU seconds** cover the entire process including startup, warmups and output. These process totals and per-render latency have different boundaries.
- **Median ratio** divides Python time by Rust time. Above 1 means Rust finished sooner.
- **Correctness** requires byte equality for the native 1200 × 1600 six-ink PNG and 320 × 240 RGB565 ramp. All final e-paper bodies must be 960,000 bytes with valid ink codes. LCD bodies must be 153,600 bytes. JPEG inputs can yield different pixels because the decoders, resizing and error diffusion differ. The benchmark cannot establish equivalent visual quality.
- **Inputs** include the bundled JPEG at 1344 × 1632 in portrait and a rotated, resized 4000 × 3000 landscape JPEG made from that sample. The latter measures a 12 MP workload on one synthetic enlargement. It does not represent a varied camera library.
- **Flask baseline** times the 0.5 device blueprint through the Flask test client, ending when the complete packed body is available. It includes ORM work, event logging, temporary JPEG creation, conversion and response construction. Each size gets a fresh file-backed SQLite database, one ordered frame and repeated entries referencing the same chart. The SQL hook counts update parameter sets, including batches. Temporary JPEG counts are net growth after warmups. There is no network listener, Wi-Fi transfer or panel refresh.

## Initial local results at `47a8851`

On 1 January 2027, the Python converter from `90262e3` and Rust renderer at `47a8851` ran on the same Apple M5 Max, macOS 27.3 arm64. The run used Python 3.11.15, Pillow 12.3.0, NumPy 2.4.6 and Rust 1.101.0. Each case had three warmups and 50 measured iterations. The two native e-paper charts and LCD ramp matched byte for byte. All JPEG-input cases produced different bytes between engines.

### Decode to frame body

Times are milliseconds. Memory pairs show Python followed by Rust.

| Input | Output | Python p50 | Rust p50 | Python p95 | Rust p95 | Python / Rust median | Peak MiB |
|---|---|---:|---:|---:|---:|---:|---:|
| Native chart | Waveshare V2 | 78.01 | 34.55 | 81.63 | 36.38 | 2.26× | 60.3 / 9.0 |
| Native chart | Seeed V3 | 24.40 | 34.03 | 24.66 | 35.10 | 0.72× | 57.1 / 9.0 |
| Bundled JPEG | Waveshare V2 | 100.09 | 57.88 | 101.40 | 60.40 | 1.73× | 66.8 / 51.8 |
| Bundled JPEG | Seeed V3 | 45.72 | 57.98 | 46.49 | 58.55 | 0.79× | 71.0 / 51.8 |
| 12 MP JPEG | Waveshare V2 | 140.04 | 127.21 | 141.45 | 132.48 | 1.10× | 159.8 / 158.8 |
| 12 MP JPEG | Seeed V3 | 84.85 | 127.48 | 87.71 | 130.82 | 0.67× | 164.7 / 158.8 |
| Native ramp | RGB565 | 0.51 | 0.64 | 0.56 | 0.68 | 0.79× | 33.1 / 3.0 |
| Bundled JPEG | RGB565 | 8.02 | 12.07 | 8.29 | 12.38 | 0.66× | 43.7 / 19.2 |

Rust reduced median time on every V2 input. The Python V2 converter packs nibbles in a Python loop, while its V3 counterpart uses NumPy. Rust shares a quantizer and packing loop across panels, so both have similar timings. Python won every V3 and LCD case here. Profile large image resizing, decoding and diffusion separately before changing algorithms. Retest image quality alongside speed.

### PFA 0.5 device handler

The test calls `GET /api/next_photo?device_id=bench&type=epaper` on the native chart. The delivery path performs a temporary JPEG conversion. These figures describe the full Python handler only.

| Playlist entries | p50 ms | p95 ms | Playlist rows updated per request | Extra JPEGs after 50 requests |
|---:|---:|---:|---:|---:|
| 1 | 38.59 | 39.67 | 0 | 50 |
| 100 | 39.74 | 42.30 | 100 | 50 |
| 1,000 | 48.86 | 57.06 | 1,000 | 50 |
| 10,000 | 175.45 | 182.22 | 10,000 | 50 |

Every request on a multi-entry playlist rewrote the order of every entry. Each measured request left one temporary JPEG in the isolated folder. Later cleanup can reclaim these files. The benchmark deletes its own temporary directories on exit.

## Renderer version 2

The same Apple M5 Max ran 50 timed iterations after three warmups. The new path performs a cropped Lanczos3 resize directly from the input buffer. It skips diffusion for exact nominal inks with zero incoming error. Other nominal colors use RGB cube classification with a six-color search for missing corners and ties. Measured profiles always use the full palette search. The resampler can change pixel values, so the [color assessment](pfa-2-color-accuracy.md) remains essential.

| Input | Format | Python median ms | Previous Rust median ms | Updated Rust median ms | Updated Rust p95 ms | Updated Rust peak MiB |
|---|---|---:|---:|---:|---:|---:|
| chart.png | compressed | 78.28 | 34.55 | 4.95 | 5.33 | 9.0 |
| chart.png | epaper | 24.36 | 34.03 | 4.93 | 5.03 | 9.0 |
| sample.jpg | compressed | 100.81 | 57.88 | 44.56 | 44.91 | 22.2 |
| sample.jpg | epaper | 45.80 | 57.98 | 44.73 | 45.55 | 22.1 |
| large.jpg | compressed | 139.39 | 127.21 | 65.03 | 65.51 | 65.3 |
| large.jpg | epaper | 84.51 | 127.48 | 65.46 | 67.20 | 65.3 |
| lcd.png | rgb565 | 0.50 | 0.64 | 0.63 | 0.67 | 3.0 |
| sample.jpg | rgb565 | 7.98 | 12.07 | 5.62 | 5.83 | 11.4 |

The native chart disproportionately benefits from the exact-ink shortcut. Treat the bundled V3 JPEG result as near parity with Python. The native RGB565 ramp still favors Python. These are nominal-mode measurements. No claim of improved color accuracy follows from timings or byte counts.

## Loopback device delivery

```sh
python scripts/benchmark_delivery.py --runs 50 --output delivery.json
python scripts/benchmark_delivery.py --four-frames --runs 250 --output four.json
```

Use the 0.5 Python dependencies. Both servers receive real HTTP/1.1 GETs over a new loopback connection per request. The timer includes connection establishment and reading all 960,000 bytes. Header latency ends once the client has parsed the response headers. Python uses Werkzeug with the production device blueprint. Rust serves a private SQLite copy of the same generated fixture. Each playlist repeats a single six-ink chart. This measures repeated-image caching and selection cost. A library of distinct photos requires a separate measurement.

The first request is recorded separately. For warm runs the script expires Rust's 15-second replay window in the trial database outside each timed batch. It verifies one event per offer, zero playlist updates via a rejecting SQLite trigger, no temporary JPEGs and a cache hit on every warm request. Python does its regular conversion on every GET. The comparison includes those different caching strategies.

| Entries | Python first ms | Rust first ms | Python warm median ms | Rust warm median ms | Python warm p95 ms | Rust warm p95 ms |
|---:|---:|---:|---:|---:|---:|---:|
| 1 | 46.88 | 8.28 | 39.05 | 0.49 | 40.34 | 0.70 |
| 100 | 44.43 | 6.28 | 40.10 | 0.50 | 41.39 | 0.73 |
| 1,000 | 53.79 | 6.26 | 49.76 | 0.49 | 58.67 | 0.74 |
| 10,000 | 187.41 | 6.22 | 179.25 | 0.48 | 185.93 | 0.72 |

The four-frame Rust trial used a shared 10,000-entry playlist. The first batch caused one render. Across 1,000 subsequent warm transfers, p95 was 0.57 ms through headers and 1.23 ms through the full response. These figures cover a local Mac and a hot cache. Raspberry Pi, Wi-Fi, calibrated workloads and physical panel refresh remain unmeasured.
