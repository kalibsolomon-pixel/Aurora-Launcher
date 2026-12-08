"""Renders Aurora Launcher's application icons from the ribbon in `windows.svg` onto a square, gem-facet bevelled
tile (the launcher's raised bevel: a flat 45-degree chamfer lit from the upper left).

Writes `windows_icons/icon_{16,32,48,256}x{...}.png` (Linux and Windows), `windows.ico` and `mac.icns`.
Needs only Pillow: `python package/create_icons.py`.
"""

from pathlib import Path

from PIL import Image, ImageChops, ImageDraw

HERE = Path(__file__).resolve().parent
SUPERSAMPLE = 4

# The ribbon from windows.svg (viewBox 0 0 640 512). Each layer: path, fill (gradient stops or a colour), opacity.
OUTER = "M32 452 C132 235 216 123 311 115 C406 109 452 226 497 231 C539 236 573 167 604 72 C582 288 516 438 420 399 C358 374 330 303 269 302 C198 300 127 377 32 452Z"
LAYERS = [
    (OUTER, [(0, "#2d4ed1"), (0.48, "#5d5ce8"), (1, "#b17bfa")], 1.0),
    ("M32 452 C136 349 211 286 269 302 C330 303 358 374 420 399 C516 438 582 288 604 72 C560 334 508 397 442 364 C380 332 355 262 291 255 C214 247 137 345 32 452Z", "#172c8e", 0.18),
    ("M32 452 C132 235 216 123 311 115 C406 109 452 226 497 231 C539 236 573 167 604 72 C574 266 524 342 449 311 C383 283 361 199 294 200 C207 202 125 326 32 452Z", [(0, "#138aab"), (0.32, "#27e3d2"), (0.65, "#65dce8"), (1, "#a3c1ff")], 1.0),
]
# The highlight layer's gradient is vertical and fades out, so it is drawn separately.
EDGE = "M32 452 C132 235 216 123 311 115 C406 109 452 226 497 231 C539 236 573 167 604 72 C553 211 517 269 475 262 C417 251 384 165 311 157 C214 145 129 303 32 452Z"
# The mask trims both ends square, then rounds them with small circles.
TRIMS = [
    [(1.76, 378.17), (110.92, 463.68), (-135.73, 778.58), (-244.89, 693.07)],
    [(517.54, 133.04), (651.61, 166.63), (748.46, -221.47), (614.39, -255.06)],
]
CAPS = [(56.34, 420.92, 9.0), (584.58, 149.84, 9.0)]

# Tile, as shares of the icon size: the square's inset, the bevel band, and the ribbon's width.
INSET = 8 / 256
BAND = 12 / 256
RIBBON_WIDTH = 0.70
# Face gradient (top to bottom), as the previous icon's tile.
FACE_TOP = (37, 38, 45)
FACE_BOTTOM = (7, 7, 10)
# Facet colours in top, left, right, bottom order: the launcher's raised bevel, a touch stronger at icon scale.
FACETS = [(255, 255, 255, 40), (255, 255, 255, 22), (0, 0, 0, 56), (0, 0, 0, 92)]


def hex_rgb(value):
    value = value.lstrip("#")
    return tuple(int(value[i : i + 2], 16) for i in (0, 2, 4))


def parse_path(d):
    tokens = d.replace("M", " M ").replace("C", " C ").replace("L", " L ").replace("Z", " Z ").split()
    points, i, command, current = [], 0, None, (0.0, 0.0)
    while i < len(tokens):
        token = tokens[i]
        if token in "MCLZ":
            command = token
            i += 1
            continue
        if command == "M" or command == "L":
            current = (float(tokens[i]), float(tokens[i + 1]))
            points.append(current)
            i += 2
        elif command == "C":
            c1 = (float(tokens[i]), float(tokens[i + 1]))
            c2 = (float(tokens[i + 2]), float(tokens[i + 3]))
            end = (float(tokens[i + 4]), float(tokens[i + 5]))
            for step in range(1, 33):
                t = step / 32
                u = 1 - t
                points.append(tuple(
                    u**3 * current[k] + 3 * u * u * t * c1[k] + 3 * u * t * t * c2[k] + t**3 * end[k] for k in (0, 1)
                ))
            current = end
            i += 6
    return points


def gradient_strip(stops):
    strip = []
    stops = [(offset, hex_rgb(colour)) for offset, colour in stops]
    for i in range(256):
        t = i / 255
        for (o0, c0), (o1, c1) in zip(stops, stops[1:]):
            if t <= o1:
                f = 0 if o1 == o0 else (t - o0) / (o1 - o0)
                strip.append(tuple(round(c0[k] + (c1[k] - c0[k]) * f) for k in range(3)))
                break
        else:
            strip.append(stops[-1][1])
    return strip


def diagonal_ramp(size):
    """objectBoundingBox gradient from (0, 1) to (1, 0): t = (u + 1 - v) / 2."""
    ramp = Image.new("L", (64, 64))
    ramp.putdata([round((x / 63 + 1 - y / 63) / 2 * 255) for y in range(64) for x in range(64)])
    return ramp.resize(size, Image.BILINEAR)


