# PFA 2.0 development

The Rust binary currently runs offline. Keep using the existing server for frames. See the [approved removals](superpowers/specs/2027-01-01-pfa-2-0-design.md#approved-removals) and [migration map](superpowers/specs/2027-01-01-pfa-2-0-route-map.md) for the release scope.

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

## Render to new files

```sh
target/release/pfa render input.png --type compressed --output v2.bin --preview v2.png
target/release/pfa render input.png --type epaper --orientation landscape --output v3.bin --preview v3.png
target/release/pfa render input.png --type rgb565 --size 320x240 --fit --output lcd.bin
target/release/pfa render input.png --type jpeg --size 800x600 --output proof.jpg
```

Use JPEG, PNG or a GIF first frame up to 10 MiB, 48 megapixels and 16,384 pixels per side. The tool defaults to center fill. Fit adds black borders. Both e-paper types produce 960,000 bytes. Their optional preview decodes the actual payload. The printed token is a diagnostic for refresh counter zero. Running the CLI never contacts a frame.

E-paper defaults to nominal inks and Floyd–Steinberg diffusion. Use `--nearest` to disable diffusion. An optional `--palette` takes a quoted comma-separated list of six distinct `#RRGGBB` measurements in black, white, yellow, red, blue, green order and enables Lab tone mapping. The driver codes stay fixed. HEIF/AVIF decoding, embedded color profiles, face-aware cropping, remaining adjustments and physical panel trials are pending.

## Verify locally

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --release
cargo build --locked --release
python scripts/check_render_parity.py
```

The last command requires Pillow and NumPy in the selected Python environment. It compares native-size six-ink charts in both orientations and one RGB565 ramp with the 0.5 converters. It checks packing and rotation. Photographic dithering and JPEG output can differ from 0.5.
