"""Draws assets/icon.ico: a dark rounded tile with a note page (folded corner, text lines).

Run from the crate root: python assets/make_icon.py (needs Pillow). The .ico is committed,
so this only needs running again to change the design. It also writes icon.png (256 px: the
macOS menu bar icon, embedded by main.rs) and icon-1024.png (the source of the macOS app
icon, which the release workflow turns into an .icns).
"""
from PIL import Image, ImageDraw

S = 1024  # drawn big, then scaled down to each icon size


def draw():
    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    # dark rounded tile, the app's background colour
    d.rounded_rectangle([40, 40, S - 40, S - 40], radius=200, fill=(39, 40, 34, 255))
    # the page: warm off-white, top right corner folded over
    l, t, r, b, fold = 230, 160, 794, 864, 190
    page = (236, 230, 214, 255)
    d.rounded_rectangle([l, t, r, b], radius=56, fill=page)
    # cut the corner off, then draw the fold as a darker triangle
    d.polygon([(r - fold, t - 2), (r + 2, t - 2), (r + 2, t + fold)], fill=(39, 40, 34, 255))
    d.polygon([(r - fold, t), (r - fold, t + fold), (r, t + fold)], fill=(196, 188, 166, 255))
    # text lines: an amber heading, then grey body lines of varying length
    x0, y = l + 80, t + 250
    d.rounded_rectangle([x0, y - 120, x0 + 250, y - 70], radius=25, fill=(230, 160, 40, 255))
    for w in (400, 340, 400, 230):
        d.rounded_rectangle([x0, y, x0 + w, y + 46], radius=23, fill=(120, 118, 108, 255))
        y += 100
    return img


if __name__ == "__main__":
    big = draw()
    sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
    big.save("assets/icon.ico", sizes=[(s, s) for s in sizes])
    big.resize((256, 256), Image.LANCZOS).save("assets/icon.png")
    big.save("assets/icon-1024.png")
