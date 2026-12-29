"""Makes the animated WebPs of what record.py filmed: the screen on a dark backdrop, a caption under it, and a strip
with what was pressed, typed and clicked. The themes are loops, and
the stills are only packed.

compose.py <scene>...
"""

import concurrent.futures
import json
import os
import subprocess
import sys
import tempfile
import zlib
from bisect import bisect_right
from pathlib import Path

from PIL import Image, ImageChops, ImageDraw, ImageFilter, ImageFont

WORK, OUT = Path("/work"), Path("/out")
FPS = 25
SCREEN = (1280, 800)
MARGIN = 28
CAPTION = 76  # the row under the screen
STRIP = 92  # and the one under that
SIZE = (SCREEN[0] + 2 * MARGIN, MARGIN + SCREEN[1] + CAPTION + STRIP)
RADIUS = 14
BACKDROP, TEXT, MUTED, ACCENT = (16, 17, 23), (236, 238, 244), (104, 109, 128), (189, 147, 249)
STILL = 4  # steps that a picture stays for until the eye rests on it. A background that moves can take 2 or 3 for the next one
LAST = 1.8  # seconds for the last picture, before it starts over
# The themes
LOOP, BLEND = 5, 1  # seconds
LOOP_FPS, LOOP_SIZE = 15, (800, 500)
BACK = {"poster"}  # goes back to the start instead: its shapes would be there twice in the fade
INTER = "/usr/share/fonts/inter/InterVariable.ttf"
MONO = "/usr/share/fonts/TTF/JetBrainsMono-Regular.ttf"


def inter(size, weight="Medium"):
    font = ImageFont.truetype(INTER, size)
    font.set_variation_by_name(weight)
    return font


class Scene:
    def __init__(self, name):
        self.folder = WORK / name
        film = json.loads((self.folder / "film.json").read_text())
        self.times, self.events, self.end = film["times"], film["events"], film["end"]
        self.start = self.times[0]
        self.cached = (None, None)
        self.mask = Image.new("L", SCREEN, 0)
        ImageDraw.Draw(self.mask).rounded_rectangle((0, 0, SCREEN[0] - 1, SCREEN[1] - 1), RADIUS, fill=255)
        shadow = Image.new("L", SIZE, 0)
        box = (MARGIN, MARGIN + 10, MARGIN + SCREEN[0], MARGIN + SCREEN[1] + 10)
        ImageDraw.Draw(shadow).rounded_rectangle(box, RADIUS, fill=150)
        self.backdrop = Image.new("RGB", SIZE, BACKDROP)
        self.backdrop.paste((0, 0, 0), mask=shadow.filter(ImageFilter.GaussianBlur(18)))
        self.caption_font, self.badge_font = inter(22), inter(16, "SemiBold")
        self.mono = ImageFont.truetype(MONO, 17)

    def screen(self, t):
        index = max(bisect_right(self.times, t) - 1, 0)
        if self.cached[0] != index:
            data = zlib.decompress((self.folder / f"{index:05}.ppm.z").read_bytes())
            header, size, _, pixels = data.split(b"\n", 3)
            self.cached = (index, Image.frombytes("RGB", tuple(map(int, size.split())), pixels))
        return self.cached[1]

    def frame(self, t):
        out = self.backdrop.copy()
        d = ImageDraw.Draw(out)
        out.paste(self.screen(t), (MARGIN, MARGIN), self.mask)
        edge = (MARGIN, MARGIN, MARGIN + SCREEN[0] - 1, MARGIN + SCREEN[1] - 1)
        d.rounded_rectangle(edge, RADIUS, outline=(58, 62, 80), width=1)
        captions = [e for e in self.events if e["what"] == "caption" and e["t"] <= t]
        if captions:
            x = min((t - captions[-1]["t"]) / 0.24, 1)
            self.caption(out, captions[-1]["text"], x * x * (3 - 2 * x))
        self.strip(d, [e["text"] for e in self.events if e["what"] == "command" and e["t"] <= t][-2:])
        return out

    def caption(self, out, text, alpha):
        badge, _, text = text.partition("|")
        layer = Image.new("RGBA", out.size, (0, 0, 0, 0))
        d = ImageDraw.Draw(layer)
        a = int(255 * alpha)
        wide = d.textlength(text, font=self.caption_font)
        badge_wide = d.textlength(badge, font=self.badge_font) + 28 if badge else 0
        gap = 16 if badge else 0
        w, h = wide + badge_wide + gap + 48, 50
        x, y = round((SIZE[0] - w) / 2), MARGIN + SCREEN[1] + (CAPTION - h) // 2 + 2
        d.rounded_rectangle((x, y, x + w, y + h), 25, fill=(28, 30, 39, a), outline=(58, 63, 82, a))
        d.text((x + 24, y + h / 2), text, font=self.caption_font, fill=(*TEXT, a), anchor="lm")
        if badge:
            left = x + 24 + wide + gap
            d.rounded_rectangle((left, y + 11, left + badge_wide, y + h - 11), 14, fill=(*ACCENT, a))
            d.text((left + 14, y + h / 2), badge, font=self.badge_font, fill=(22, 20, 34, a), anchor="lm")
        out.paste(layer, (0, 0), layer)

    def strip(self, d, lines):
        """The newest line bright, the one before dim."""
        top = SIZE[1] - STRIP
        d.rectangle((0, top, *SIZE), fill=(11, 12, 16))
        d.line((0, top, SIZE[0], top), fill=(42, 45, 58))
        for n, line in enumerate(lines):
            color = TEXT if n == len(lines) - 1 else MUTED
            d.text((MARGIN + 4, top + 29 + 34 * n), line, font=self.mono, fill=color, anchor="lm")

    def frames(self):
        for n in range(int((self.end - self.start) * FPS) + 1):
            yield self.frame(self.start + n / FPS)


