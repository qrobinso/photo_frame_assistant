"""Compare offline Rust frame bodies with PFA 0.5 on synthetic native-size charts."""
import hashlib
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory

import numpy as np
from PIL import Image

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from core.image_conversion import img_to_array, img_to_epaper_4bit, img_to_rgb565

INKS = np.array([
    [0, 0, 0], [255, 255, 255], [255, 255, 0],
    [255, 0, 0], [0, 0, 255], [0, 255, 0],
], dtype=np.uint8)


def compare(binary, image, kind, expected, *extra):
    with TemporaryDirectory() as folder:
        path = Path(folder)
        image.save(path / "chart.png")
        run = subprocess.run(
            [binary, "render", "chart.png", "--type", kind, "--output", "frame.bin", *extra],
            cwd=path, check=True, stdout=subprocess.PIPE, text=True,
        )
        actual = (path / "frame.bin").read_bytes()
    label = " ".join([kind, *extra])
    if len(actual) != len(expected):
        raise AssertionError(f"{label} length {len(actual)}, expected {len(expected)}")
    if actual != expected:
        pos = next(i for i, (a, b) in enumerate(zip(actual, expected)) if a != b)
        raise AssertionError(f"{label} at byte {pos}: {actual[pos]:02x} != {expected[pos]:02x}")
    digest = hashlib.sha256(expected)
    if kind != "rgb565":
        tag = {"compressed": 1, "epaper": 2}[kind]
        token = hashlib.sha256(b"pfa2" + bytes([tag]) + digest.digest() + bytes(8))
        if "r2-" + token.hexdigest()[:24] not in run.stdout:
            raise AssertionError(f"{label} candidate refresh token mismatch")
    print(f"{label}  {len(actual)} bytes  {digest.hexdigest()}")


def ink_chart(width, height):
    y, x = np.ogrid[:height, :width]
    # Unequal axes, hard transitions, mixed nibbles and all six inks.
    return Image.fromarray(INKS[(x // 13 + y // 31 + (x % 2)) % 6])


def lcd_ramp():
    y, x = np.ogrid[:240, :320]
    ramp = np.stack(np.broadcast_arrays(x, y, x + 3 * y), axis=-1)
    return Image.fromarray(ramp.astype(np.uint8))


def main(binary):
    for orientation, width, height in (
        ("portrait", 1200, 1600), ("landscape", 1600, 1200)
    ):
        image = ink_chart(width, height)
        for kind, encode in (("compressed", img_to_array), ("epaper", img_to_epaper_4bit)):
            compare(binary, image, kind, encode(image, orientation), "--orientation", orientation)

    image = lcd_ramp()
    compare(binary, image, "rgb565", img_to_rgb565(image))


if __name__ == "__main__":
    main(Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else ROOT / "target/release/pfa")
