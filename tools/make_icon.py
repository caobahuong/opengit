"""Builds the app icons from a logo image (dev-time only, needs Pillow).

    python tools/make_icon.py path/to/logo.png

Outputs: assets/icon.ico (exe icon, Windows) and assets/icon_128.rgba (window icon, raw RGBA).
The flat background around the logo (taken from the image corners) becomes transparent.
"""
import sys
from collections import deque
from pathlib import Path

from PIL import Image

TOLERANCE = 40


def remove_background(image: Image.Image) -> Image.Image:
    """Keeps the logo only. Works for logos with real transparency and for flat backgrounds."""
    has_alpha = image.mode in ("RGBA", "LA", "PA") and image.getchannel("A").getextrema()[0] < 255
    if has_alpha:
        return remove_transparent_outside(image.convert("RGBA"))
    return remove_flat_background(image.convert("RGBA"))


def remove_transparent_outside(image: Image.Image) -> Image.Image:
    """Transparent areas touching the border stay transparent; enclosed ones (cut-out
    letters) are filled with white so they look right on any window background."""
    from PIL import ImageDraw, ImageFilter

    work = image.convert("RGBa").resize((512, 512), Image.LANCZOS).convert("RGBA")
    alpha = work.getchannel("A")
    transparent = alpha.point(lambda value: 255 if value < 12 else 0)
    outside = transparent.copy()
    for corner in ((0, 0), (511, 0), (0, 511), (511, 511)):
        if outside.getpixel(corner) == 255:
            ImageDraw.floodfill(outside, corner, 128)
    outside_mask = outside.point(lambda value: 255 if value == 128 else 0)
    holes = Image.composite(Image.new("L", work.size, 0), transparent, outside_mask)
    holes = holes.filter(ImageFilter.MaxFilter(5))  # also cover the anti-aliased rim
    white = Image.new("RGBA", work.size, (255, 255, 255, 255))
    filled = Image.alpha_composite(white, work)
    return Image.composite(filled, work, holes)


def remove_flat_background(image: Image.Image) -> Image.Image:
    width, height = image.size
    pixels = image.load()
    reference = pixels[0, 0][:3]

    def is_background(x, y):
        red, green, blue, _ = pixels[x, y]
        return (
            abs(red - reference[0]) <= TOLERANCE
            and abs(green - reference[1]) <= TOLERANCE
            and abs(blue - reference[2]) <= TOLERANCE
        )

    queue = deque([(0, 0), (width - 1, 0), (0, height - 1), (width - 1, height - 1)])
    seen = set(queue)
    while queue:
        x, y = queue.popleft()
        if not is_background(x, y):
            continue
        pixels[x, y] = (0, 0, 0, 0)
        for next_x, next_y in ((x + 1, y), (x - 1, y), (x, y + 1), (x, y - 1)):
            if 0 <= next_x < width and 0 <= next_y < height and (next_x, next_y) not in seen:
                seen.add((next_x, next_y))
                queue.append((next_x, next_y))
    return image


def square_crop(image: Image.Image) -> Image.Image:
    box = image.getchannel("A").point(lambda value: 255 if value > 0 else 0).getbbox()
    image = image.crop(box)
    side = max(image.size)
    canvas = Image.new("RGBA", (side, side), (0, 0, 0, 0))
    canvas.paste(image, ((side - image.width) // 2, (side - image.height) // 2))
    return canvas


def main():
    source = Path(sys.argv[1])
    output = Path(__file__).resolve().parent.parent / "assets"
    output.mkdir(exist_ok=True)
    logo = square_crop(remove_background(Image.open(source)))
    logo.resize((256, 256), Image.LANCZOS).save(
        output / "icon.ico", sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)]
    )
    (output / "icon_128.rgba").write_bytes(logo.resize((128, 128), Image.LANCZOS).tobytes())
    print("wrote", output / "icon.ico", "and", output / "icon_128.rgba")


main()