def changed(a, b):
    return ImageChops.difference(a, b).getbbox()


def encode(frames, out, folder):
    """Frame by frame with cwebp. One that stays is lossless, those of a movement, each soon gone, are lossy, which is a
    third of the size.

    libwebp's own encoder of animations compares a frame with the one before as it was given, not as it was encoded: what
    a lossy frame got wrong would stay under the still ones after it. Here a still frame is compared with what is on the
    screen, so it puts everything right, and one of a movement with the frame before it, so that errors don't add up."""
    shown = []  # [frame as PNG, steps]
    last = None
    for frame in frames:
        if last is not None and changed(last, frame) is None:
            shown[-1][1] += 1
        else:
            path = folder / f"{len(shown):05}.png"
            frame.save(path, compress_level=1)
            shown.append([path, 1])
        last = frame
    shown[-1][1] += int(LAST * FPS)
    screen = previous = None
    parts = []  # [file, steps, x, y]
    for path, steps in shown:
        frame = Image.open(path).convert("RGB")
        still = steps >= STILL or screen is None
        box = (0, 0, *SIZE) if screen is None else changed(screen if still else previous, frame)
        previous = frame
        if box is None:
            parts[-1][1] += steps
            continue
        box = (box[0] // 2 * 2, box[1] // 2 * 2, box[2], box[3])  # WebP places frames at even offsets
        part, webp = folder / "part.png", path.with_suffix(".webp")
        frame.crop(box).save(part, compress_level=1)
        how = ["-lossless", "-z", "6"] if still else ["-q", "88", "-m", "6", "-sharp_yuv", "-af"]
        subprocess.run(["cwebp", "-quiet", *how, part, "-o", webp], check=True)
        screen = frame.copy() if screen is None else screen
        with Image.open(webp) as encoded:
            screen.paste(encoded.convert("RGB"), box[:2])
        parts.append([webp, steps, *box[:2]])
    arguments = []
    for webp, steps, x, y in parts:
        arguments += ["-frame", webp, f"+{steps * 1000 // FPS}+{x}+{y}+0-b"]
    subprocess.run(["webpmux", *arguments, "-loop", "0", "-o", out], check=True, stdout=subprocess.DEVNULL)
    return len(parts), sum(steps for _, steps, *_ in parts) / FPS


def loop(folder):
    """A theme that moves, without a jump where it starts again: the end fades into what was there before the start, or it goes
    back the way it came."""
    film = json.loads((folder / "film.json").read_text())
    cached = {}

    def screen(n):
        index = max(bisect_right(film["times"], film["times"][0] + n / LOOP_FPS) - 1, 0)
        if index not in cached:
            data = zlib.decompress((folder / f"{index:05}.ppm.z").read_bytes())
            header, size, _, pixels = data.split(b"\n", 3)
            picture = Image.frombytes("RGB", tuple(map(int, size.split())), pixels)
            cached[index] = picture.resize(LOOP_SIZE, Image.Resampling.LANCZOS)
        return cached[index]

    count, blend = LOOP * LOOP_FPS, int(BLEND * LOOP_FPS)
    out = OUT / f"{folder.name}.webp"
    with tempfile.TemporaryDirectory() as made:
        arguments = []
        for n in range(count):
            back = folder.name in BACK
            frame = screen(min(n, count - n) * 2 if back else blend + n)
            left = count - n
            if left <= blend and not back:
                frame = Image.blend(frame, screen(blend - left), 1 - left / (blend + 1))
            png, webp = f"{made}/{n}.png", f"{made}/{n}.webp"
            frame.save(png, compress_level=1)
            subprocess.run(["cwebp", "-quiet", "-q", "82", "-m", "6", "-sharp_yuv", png, "-o", webp], check=True)
            # In whole milliseconds, without adding up what is cut off
            shown = (n + 1) * 1000 // LOOP_FPS - n * 1000 // LOOP_FPS
            arguments += ["-frame", webp, f"+{shown}+0+0+0-b"]
        subprocess.run(["webpmux", *arguments, "-loop", "0", "-o", out], check=True, stdout=subprocess.DEVNULL)
    print(f"{out.name}: {count} frames of {len(cached)} pictures, {os.path.getsize(out) / 1e6:.1f} MB", flush=True)


def compose(name):
    if name == "themes":
        with concurrent.futures.ThreadPoolExecutor(4) as pool:
            list(pool.map(loop, sorted(path.parent for path in (WORK / name).glob("*/film.json"))))
        return
    if name == "stills":
        for png in sorted((WORK / name).glob("*.png")):
            out = OUT / f"{png.stem}.webp"
            subprocess.run(["cwebp", "-quiet", "-lossless", "-z", "9", png, "-o", out], check=True)
            print(f"{out.name}: {os.path.getsize(out) / 1e3:.0f} KB", flush=True)
        return
    out = OUT / f"{name}.webp"
    with tempfile.TemporaryDirectory() as folder:
        count, seconds = encode(Scene(name).frames(), out, Path(folder))
    print(f"{out.name}: {count} frames, {seconds:.1f} s, {os.path.getsize(out) / 1e6:.1f} MB", flush=True)


if __name__ == "__main__":
    with concurrent.futures.ProcessPoolExecutor() as pool:
        list(pool.map(compose, sys.argv[1:]))
