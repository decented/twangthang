#!/usr/bin/env python3
"""Render the Twang Thang launcher icon (adaptive + legacy) into app/android/res.

The glyph is the game's own picture: two emitter rings joined by a neon energy
band that cradles a white-hot ball, on the "neon space" background.
Drawn as light: shapes are rasterised 8x supersampled, glow layers are Gaussian
blurs added together (like the renderer's additive blending + bloom), then
tone-mapped and downsampled with Lanczos.

Usage:  python3 tools/icon/render-icon.py [--preview OUT.png]
Needs:  Pillow, numpy.
"""

import argparse
import math
import os
import sys

import numpy as np
from PIL import Image, ImageDraw, ImageFilter

HERE = os.path.dirname(os.path.abspath(__file__))
RES = os.path.normpath(os.path.join(HERE, "..", "..", "app", "android", "res"))

# Adaptive icon: 108 dp canvas, the launcher mask shows the central 72 dp and
# the safe zone is a 66 dp circle. Legacy icons are 48 dp.
DENSITIES = {"mdpi": 1.0, "hdpi": 1.5, "xhdpi": 2.0, "xxhdpi": 3.0, "xxxhdpi": 4.0}
MASTER = 1296  # 108 dp at 12 px/dp; everything is drawn at this size x SS.
SS = 2         # extra supersampling for the hard shapes

CYAN = np.array([0x22, 0xD3, 0xEE]) / 255.0
MAGENTA = np.array([0xF4, 0x72, 0xB6]) / 255.0
VIOLET = np.array([0xA7, 0x8B, 0xFA]) / 255.0
WHITE = np.array([1.0, 1.0, 1.0])
SPACE = np.array([0x05, 0x06, 0x0F]) / 255.0


def u(v):
    """dp (0..108) to master px."""
    return v * MASTER / 108.0


def mask(draw_fn, blur_dp=0.0):
    """A float mask 0..1 of shapes drawn by draw_fn(ImageDraw, scale)."""
    size = MASTER * SS
    img = Image.new("L", (size, size), 0)
    draw_fn(ImageDraw.Draw(img), SS)
    img = img.resize((MASTER, MASTER), Image.LANCZOS)
    if blur_dp > 0:
        img = img.filter(ImageFilter.GaussianBlur(u(blur_dp)))
    return np.asarray(img, dtype=np.float32) / 255.0


def glow(base, radii_gains):
    """Bloom: sum of blurred copies of a mask."""
    img = Image.fromarray((np.clip(base, 0, 1) * 255).astype(np.uint8), "L")
    out = np.zeros_like(base)
    for r, g in radii_gains:
        out += g * np.asarray(img.filter(ImageFilter.GaussianBlur(u(r))), dtype=np.float32) / 255.0
    return out


def add(light, m, color, gain=1.0):
    light += m[..., None] * (color[None, None, :] * gain)


# ── Geometry (dp, y down) ────────────────────────────────────────────────────

LEFT = (33.5, 45.0)    # emitter rings
RIGHT = (74.5, 45.0)
BALL = (54.0, 58.5)
BALL_R = 6.6
RING_R = 5.0
BAND_BOTTOM = BALL[1] + BALL_R + 2.6


def bezier(p0, p1, p2, p3, n):
    out = []
    for i in range(n):
        t = i / (n - 1)
        a, b, c, d = (1 - t) ** 3, 3 * (1 - t) ** 2 * t, 3 * (1 - t) * t * t, t ** 3
        out.append((a * p0[0] + b * p1[0] + c * p2[0] + d * p3[0], a * p0[1] + b * p1[1] + c * p2[1] + d * p3[1]))
    return out


def band_points(n=500):
    """A broad, open cradle below the ball, without curling around its sides."""
    cx, _ = BALL
    lead_in = bezier(LEFT, (40.5, 53.0), (44.0, BAND_BOTTOM), (cx, BAND_BOTTOM), n)
    lead_out = [(2 * cx - x, y) for x, y in reversed(lead_in)]
    return lead_in + lead_out[1:]


def draw_band(width_dp):
    pts = band_points()

    def fn(d, s):
        k = MASTER / 108.0 * s
        r = width_dp * k / 2
        # Stamp discs along the curve: smooth, even width, round ends.
        for x, y in pts:
            x, y = x * k, y * k
            d.ellipse((x - r, y - r, x + r, y + r), fill=255)

    return fn


