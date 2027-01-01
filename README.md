# Photo Frame Assistant

A self-hosted server for digital photo frames. Upload photos, arrange them in playlists, and serve them to e-paper, LCD and browser frames on your network. It is a single Rust program with a web interface, and your photos stay on your own machine.

**Status:** 2.0 is in development. It has not yet been qualified on physical panels or a Raspberry Pi. See the [checkpoint](docs/pfa-2-checkpoint.md) for what is tested and what is pending. The 0.5 Python server was removed after commit `1dc46ea` and remains available in the Git history.

## Features

- **Frames:** automatic discovery, per-frame settings, sleep schedules, and browser frames for tablets and TVs
- **E-paper:** Spectra 6 output for Waveshare and Seeed 13.3-inch panels, with measured ink colors, dithering options and a preview of the real panel output
- **Photos:** JPEG, PNG, GIF (first frame), HEIC and AVIF up to 50 MiB, with face-aware cropping
- **Playlists:** shared between frames, with each frame keeping its own place
- **Plugins:** clock, newspaper front pages, NASA picture of the day, news, Product Hunt, sports scores, this day in history, Unsplash and weather
- **Home Assistant:** status and controls over MQTT

Video is not supported.

## Run with Docker

Linux only, because frame discovery needs host networking. Run from the repository root. Create an empty library once, then start the server:

```sh
docker compose -f docker/compose.rust.yml build
docker compose -f docker/compose.rust.yml run --rm pfa init --output /data/app.db
docker compose -f docker/compose.rust.yml -f docker/compose.rust-online.yml up -d
```

Open `http://<server address>:5000`. Data lives in the `pfa2` volume. `docker compose down -v` deletes it.

There is no login. Keep the server on a trusted network and do not expose it to the internet.

## Move a 0.5 library

Work on a copy, and keep the original backup. `pfa doctor` reports problems without changing anything. `pfa prepare` writes a new 2.0 database and never modifies the old one.

```sh
pfa doctor --db backup/app.db --uploads backup/uploads --config backup/config
pfa prepare --snapshot backup/app.db --uploads backup/uploads --config backup/config --output new/app.db
```

The config folder must include `plugin_secrets.key` if any plugin has saved credentials. To keep the same discovery identity, copy the old `services/.server_id` into the config folder.

## Frame API

Frames call these in order on each wake: `POST /api/register_frame`, `GET /api/settings`, `GET /api/next_photo`, `POST /api/diagnostic`. The [device contract](docs/superpowers/specs/2027-01-01-pfa-2-0-design.md#device-contract) defines the fields, pixel formats and headers. `scripts/virtual_frame.py` simulates a frame.

## Development

See the [development guide](docs/pfa-2-development.md).

## License

[Apache License 2.0](LICENSE.md) for non-commercial use. Commercial use, such as resale, SaaS or hardware integration, needs a [separate license](COMMERCIAL_LICENSE.md). Third-party data is listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
