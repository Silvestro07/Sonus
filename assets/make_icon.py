"""Draws icon.png and icon.ico from the logo of the app's sidebar (pc/ui/shell.slint): python assets/make_icon.py (needs Pillow)"""
import math
from pathlib import Path
from PIL import Image, ImageDraw

HERE = Path(__file__).resolve().parent
BRIGHT, ACCENT, GLOW, BARS = (203, 191, 255), (155, 135, 245), (76, 111, 255), (11, 10, 20)


def draw(size):
    big = max(1024 // size, 1) * size
    unit = big / 32
    # The same 140 degree gradient: bright, accent at 55%, glow
    ramp = Image.new("RGB", (256, 256))
    x, y = math.sin(math.radians(140)), -math.cos(math.radians(140))
    reach = (abs(x) + abs(y)) / 2
    for row in range(256):
        for column in range(256):
            at = min(max((((column + .5) / 256 - .5) * x + ((row + .5) / 256 - .5) * y) / (2 * reach) + .5, 0), 1)
            start, end, part = (BRIGHT, ACCENT, at / .55) if at < .55 else (ACCENT, GLOW, (at - .55) / .45)
            ramp.putpixel((column, row), tuple(round(a + (b - a) * part) for a, b in zip(start, end)))
    mask = Image.new("L", (big, big))
    ImageDraw.Draw(mask).rounded_rectangle((0, 0, big - 1, big - 1), radius=10 * unit, fill=255)
    picture = ramp.resize((big, big), Image.BICUBIC).convert("RGBA")
    picture.putalpha(mask)
    pen = ImageDraw.Draw(picture)
    for index, height in enumerate((9, 17, 12)):
        left, width = 8.2 + index * 6, 3.6
        if size <= 24:  # Whole pixels, or the bars blur together
            pixel = 32 / size
            width = 2 * pixel if size == 16 else 3 * pixel
            left = ((3 + index * 4) if size == 16 else (4 + index * 6)) * pixel
            height = 2 * round(height / pixel / 2) * pixel
        pen.rounded_rectangle((left * unit, (16 - height / 2) * unit, (left + width) * unit - 1, (16 + height / 2) * unit - 1), radius=width / 2 * unit, fill=BARS)
    return picture.resize((size, size), Image.LANCZOS)


SIZES = (256, 128, 64, 48, 32, 24, 16)
pictures = [draw(size) for size in SIZES]
pictures[0].save(HERE / "icon.ico", sizes=[(size, size) for size in SIZES], append_images=pictures[1:])
draw(512).save(HERE / "icon.png", optimize=True)