def ball_light():
    """White-hot core shading to the tint colour at the rim, anti-aliased."""
    yy, xx = np.mgrid[0:MASTER, 0:MASTER].astype(np.float32)
    r = np.hypot(xx - u(BALL[0] - 0.9), yy - u(BALL[1] - 1.1)) / u(BALL_R)
    edge = np.clip((u(BALL_R) - np.hypot(xx - u(BALL[0]), yy - u(BALL[1]))) + 0.5, 0, 1)
    t = np.clip((r - 0.12) / 0.75, 0, 1)
    t = t * t * (3 - 2 * t)
    col = (1 - t)[..., None] * WHITE * 1.5 + t[..., None] * MAGENTA * 1.25
    return col * edge[..., None]


def draw_circle(c, r, ring_w=None):
    def fn(d, s):
        k = MASTER / 108.0 * s
        x, y = c[0] * k, c[1] * k
        rr = r * k
        if ring_w is None:
            d.ellipse((x - rr, y - rr, x + rr, y + rr), fill=255)
        else:
            d.ellipse((x - rr, y - rr, x + rr, y + rr), outline=255, width=max(1, int(round(ring_w * k))))

    return fn


def draw_sparks():
    """Charge particles flowing along the band into the caught ball."""
    pts = band_points()
    n = len(pts)
    picks = [0.20, 0.27, 0.33, 0.67, 0.73, 0.80]
    sizes = [0.55, 0.7, 0.85, 0.85, 0.7, 0.55]

    def fn(d, s):
        k = MASTER / 108.0 * s
        for f, r in zip(picks, sizes):
            x, y = pts[int(f * (n - 1))]
            # Lift each spark just inside the cradle, towards the ball.
            dx, dy = BALL[0] - x, BALL[1] - y
            m = math.hypot(dx, dy) or 1.0
            x, y = x + dx / m * 3.1, y + dy / m * 3.1
            rr = r * k
            d.ellipse((x * k - rr, y * k - rr, x * k + rr, y * k + rr), fill=255)

    return fn


# ── Layers ───────────────────────────────────────────────────────────────────


def foreground_light():
    """Additive light (HDR, linear-ish) of the glyph, H x W x 3."""
    light = np.zeros((MASTER, MASTER, 3), dtype=np.float32)

    band_core = mask(draw_band(1.0))
    band_body = mask(draw_band(3.0))
    add(light, glow(band_body, [(1.5, 0.9), (4.0, 0.7), (9.0, 0.45)]), CYAN, 1.0)
    add(light, band_body, CYAN, 1.1)
    add(light, band_core, WHITE * 0.5 + CYAN * 0.5, 0.9)

    for c in (LEFT, RIGHT):
        ring = mask(draw_circle(c, RING_R, ring_w=2.1))
        core = mask(draw_circle(c, 1.7))
        add(light, glow(ring, [(1.2, 0.9), (3.5, 0.8), (8.0, 0.4)]), CYAN, 1.0)
        add(light, ring, CYAN * 0.6 + WHITE * 0.4, 1.0)
        add(light, glow(core, [(1.0, 1.0), (2.5, 0.6)]), CYAN * 0.5 + WHITE * 0.5, 1.0)
        add(light, core, WHITE, 1.0)

    sparks = mask(draw_sparks())
    add(light, glow(sparks, [(0.8, 1.2), (2.2, 0.6)]), CYAN * 0.6 + WHITE * 0.4, 1.0)
    add(light, sparks, WHITE, 0.9)

    ball = mask(draw_circle(BALL, BALL_R))
    add(light, glow(ball, [(2.0, 0.9), (5.5, 0.7), (12.0, 0.45)]), MAGENTA, 1.0)
    light += ball_light()
    return light


def tonemap(light):
    return 1.0 - np.exp(-light * 1.25)


def foreground_rgba(light):
    """Light over transparency: alpha = brightness, colour un-premultiplied."""
    c = np.clip(tonemap(light), 0, 1)
    a = np.clip(c.max(axis=2), 0, 1)
    rgb = np.where(a[..., None] > 1e-4, c / np.maximum(a[..., None], 1e-4), 0)
    out = np.dstack([np.clip(rgb, 0, 1), a])
    return Image.fromarray((out * 255 + 0.5).astype(np.uint8), "RGBA")