def render_ribbon(scale, offset, size):
    def place(points):
        return [(offset[0] + x * scale, offset[1] + y * scale) for x, y in points]

    mask = Image.new("L", size, 0)
    draw = ImageDraw.Draw(mask)
    draw.polygon(place(parse_path(OUTER)), fill=255)
    for trim in TRIMS:
        draw.polygon(place(trim), fill=0)
    for cx, cy, r in CAPS:
        (x, y), r = place([(cx, cy)])[0], r * scale
        draw.ellipse((x - r, y - r, x + r, y + r), fill=255)

    ribbon = Image.new("RGBA", size, (0, 0, 0, 0))
    for d, fill, opacity in LAYERS + [(EDGE, None, 0.28)]:
        points = place(parse_path(d))
        alpha = Image.new("L", size, 0)
        ImageDraw.Draw(alpha).polygon(points, fill=round(255 * opacity))
        xs, ys = [p[0] for p in points], [p[1] for p in points]
        box = (int(min(xs)), int(min(ys)), int(max(xs)) + 1, int(max(ys)) + 1)
        box_size = (box[2] - box[0], box[3] - box[1])
        if fill is None:
            # The highlight: #d8ffff at 80% at the top of its box, fading to nothing at the bottom.
            colour = Image.new("RGB", box_size, hex_rgb("#d8ffff"))
            fade = Image.new("L", size, 0)
            fade.paste(Image.linear_gradient("L").resize(box_size).point(lambda v: round((255 - v) * 0.8)), box)
            alpha = ImageChops.multiply(alpha, fade)
        elif isinstance(fill, str):
            colour = Image.new("RGB", box_size, hex_rgb(fill))
        else:
            indexed = Image.frombytes("P", box_size, diagonal_ramp(box_size).tobytes())
            indexed.putpalette([channel for rgb in gradient_strip(fill) for channel in rgb])
            colour = indexed.convert("RGB")
        layer = Image.new("RGBA", size, (0, 0, 0, 0))
        layer.paste(colour, box)
        layer.putalpha(alpha)
        ribbon = Image.alpha_composite(ribbon, layer)

    ribbon.putalpha(ImageChops.multiply(ribbon.getchannel("A"), mask))
    return ribbon


def render_icon(size):
    s = size * SUPERSAMPLE
    icon = Image.new("RGBA", (s, s), (0, 0, 0, 0))
    inset = round(s * INSET)
    x0, y0, x1, y1 = inset, inset, s - inset, s - inset
    band = s * BAND

    # Face: a vertical gradient over the square.
    face = Image.linear_gradient("L").resize((x1 - x0, y1 - y0))
    face_rgb = Image.merge("RGB", [face.point(lambda v, k=k: round(FACE_TOP[k] + (FACE_BOTTOM[k] - FACE_TOP[k]) * v / 255)) for k in range(3)])
    icon.paste(face_rgb, (x0, y0))

    # Ribbon, centred, scaled to a share of the icon's width (its visible extent in the viewBox is x 32..604, y 72..452).
    scale = s * RIBBON_WIDTH / (604 - 32)
    offset = (s / 2 - (32 + 604) / 2 * scale, s / 2 - (72 + 452) / 2 * scale)
    icon = Image.alpha_composite(icon, render_ribbon(scale, offset, (s, s)))

    # Bevel: four flat facets meeting on the corner diagonals.
    overlay = Image.new("RGBA", (s, s), (0, 0, 0, 0))
    draw = ImageDraw.Draw(overlay)
    ix0, iy0, ix1, iy1 = x0 + band, y0 + band, x1 - band, y1 - band
    facets = [
        [(x0, y0), (x1, y0), (ix1, iy0), (ix0, iy0)],
        [(x0, y0), (ix0, iy0), (ix0, iy1), (x0, y1)],
        [(x1, y0), (x1, y1), (ix1, iy1), (ix1, iy0)],
        [(x0, y1), (ix0, iy1), (ix1, iy1), (x1, y1)],
    ]
    for colour, polygon in zip(FACETS, facets):
        draw.polygon(polygon, fill=colour)
    # A thin dark outline so the tile holds its edge on light backgrounds.
    line = max(SUPERSAMPLE, round(s / 256))
    draw.rectangle((x0, y0, x1 - 1, y1 - 1), outline=(0, 0, 0, 120), width=line)
    icon = Image.alpha_composite(icon, overlay)

    return icon.resize((size, size), Image.LANCZOS)


def main():
    icons = HERE / "windows_icons"
    icons.mkdir(exist_ok=True)
    rendered = {size: render_icon(size) for size in (16, 32, 48, 64, 128, 256, 512, 1024)}
    for size in (16, 32, 48, 256):
        rendered[size].save(icons / f"icon_{size}x{size}.png", optimize=True)
    rendered[256].save(
        HERE / "windows.ico",
        sizes=[(16, 16), (32, 32), (48, 48), (256, 256)],
        append_images=[rendered[16], rendered[32], rendered[48]],
    )
    rendered[1024].save(
        HERE / "mac.icns",
        append_images=[rendered[size] for size in (16, 32, 64, 128, 256, 512)],
    )


if __name__ == "__main__":
    main()
