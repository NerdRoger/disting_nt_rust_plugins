"""Render the WaveSmith advert from four Disting NT screen captures."""

import argparse
import os
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont


HERE = Path(__file__).resolve().parent
PAPER = "#E9F2F5"
INK = "#102A35"
MUTED = "#344E5E"
RULE = "#A9C2CD"
FRAME = "#303030"
SCREEN_SIZE = (512, 128)

FEATURES = (
    (
        "Sculpt the cycle",
        "wavesmith-sculpt.png",
        "Set endpoints and bend the curves across 2–32 segments. "
        "The ends join into one repeating cycle.",
    ),
    (
        "Morph it live",
        "wavesmith-morph.png",
        "Stretch or compress parts of the cycle, fold the peaks, "
        "and smooth sharp edges while the oscillator plays.",
    ),
    (
        "Try another shape",
        "wavesmith-reshape.png",
        "Start with sine, triangle, square, or saw. "
        "Randomize the curves, the boundaries, or both.",
    ),
    (
        "Stack and spread",
        "wavesmith-voice.png",
        "Play up to 24 voices with CV or MIDI. "
        "Tune and pan each voice for chords or wide detuned stacks.",
    ),
)


def wrap_text(draw, copy, font, width):
    lines = []
    line = ""
    for word in copy.split():
        candidate = f"{line} {word}" if line else word
        if line and draw.textlength(candidate, font=font) > width:
            lines.append(line)
            line = word
        else:
            line = candidate
    lines.append(line)
    return "\n".join(lines)


def render(font_dir, screenshot_dir, output):
    def font(filename, size):
        try:
            return ImageFont.truetype(str(font_dir / filename), size)
        except OSError as error:
            raise SystemExit(f"Cannot load {filename} from {font_dir}. Set --font-dir.") from error

    canvas = Image.new("RGB", (1200, 1240), PAPER)
    draw = ImageDraw.Draw(canvas)
    left, right = 72, 1128
    label = font("consolab.ttf", 25)
    body = font("segoeui.ttf", 27)
    feature_heading = font("georgia.ttf", 39)

    draw.text((left, 54), "OSCILLATOR FOR DISTING NT", fill=INK, font=label, anchor="lt")
    draw.text((right, 54), "NERDROGER", fill=INK, font=label, anchor="rt")
    draw.line((left, 96, right, 96), fill=RULE, width=2)
    draw.text((left - 3, 122), "WaveSmith", fill=INK, font=font("georgia.ttf", 196), anchor="lt")
    draw.text(
        (left, 306), "Draw a waveform. Play it.", fill=INK,
        font=font("georgiai.ttf", 48), anchor="lt",
    )

    draw.line((left, 380, right, 380), fill=RULE, width=2)
    draw.line((600, 404, 600, 1108), fill=RULE, width=2)
    draw.line((left, 745, right, 745), fill=RULE, width=2)
    for index, (heading, filename, copy) in enumerate(FEATURES):
        row, column = divmod(index, 2)
        x = (left, right - SCREEN_SIZE[0])[column]
        y = (412, 779)[row]
        draw.text((x, y), heading, fill=INK, font=feature_heading, anchor="lt")
        screen_y = y + 61
        draw.rounded_rectangle(
            (x - 5, screen_y - 5, x + SCREEN_SIZE[0] + 4, screen_y + SCREEN_SIZE[1] + 4),
            radius=6, fill=FRAME,
        )
        with Image.open(screenshot_dir / filename) as screenshot:
            if screenshot.size not in ((256, 64), (512, 128), (1024, 256)):
                raise SystemExit(f"Expected a 4:1 disting NT capture for {filename}, got {screenshot.size}.")
            screen = screenshot.convert("RGB").resize(SCREEN_SIZE, Image.Resampling.NEAREST)
            canvas.paste(screen, (x, screen_y))
        draw.multiline_text(
            (x, screen_y + SCREEN_SIZE[1] + 22),
            wrap_text(draw, copy, body, SCREEN_SIZE[0]),
            fill=MUTED, font=body, spacing=7,
        )

    draw.line((left, 1143, right, 1143), fill=RULE, width=2)
    draw.text(
        (left, 1174), "github.com/NerdRoger/disting_nt_rust_plugins", fill=INK,
        font=font("consola.ttf", 25), anchor="lt",
    )
    draw.text((right, 1174), "MIT LICENSE", fill=INK, font=label, anchor="rt")
    canvas.save(output, format="PNG", dpi=(96, 96), optimize=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=HERE / "wavesmith-discord-flyer.png")
    parser.add_argument("--screenshot-dir", type=Path, default=HERE)
    parser.add_argument(
        "--font-dir", type=Path, default=Path(os.environ.get("WINDIR", "C:/Windows")) / "Fonts",
    )
    args = parser.parse_args()
    render(args.font_dir, args.screenshot_dir, args.output)


if __name__ == "__main__":
    main()
