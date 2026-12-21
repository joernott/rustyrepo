# Third-party assets of the web UI

The files in this directory are **not** covered by the BSD-3-Clause licence of
Rustyrepo. Each has its own licence, listed below. They are compiled into the
binary (`crates/rr-web/src/ui.rs`) and served below `/ui/assets/`.

## Font: Alte DIN 1451 Mittelschrift

| File | |
|---|---|
| `din1451alt.ttf` | regular |
| `din1451alt_g.ttf` | bold ("gepraegt") |
| `OFL.txt` | the licence |

Copyright (c) 2017, Peter Wiegel, www.peter-wiegel.de, with Reserved Font Name
"Alte DIN 1451". Licensed under the SIL Open Font License, Version 1.1.

The font files are the unmodified originals from `Din1451altTT.zip`. Do not
subset, convert or otherwise change them: a modified version may not use the
reserved font name. The outline of the letter "R" in `../logo.svg` is taken
from `din1451alt_g.ttf`.

## Textures of the "fancy" colour scheme

| File | |
|---|---|
| `rust-dark.webp` | page background, 1920x1080 |
| `rust-plate.webp` | plates, seamless 640x640 tile |
| `make-textures.py` | how both were derived (this script is BSD-3-Clause) |

Both are derived (cropped, paint flakes removed, darkened or brightened, made
seamless) from the photo "rust painted grunge metal background or texture with
scratches and cracks" by ArthurHidden, Magnific.com (formerly Freepik), item
9859389:
<https://www.magnific.com/free-photo/rust-painted-grunge-metal-background-texture-with-scratches-cracks_9859389.htm>

Licence: Magnific "Free licence (with attribution)". It allows use in
software and derivative works, requires the attribution **"designed by
ArthurHidden - Magnific.com"** and does not allow sublicensing the content or
offering it for download on its own. The web UI shows the attribution below
the page in the fancy scheme (`credit()` in `../app.js`). The original photo
is not part of this repository.

### Replacing the textures

The two files are referenced in one place: the variables `--tex-dark` and
`--tex-plate` at the start of the "Fancy" section of `../app.css`. To use
other textures, replace the two files (any size; the plate must tile) or
change the variables, and remove or change `credit()` in `../app.js`. If a
texture cannot be loaded, the scheme falls back to plain rust-coloured
gradients.

To build without the photo's derivatives, replace both files by images of
your own with the same names.