def background_rgb():
    """Deep space with violet and teal nebula and a few stars."""
    size = MASTER
    yy, xx = np.mgrid[0:size, 0:size].astype(np.float32) / size
    img = np.ones((size, size, 3), dtype=np.float32) * (SPACE * 1.3)

    def blob(cx, cy, r, color, gain):
        d2 = ((xx - cx) ** 2 + (yy - cy) ** 2) / (r * r)
        img[...] += np.exp(-d2)[..., None] * color[None, None, :] * gain

    blob(0.28, 0.22, 0.42, VIOLET, 0.20)
    blob(0.78, 0.80, 0.45, CYAN, 0.12)
    blob(0.50, 0.58, 0.30, MAGENTA, 0.06)
    # Vignette.
    v = np.clip(1.0 - 0.55 * (((xx - 0.5) ** 2 + (yy - 0.5) ** 2) / 0.5), 0.35, 1.0)
    img *= v[..., None]

    rng = np.random.default_rng(42)
    star = np.zeros((size, size), dtype=np.float32)
    for _ in range(34):
        x, y = rng.uniform(0.17, 0.83, 2)
        # Keep stars off the glyph.
        if 0.24 < x < 0.76 and 0.34 < y < 0.70:
            continue
        r = rng.uniform(0.0025, 0.0065) * size
        b = rng.uniform(0.35, 1.0)
        cx, cy = x * size, y * size
        x0, x1 = int(max(cx - 4 * r, 0)), int(min(cx + 4 * r, size))
        y0, y1 = int(max(cy - 4 * r, 0)), int(min(cy + 4 * r, size))
        sx, sy = np.meshgrid(np.arange(x0, x1), np.arange(y0, y1))
        star[y0:y1, x0:x1] += b * np.exp(-((sx - cx) ** 2 + (sy - cy) ** 2) / (r * r))
    img += star[..., None] * (WHITE * 0.75 + CYAN * 0.25)[None, None, :]
    img = np.clip(img, 0, 1)
    return Image.fromarray((img * 255 + 0.5).astype(np.uint8), "RGB")


def monochrome(light):
    """Themed-icon layer (API 33): the glyph's shape as white alpha."""
    a = np.clip(tonemap(light).max(axis=2) * 1.15, 0, 1)
    out = np.dstack([np.ones_like(a), np.ones_like(a), np.ones_like(a), a])
    return Image.fromarray((out * 255 + 0.5).astype(np.uint8), "RGBA")


def composite(bg, fg):
    out = bg.convert("RGBA")
    out.alpha_composite(fg)
    return out


def masked(img, shape, size):
    """Legacy icon: the central 72 of 108 dp, masked to a squircle or circle."""
    crop = img.crop((int(u(18)), int(u(18)), int(u(90)), int(u(90))))
    cs = crop.size[0]
    big = Image.new("L", (cs * 4, cs * 4), 0)
    d = ImageDraw.Draw(big)
    pad = int(cs * 4 * 0.02)
    if shape == "circle":
        d.ellipse((pad, pad, cs * 4 - pad, cs * 4 - pad), fill=255)
    else:
        d.rounded_rectangle((pad, pad, cs * 4 - pad, cs * 4 - pad), radius=int(cs * 4 * 0.22), fill=255)
    alpha = big.resize((cs, cs), Image.LANCZOS)
    crop = crop.copy()
    crop.putalpha(alpha)
    return crop.resize((size, size), Image.LANCZOS)


def save(img, path):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    img.save(path, optimize=True)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--preview", help="also write a 512 px masked preview PNG here")
    args = ap.parse_args()

    light = foreground_light()
    fg = foreground_rgba(light)
    bg = background_rgb()
    mono = monochrome(light)
    full = composite(bg, fg)

    for name, k in DENSITIES.items():
        d = os.path.join(RES, f"mipmap-{name}")
        layer = int(round(108 * k))
        legacy = int(round(48 * k))
        save(fg.resize((layer, layer), Image.LANCZOS), os.path.join(d, "ic_launcher_foreground.png"))
        save(bg.resize((layer, layer), Image.LANCZOS), os.path.join(d, "ic_launcher_background.png"))
        save(mono.resize((layer, layer), Image.LANCZOS), os.path.join(d, "ic_launcher_monochrome.png"))
        save(masked(full, "squircle", legacy), os.path.join(d, "ic_launcher.png"))
        save(masked(full, "circle", legacy), os.path.join(d, "ic_launcher_round.png"))
    print(f"wrote launcher icons under {RES}")

    if args.preview:
        sheet = Image.new("RGBA", (1024 + 96, 512), (24, 26, 40, 255))
        sheet.alpha_composite(masked(full, "circle", 512), (0, 0))
        sheet.alpha_composite(masked(full, "squircle", 256), (512 + 32, 0))
        for i, s in enumerate((96, 48)):
            sheet.alpha_composite(masked(full, "circle", s), (512 + 32 + 256 + 32, i * 128))
        mono_prev = composite(Image.new("RGB", (MASTER, MASTER), (40, 60, 52)), mono)
        sheet.alpha_composite(masked(mono_prev, "circle", 192), (512 + 32, 288))
        save(sheet, args.preview)
        print(f"wrote preview {args.preview}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
