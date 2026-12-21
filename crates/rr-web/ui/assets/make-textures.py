#!/usr/bin/env python3
"""Derives the two textures of the "fancy" theme from the source photo.

    python3 -I make-textures.py SOURCE.jpg OUTDIR

SOURCE is "rust painted grunge metal background or texture with scratches
and cracks" by ArthurHidden (Magnific.com, item 9859389, 6000x4000). The
photo itself is not in this repository; see README.md in this directory.

  rust-dark.webp   1920x1080, darkened, paint flakes removed: page background
  rust-plate.webp  640x640 seamless tile, brighter: the plates

Needs Pillow and numpy.
"""
import sys

import numpy as np
from PIL import Image, ImageFilter

Image.MAX_IMAGE_PIXELS = None


def no_flakes(img, radius, gain):
    """Replaces everything clearly brighter than its surroundings (paint
    flakes and their cracked rims) by the local tone plus some grain."""
    a = np.asarray(img, dtype=np.float32)
    w = np.array([0.299, 0.587, 0.114], dtype=np.float32)
    local_img = img.filter(ImageFilter.MedianFilter(9)).filter(ImageFilter.GaussianBlur(radius))
    local = np.asarray(local_img, dtype=np.float32)
    # The local tone itself must not contain the flakes: clamp and blur again.
    base = np.minimum(a, local * 1.05)
    base_img = Image.fromarray(np.clip(base, 0, 255).astype(np.uint8)).filter(ImageFilter.GaussianBlur(radius))
    local = np.asarray(base_img, dtype=np.float32)
    mask = ((a @ w) > (local @ w) * gain + 6).astype(np.uint8) * 255
    m = Image.fromarray(mask).filter(ImageFilter.MaxFilter(9)).filter(ImageFilter.GaussianBlur(3))
    over = (np.asarray(m, dtype=np.float32) / 255.0)[..., None]
    # Grain for the patched areas: rust texture from a shifted copy.
    grain = np.roll(base - local, (37, 53), axis=(0, 1))
    return a * (1 - over) + (local + grain) * over


def flatten(a, img_size, radius):
    """Removes large light/dark areas so a tile does not show as a pattern."""
    im = Image.fromarray(np.clip(a, 0, 255).astype(np.uint8))
    low = np.asarray(im.filter(ImageFilter.GaussianBlur(radius)), dtype=np.float32)
    mean = low.mean(axis=(0, 1), keepdims=True)
    return a - low + mean


def seamless(a, n, o):
    """Cross-fades an (n+o)x(n+o) crop into an nxn tile that repeats."""
    ramp = np.linspace(0, 1, o, dtype=np.float32)
    t = a[: n + o, : n + o].copy()
    t[:, :o] = t[:, :o] * ramp[None, :, None] + t[:, n : n + o] * (1 - ramp[None, :, None])
    t = t[:, :n]
    t[:o, :] = t[:o, :] * ramp[:, None, None] + t[n : n + o, :] * (1 - ramp[:, None, None])
    return t[:n]


def tone(a, gain, sat, tint=(1.0, 1.0, 1.0)):
    luma = (a @ np.array([0.299, 0.587, 0.114], dtype=np.float32))[..., None]
    a = luma + (a - luma) * sat
    return np.clip(a * gain * np.array(tint, dtype=np.float32), 0, 255)


def save(a, path, quality):
    Image.fromarray(a.astype(np.uint8)).save(path, "WEBP", quality=quality, method=6)


def main():
    src, out = sys.argv[1], sys.argv[2]
    photo = Image.open(src).convert("RGB")

    # Background: the dark rust in the middle of the photo.
    bg = photo.crop((1950, 1000, 1950 + 2400, 1000 + 1350)).resize((1920, 1080), Image.LANCZOS)
    a = no_flakes(bg, 20, 1.22)
    a = tone(a, 0.50, 0.9)
    # Slight vignette: darker towards the edges.
    y, x = np.mgrid[0:1080, 0:1920].astype(np.float32)
    d = np.sqrt(((x - 960) / 960) ** 2 + ((y - 540) / 540) ** 2)
    a = a * (1 - 0.22 * np.clip(d, 0, 1.2) ** 2)[..., None]
    save(np.clip(a, 0, 255), f"{out}/rust-dark.webp", 72)

    # Plates: the same rust from the left of the photo, brighter and warmer.
    p = photo.crop((300, 700, 300 + 1536, 700 + 1536)).resize((768, 768), Image.LANCZOS)
    a = no_flakes(p, 14, 1.22)
    a = flatten(a, 768, 40)
    a = seamless(a, 640, 128)
    a = tone(a, 1.02, 0.95, (1.06, 1.0, 0.92))
    save(a, f"{out}/rust-plate.webp", 68)


if __name__ == "__main__":
    main()
