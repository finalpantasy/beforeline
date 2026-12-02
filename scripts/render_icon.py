"""Regenerate the original Beforeline icon. Requires Pillow."""

from math import cos, exp, hypot, sin, tau
from pathlib import Path
from random import Random

from PIL import Image, ImageDraw, ImageFilter


SIZE = 1024
CENTER = (512, 515)
asset = Path(__file__).resolve().parents[1] / "assets/beforeline-icon.png"
random = Random(9431)
image = Image.new("RGBA", (SIZE, SIZE))
pixels = image.load()
for y in range(SIZE):
    for x in range(SIZE):
        dx, dy = (x - CENTER[0]) / SIZE, (y - CENTER[1]) / SIZE
        blue = exp(-(((dx - 0.15) / 0.45) ** 2 + ((dy + 0.27) / 0.28) ** 2))
        pink = exp(-(((dx + 0.25) / 0.4) ** 2 + ((dy - 0.27) / 0.4) ** 2))
        center = exp(-hypot(dx, dy) * 6)
        pixels[x, y] = (int(17 + blue * 22 + pink * 34 + center * 29),
                        int(12 + blue * 33 + center * 17),
                        int(34 + blue * 63 + pink * 42 + center * 44), 255)

drawing = ImageDraw.Draw(image, "RGBA")
for _ in range(175):
    x, y = random.randint(105, 924), random.randint(100, 923)
    radius = random.choice([0.8, 1.3, 1.3, 2.2, 3])
    drawing.ellipse((x-radius, y-radius, x+radius, y+radius), fill=(201, 185, 250, 100))

def orbit(radius, height, tilt, angle):
    x, y = radius * cos(angle), radius * height * sin(angle)
    return (CENTER[0] + x * cos(tilt) - y * sin(tilt), CENTER[1] + x * sin(tilt) + y * cos(tilt))

light = Image.new("RGBA", image.size)
drawing = ImageDraw.Draw(light)
for radius, height, tilt, color in [
        (240, 0.94, 0.1, (174, 140, 255, 190)), (322, 0.45, -0.43, (129, 231, 224, 215)),
        (373, 0.52, 0.51, (190, 160, 255, 150)), (406, 0.62, -0.12, (161, 126, 229, 125))]:
    drawing.line([orbit(radius, height, tilt, step * tau / 220) for step in range(221)], fill=color, width=6)
for x, y, radius, color in [(512, 515, 42, (171, 255, 242, 255)), (*orbit(322, 0.45, -0.43, 4.7), 22, (109, 237, 225, 255)), (*orbit(406, 0.62, -0.12, 0.7), 12, (213, 193, 255, 255))]:
    drawing.polygon([(x, y-radius*1.35), (x+radius*.24, y-radius*.24), (x+radius, y),
                     (x+radius*.24, y+radius*.24), (x, y+radius*1.35),
                     (x-radius*.24, y+radius*.24), (x-radius, y), (x-radius*.24, y-radius*.24)], fill=color)
image.alpha_composite(light.filter(ImageFilter.GaussianBlur(13)))
image.alpha_composite(light)
mask = Image.new("L", image.size)
ImageDraw.Draw(mask).rounded_rectangle((36, 36, 988, 988), radius=220, fill=255)
image.putalpha(mask)
image.save(asset, optimize=True)
