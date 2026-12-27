"""Draws what the recordings need: a wallpaper for each user, and their pictures. Flat colors keep lossless WebP small.

art.py <folder>
"""

import random
import sys

from PIL import Image, ImageDraw

SCALE = 4  # drawn larger, then scaled down: smooth edges
# The sky from top to bottom, the moon and its rings, the hills from back to front
WALLPAPERS = {
    "alice": (["#1b1a2b", "#1f1d33", "#24213b", "#2a2644", "#302b4d"], ["#2c2848", "#363157", "#e9e4c9"],
              ["#3b3460", "#2f2a4f", "#25213f", "#1b182f"]),
    "bob": (["#14262b", "#172c32", "#1a3339", "#1e3a41", "#224249"], ["#1f3d44", "#27484f", "#f0d9a8"],
            ["#2a525a", "#224449", "#1a3639", "#12282a"]),
    "carol": (["#2b1a24", "#331d29", "#3b212f", "#442636", "#4d2b3d"], ["#482838", "#573145", "#f3cdb4"],
              ["#603449", "#4f2a3b", "#3f212f", "#2f1822"]),
}


def wallpaper(sky, moon, hills, size=(1280, 800)):
    w, h = size[0] * 2, size[1] * 2
    image = Image.new("RGB", (w, h))
    d = ImageDraw.Draw(image)
    for i, color in enumerate(sky):
        d.rectangle((0, h * 0.09 * i, w, h), fill=color)
    stars = random.Random(7)
    for _ in range(90):
        x, y, r = stars.uniform(0, w), stars.uniform(0, h * 0.5), stars.choice([2.4, 3.2, 4.4])
        d.ellipse((x - r, y - r, x + r, y + r), fill=moon[1] if stars.random() < 0.6 else "#8d8aa5")
    x, y, r = w * 0.78, h * 0.27, h * 0.085
    for size_of, color in zip((2.3, 1.6, 1.0), moon):
        d.ellipse((x - r * size_of, y - r * size_of, x + r * size_of, y + r * size_of), fill=color)
    for n, color in enumerate(hills):
        rand, base = random.Random(n + 1), 0.58 + 0.1 * n
        high, step = 0.09 - 0.018 * n, w / (9 + 4 * n)
        points, x, y = [(0, h)], 0.0, h * base
        while x <= w + step * 2:
            points.append((x, y))
            x, y = x + step * rand.uniform(0.6, 1.4), h * (base + rand.uniform(-high, high))
        d.polygon([*points, (x, h)], fill=color)
    return image.resize(size, Image.LANCZOS)


def face(back, hair, skin, shirt, style):
    s = 256 * SCALE
    image = Image.new("RGB", (s, s), back)
    d = ImageDraw.Draw(image)

    def ellipse(x0, y0, x1, y1, fill, **more):
        d.ellipse([v * SCALE for v in (x0, y0, x1, y1)], fill=fill, **more)

    if style == "long":
        d.rounded_rectangle([v * SCALE for v in (66, 62, 190, 208)], 58 * SCALE, fill=hair)
    if style == "bun":
        ellipse(98, 14, 158, 74, hair)
    ellipse(38, 186, 218, 330, shirt)
    d.rounded_rectangle([v * SCALE for v in (108, 150, 148, 206)], 20 * SCALE, fill=skin)
    ellipse(80, 62, 176, 178, skin)
    if style == "hat":
        d.pieslice([v * SCALE for v in (72, 34, 184, 146)], 180, 360, fill=hair)
        d.rounded_rectangle([v * SCALE for v in (60, 84, 196, 98)], 7 * SCALE, fill=hair)
    else:
        d.chord([v * SCALE for v in (74, 46, 182, 150)], 188, 352, fill=hair)
    for x in (107, 149):
        ellipse(x - 5, 116, x + 5, 127, "#2b2433")
    d.arc([v * SCALE for v in (108, 124, 148, 154)], 25, 155, fill="#2b2433", width=4 * SCALE)
    return image.resize((512, 512), Image.LANCZOS)


FACES = {
    "alice": ("#8fc7ee", "#f2cf63", "#f6d3b8", "#3d6fb6", "long"),
    "bob": ("#f3b562", "#f7e04b", "#d9a07a", "#c4553d", "hat"),
    "carol": ("#b9a5e8", "#8c3b2e", "#eec1a2", "#2f7a6b", "bun"),
}

if __name__ == "__main__":
    for name, colors in WALLPAPERS.items():
        wallpaper(*colors).save(f"{sys.argv[1]}/wallpaper-{name}.png")
    for name, colors in FACES.items():
        face(*colors).save(f"{sys.argv[1]}/face-{name}.png")
