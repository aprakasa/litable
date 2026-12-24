# Draws the app icon and writes every format the installers need.
# Usage: python scripts/icon.py
from pathlib import Path

from PIL import Image, ImageDraw

SCALE = 4
SIZE = 1024 * SCALE


def box(draw, left, top, right, bottom, radius, fill):
    draw.rounded_rectangle(
        [value * SCALE for value in (left, top, right, bottom)],
        radius=radius * SCALE,
        fill=fill,
    )


def draw_icon():
    image = Image.new("RGBA", (SIZE, SIZE), (0, 0, 0, 0))
    draw = ImageDraw.Draw(image)
    box(draw, 64, 64, 960, 960, 200, "#0F4C5C")
    # A table: one header row, then cells with a single one selected.
    box(draw, 224, 240, 800, 368, 36, "#F4F1DE")
    for row in range(3):
        top = 408 + row * 136
        box(draw, 224, top, 400, top + 96, 28, "#5FA8B8")
        selected = row == 1
        box(draw, 440, top, 800, top + 96, 28, "#FFB703" if selected else "#5FA8B8")
    return image.resize((1024, 1024), Image.LANCZOS)


def main():
    assets = Path(__file__).resolve().parent.parent / "assets"
    icon = draw_icon()
    icon.resize((512, 512), Image.LANCZOS).save(assets / "litable.png", optimize=True)
    icon.save(assets / "litable.icns")
    icon.save(
        assets / "litable.ico",
        sizes=[(size, size) for size in (16, 24, 32, 48, 64, 128, 256)],
    )


if __name__ == "__main__":
    main()
