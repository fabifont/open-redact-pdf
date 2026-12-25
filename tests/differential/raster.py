"""Grey page images, read and compared with the standard library alone.

Pages compared here are nearly always identical outside one word, so every
comparison skips equal rows as whole byte strings and looks at single
pixels only where two rows differ.
"""

import re

_PGM_HEADER = re.compile(rb"P5\s+(?:#[^\n]*\n\s*)*(\d+)\s+(?:#[^\n]*\n\s*)*(\d+)\s+(\d+)\s")


class Image:
    """An 8-bit grey image, row 0 at the top."""

    __slots__ = ("width", "height", "pixels")

    def __init__(self, width, height, pixels):
        if len(pixels) != width * height:
            raise ValueError(f"{len(pixels)} bytes for a {width}x{height} image")
        self.width = width
        self.height = height
        self.pixels = pixels

    @property
    def size(self):
        return self.width, self.height

    def row(self, y):
        return self.pixels[y * self.width : (y + 1) * self.width]


def parse_pgm(data):
    match = _PGM_HEADER.match(data)
    if match is None or int(match[3]) != 255:
        raise ValueError("not an 8-bit binary PGM")
    width, height = int(match[1]), int(match[2])
    return Image(width, height, data[match.end() : match.end() + width * height])


def differing(left, right, threshold):
    """The set of (x, y) where two images of one size differ visibly."""
    if left.size != right.size:
        raise ValueError(f"cannot compare {left.size} with {right.size}")
    points = set()
    for y in range(left.height):
        a, b = left.row(y), right.row(y)
        if a == b:
            continue
        points.update((x, y) for x, (p, q) in enumerate(zip(a, b)) if abs(p - q) > threshold)
    return points


def inside(points, box):
    """The points within a pixel box (x0, y0, x1, y1), upper edges excluded."""
    x0, y0, x1, y1 = box
    return {(x, y) for x, y in points if x0 <= x < x1 and y0 <= y < y1}


def dilated(points):
    """The points and their eight neighbours."""
    steps = (-1, 0, 1)
    return {(x + dx, y + dy) for x, y in points for dx in steps for dy in steps}


def components(points, seeds):
    """The connected groups of `points` that hold a seed, corners included."""
    left = set(points)
    groups = []
    for seed in seeds:
        if seed not in left:
            continue
        left.remove(seed)
        group, open_ends = {seed}, [seed]
        while open_ends:
            near = dilated([open_ends.pop()]) & left
            left -= near
            group |= near
            open_ends.extend(near)
        groups.append(group)
    return groups


def spread(image, box):
    """The largest difference in grey between two pixels of a box."""
    x0, y0 = max(box[0], 0), max(box[1], 0)
    rows = [image.row(y)[x0 : box[2]] for y in range(y0, min(box[3], image.height))]
    values = set().union(*rows)
    return max(values) - min(values) if values else 0


def bounds(points):
    """The smallest pixel box around the points, or None for no points."""
    if not points:
        return None
    xs, ys = [x for x, _ in points], [y for _, y in points]
    return min(xs), min(ys), max(xs) + 1, max(ys) + 1


def dark_share(image, box, level):
    """Share of the pixels in a box that are darker than `level`."""
    x0, y0 = max(box[0], 0), max(box[1], 0)
    x1, y1 = min(box[2], image.width), min(box[3], image.height)
    if x0 >= x1 or y0 >= y1:
        return 0.0
    dark = sum(1 for y in range(y0, y1) for value in image.row(y)[x0:x1] if value < level)
    return dark / ((x1 - x0) * (y1 - y0))
