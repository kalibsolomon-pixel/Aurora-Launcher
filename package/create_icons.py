"""Build the embedded mark and platform icons from assets/images/aurora.svg.

Run python package/create_icons.py with Pillow and resvg-py 0.5.0.
"""
from io import BytesIO
from pathlib import Path
from xml.etree import ElementTree

from PIL import Image
import resvg_py

HERE = Path(__file__).resolve().parent
MARK = HERE.parent / "assets/images/aurora.svg"


def tile(path):
    return f"""<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" width="1024" height="1024">
  <title>Aurora Launcher</title>
  <linearGradient id="tile" x2="0" y2="1">
    <stop stop-color="#272b38"/>
    <stop offset="1" stop-color="#080910"/>
  </linearGradient>
  <rect x="4" y="4" width="92" height="92" rx="22" fill="url(#tile)"/>
  <path transform="translate(12.38 13.66) scale(.76)" fill="#fff" d="{path}"/>
</svg>
"""


def render(svg, size):
    png = resvg_py.svg_to_bytes(svg_string=svg, width=size, height=size)
    return Image.open(BytesIO(png)).convert("RGBA")


def main():
    mark = MARK.read_text(encoding="utf-8")
    path = ElementTree.fromstring(mark).find("{http://www.w3.org/2000/svg}path").attrib["d"]
    render(mark, 256).save(MARK.with_name("aurora-mark.png"), optimize=True)
    icon = tile(path)
    for name in ("windows", "mac"):
        (HERE / f"{name}.svg").write_text(icon, encoding="utf-8", newline="\n")

    icons = HERE / "windows_icons"
    icons.mkdir(exist_ok=True)
    sizes = (16, 24, 32, 48, 64, 128, 256)
    rendered = {size: render(icon, size) for size in sizes}
    for size in (16, 32, 48, 256):
        rendered[size].save(icons / f"icon_{size}x{size}.png", optimize=True)
    rendered[256].save(
        HERE / "windows.ico",
        sizes=[(s, s) for s in sizes],
        append_images=[rendered[s] for s in sizes[:-1]],
    )
    render(icon, 1024).save(
        HERE / "mac.icns",
        append_images=[render(icon, s) for s in (16, 32, 64, 128, 256, 512)],
    )


if __name__ == "__main__":
    main()
