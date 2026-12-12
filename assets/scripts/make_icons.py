"""Draws the UpdateDeck app icon (same glyph as docs/icon.svg on a dark tile)
and writes the platform icon files into assets/. Run with Pillow installed:
    python3 assets/scripts/make_icons.py
"""
from pathlib import Path
import subprocess, shutil, tempfile
from PIL import Image, ImageDraw

OUT = Path(__file__).resolve().parent.parent
SS = 4  # supersampling for smooth edges
N = 1024 * SS
ORANGE = (250, 76, 35, 255)

def draw(size=1024):
    im = Image.new("RGBA", (N, N), (0, 0, 0, 0))
    # Gradient tile.
    tile = Image.new("RGBA", (N, N))
    top, bottom = (42, 37, 34), (21, 18, 17)
    px = ImageDraw.Draw(tile)
    for y in range(N):
        t = y / (N - 1)
        px.line([(0, y), (N, y)], fill=tuple(round(a + (b - a) * t) for a, b in zip(top, bottom)) + (255,))
    mask = Image.new("L", (N, N), 0)
    ImageDraw.Draw(mask).rounded_rectangle([100 * SS, 100 * SS, 924 * SS, 924 * SS], radius=185 * SS, fill=255)
    im.paste(tile, (0, 0), mask)
    d = ImageDraw.Draw(im)
    # Glyph: the 48-unit SVG scaled by 12 and offset by 224.
    p = lambda x, y: ((224 + 12 * x) * SS, (224 + 12 * y) * SS)
    w = round(4.2 * 12 * SS)
    def stroke(points):
        pts = [p(*q) for q in points]
        d.line(pts, fill=ORANGE, width=w, joint="curve")
        for x, y in pts:
            d.ellipse([x - w / 2, y - w / 2, x + w / 2, y + w / 2], fill=ORANGE)
    stroke([(4, 24), (24, 34), (44, 24)])
    stroke([(4, 34), (24, 44), (44, 34)])
    diamond = [(4, 14), (24, 4), (44, 14), (24, 24)]
    d.polygon([p(*q) for q in diamond], fill=ORANGE)
    stroke(diamond + [diamond[0]])
    return im.resize((size, size), Image.LANCZOS)

big = draw(1024)
big.save(OUT / "icon-1024.png")
big.resize((256, 256), Image.LANCZOS).save(OUT / "icon-256.png")
big.save(OUT / "updatedeck.ico", sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)])
if shutil.which("iconutil"):
    with tempfile.TemporaryDirectory() as tmp:
        iconset = Path(tmp) / "UpdateDeck.iconset"
        iconset.mkdir()
        for s in (16, 32, 128, 256, 512):
            big.resize((s, s), Image.LANCZOS).save(iconset / f"icon_{s}x{s}.png")
            big.resize((2 * s, 2 * s), Image.LANCZOS).save(iconset / f"icon_{s}x{s}@2x.png")
        subprocess.run(["iconutil", "-c", "icns", str(iconset), "-o", str(OUT / "UpdateDeck.icns")], check=True)
print("icons written to", OUT)
