"""Pixel oracles for the synthetic Weston fixture, independent of AT-SPI results.

Regions are relative to the fixture window, not native node bounds. OCR is for
visible English copy; color/geometry checks cover outcomes text cannot identify.
Only fixed claim names cross the report boundary, never images or OCR output.
"""

import argparse
import json
import os
import re
import subprocess as sp
from pathlib import Path


class VisualFailure(Exception):
    pass


def require(condition, claim):
    if not condition:
        raise VisualFailure(claim)


def rgb(hex_color):
    return bytes.fromhex(hex_color)


class Frame:
    def __init__(self, path, size):
        self.path = path
        self.width, self.height = size
        geometry = command(
            "magick", "-regard-warnings", path, "-format", "%wx%h", "info:"
        )
        require(
            geometry == f"{self.width}x{self.height}".encode(),
            "wrong Weston frame dimensions",
        )
        # Decode the entire frame; header dimensions alone miss truncated captures.
        self.pixels = command(
            "magick", "-regard-warnings", path, "-alpha", "off", "-depth", "8", "rgb:-"
        )
        require(
            len(self.pixels) == self.width * self.height * 3, "incomplete Weston frame"
        )

    def locate(self, color, width):
        """Find the topmost horizontal run of a fixture anchor color."""
        start = 0
        needle = rgb(color) * width
        while (at := self.pixels.find(needle, start)) >= 0:
            y, x = divmod(at // 3, self.width)
            if at % 3 == 0 and x + width <= self.width:
                return x, y
            start = at + 1
        return None

    def count(self, rect, color, tolerance=0):
        x, y, w, h = rect
        require(
            0 <= x <= self.width - w and 0 <= y <= self.height - h,
            "expected region clipped",
        )
        pixel = rgb(color)
        total = 0
        for row in range(y, y + h):
            at = (row * self.width + x) * 3
            for i in range(at, at + w * 3, 3):
                sample = self.pixels[i : i + 3]
                total += (
                    sample == pixel
                    if not tolerance
                    else all(abs(a - b) <= tolerance for a, b in zip(sample, pixel))
                )
        return total

    def same_desktop(self, other):
        # Includes both former window interiors; excludes the clock and pointer.
        for y in range(250, 950):
            at = (y * self.width + 230) * 3
            end = at + 1460 * 3
            # Weston fade/compositing can slightly shift wallpaper channels.
            if any(
                abs(a - b) > 8
                for a, b in zip(self.pixels[at:end], other.pixels[at:end])
            ):
                return False
        return True

    def ocr(self, rect, *, line=True):
        x, y, w, h = rect
        require(
            0 <= x <= self.width - w and 0 <= y <= self.height - h,
            "expected text clipped",
        )
        crop = command(
            "magick",
            self.path,
            "-crop",
            f"{w}x{h}+{x}+{y}",
            "+repage",
            "-colorspace",
            "gray",
            "-auto-level",
            "-resize",
            "300%",
            "-negate",
            "-bordercolor",
            "white",
            "-border",
            "12",
            "png:-",
        )
        text = command(
            "tesseract",
            "stdin",
            "stdout",
            "--psm",
            "7" if line else "11",
            "-l",
            "eng",
            data=crop,
        )
        return " ".join(text.decode().lower().split())


def command(*args, data=None):
    return sp.run(
        args,
        input=data,
        stdout=sp.PIPE,
        stderr=sp.DEVNULL,
        check=True,
        timeout=15,
        env=dict(os.environ, OMP_THREAD_LIMIT="1"),
    ).stdout


def area(origin, x, y, w, h):
    return origin[0] + x, origin[1] + y, w, h


def workspace_origin(frame, mode):
    if mode != "inspector":
        return 0, 0
    origin = frame.locate("16181d", 255)
    require(origin is not None, "workspace sidebar is not visible")
    return origin


def selection(frame, mode, tab, *, labels=False, styled=False):
    origin = workspace_origin(frame, mode)
    high = mode == "contrast"
    # Solid right-hand swatches exclude lettering and previews. Each tab's
    # ordinal has its own swatch, including the two identically named beta tabs.
    selected, inactive = ("002050", "000000") if high else ("34465f", "bad6d3")
    for i, name in enumerate(("alpha.txt", "beta.txt", "beta.txt"), 1):
        y = 150 + (i - 1) * 162
        rect = area(origin, 206, y + 22, 32, 5)
        require(
            frame.count(rect, selected if i == tab else inactive, tolerance=3) >= 145,
            "wrong selected tab card",
        )
        if labels:
            require(
                name in frame.ocr(area(origin, 12, y, 122, 22)),
                "tab card label missing",
            )
    for i, y in enumerate((552, 574), 1):
        rect = area(origin, 206, y + 7, 32, 5)
        require(
            frame.count(rect, selected if i == min(tab, 2) else inactive, tolerance=3)
            >= 145,
            "wrong selected buffer row",
        )
    if labels:
        require(
            "buffers" in frame.ocr(area(origin, 8, 530, 80, 20)),
            "buffer list heading missing",
        )
        for name, y in (("alpha.txt", 552), ("beta.txt", 574)):
            require(
                name in frame.ocr(area(origin, 34, y, 113, 22)),
                "buffer row label missing",
            )
    if tab != 1:
        require(
            "beta" in frame.ocr(area(origin, 259, 1, 120, 20)),
            "beta editor content missing",
        )
        return
    require(
        "second" in frame.ocr(area(origin, 259, 24, 120, 19)),
        "alpha editor content missing",
    )
    if styled:
        # First row: A, two cells of wide glyph ink/paper, then the separately
        # styled Z. The cyan in Z is glyph ink; its yellow decoration is separate.
        for x, w, paper, ink in (
            (269, 18, "122334", "12ab34"),
            (287, 9, "213243", "abcdef"),
        ):
            rect = area(origin, x, 0, w, 22)
            require(
                frame.count(rect, "002050" if high else paper) >= w * 10,
                "wrong alpha cell paper",
            )
            require(
                frame.count(rect, "00ffff" if high else ink) >= 8,
                "wrong alpha glyph ink",
            )


def external(frame):
    require(
        "external window" in frame.ocr((2, 1, 170, 28)), "external window title missing"
    )
    require(
        "external grid" in frame.ocr((0, 30, 123, 22)),
        "external editor content missing",
    )
    require(
        "line two" in frame.ocr((0, 52, 100, 22)), "external editor second line missing"
    )


def lab_origin(frame):
    badge = frame.locate("c8f487", 80)
    require(badge is not None, "frame lab badge missing")
    return badge[0] - 20, badge[1] - 20


def lab(frame, phase):
    origin = lab_origin(frame)
    require(
        "frame lab" in frame.ocr(area(origin, 113, 20, 145, 32)),
        "live frame lab title missing",
    )
    if phase == "baseline":
        require(
            "0 automatic color substitutions"
            in frame.ocr(area(origin, 18, 106, 305, 27)),
            "live palette verdict missing",
        )
    elif phase == "override":
        # The overlay retains the original x edge while the editor actually moves
        # to its wider sidebar's edge. The lab labels alone cannot prove that move.
        editor = workspace_origin(frame, "inspector")
        require(
            "beta.txt" in frame.ocr(area(editor, 311, 749, 100, 21)),
            "override did not move editor content",
        )
        require(
            frame.count(area(editor, 260, 4, 2, 100), "8fe33b", tolerance=4) >= 70,
            "baseline overlay edge missing",
        )
    elif phase == "armed":
        text = frame.ocr(area(origin, 103, 547, 435, 37))
        require(
            "cancel pick" in text and "armed" in text, "pick mode did not visibly arm"
        )
    elif phase == "idle":
        text = frame.ocr(area(origin, 103, 547, 180, 37))
        require(
            "pick in editor" in text and "idle" in text,
            "pick mode did not visibly disarm",
        )
        selection(frame, "inspector", 2)


def replay(frame, phase):
    origin = lab_origin(frame)
    require(
        "replay" in frame.ocr(area(origin, 112, 18, 240, 33)), "replay title missing"
    )
    upper = frame.ocr(area(origin, 18, 326, 600, 66), line=False)
    counter = frame.ocr(area(origin, 72, 85, 145, 32))
    match = re.search(r"step\s*(\d+)\s*/", counter)
    require(match is not None, "replay step counter missing")
    step = int(match[1])
    diagram = frame.count(area(origin, 145, 612, 350, 217), "457259")
    if phase == "empty":
        require(step == 0 and "no input yet" in upper, "replay did not visibly rewind")
        require(
            diagram == 0
            and "before the first flush" in frame.ocr(area(origin, 18, 566, 200, 30)),
            "replay empty state missing",
        )
    elif phase == "received":
        require(
            "awaiting flush" in upper and "published frame" not in upper,
            "received step not visibly awaiting flush",
        )
    elif phase == "flush":
        require(
            "published frame" in upper and "awaiting flush" not in upper,
            "flush did not visibly publish",
        )
    elif phase == "published":
        require(step > 0 and diagram > 500, "published editor geometry missing")
    elif phase == "retained":
        lower = frame.ocr(area(origin, 18, 827, 595, 120), line=False)
        require(
            "retained frame, not yet published" in upper
            and "tuning sidebar 1.37" in lower,
            "retained tuning state not shown as unpublished",
        )
        require(
            frame.count(area(origin, 145, 612, 350, 217), "273335") > 500,
            "retained editor geometry missing",
        )
    return step


STEP_MISMATCH = "visible replay step disagrees with AT-SPI"


def verify_case(case, mode, frame, desktop, native_step, observations=None):
    scenario, variant = case.split(":")
    if scenario == "generic/actionable-controls":
        selection(frame("controls"), mode, 3, labels=True)
    elif scenario == "nina/accessibility":
        selection(frame("initial"), mode, 3)
        selection(frame("alpha"), mode, 1, styled=True)
        selection(frame("beta"), mode, 3)
        selection(frame("first-beta"), mode, 2)
    elif scenario == "nina/external-window":
        external(frame("visible"))
        selection(frame("closed"), mode, 3)
        selection(frame("restored"), mode, 1, styled=True)
    elif scenario == "nina/frame-lab":
        for phase in ("baseline", "override", "armed", "idle"):
            lab(frame(phase), phase)
        if variant == "end_session":
            require(
                frame("ended").same_desktop(desktop()),
                "desktop not visually restored after session exit",
            )
    elif scenario == "nina/frame-lab-replay":

        def replay_at(phase):
            observed = replay(frame(phase), phase)
            native = native_step(phase)
            if observations is not None:
                observations.append([variant, phase, native, observed])
            require(observed == native, STEP_MISMATCH)
            return observed

        for phase in ("empty", "published"):
            replay_at(phase)
        if variant == "split":
            before = replay_at("received")
            after = replay_at("flush")
            require(
                after == before + 1, "visible replay step did not advance once at flush"
            )
        elif variant == "retained":
            replay_at("retained")
    else:
        raise VisualFailure("no visual contract for native scenario")


def failure(check):
    try:
        check()
    except VisualFailure as exc:
        return str(exc)
    except (OSError, sp.SubprocessError, UnicodeError):
        return "cannot read frame or run ImageMagick/Tesseract"
    return None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "mode", choices=("workspace", "contrast", "inspector", "external")
    )
    parser.add_argument("directory", type=Path)
    parser.add_argument("representative")
    parser.add_argument("size")
    parser.add_argument("cases", nargs="+")
    args = parser.parse_args()
    mode, directory = args.mode, args.directory
    size = tuple(map(int, args.size.split("x")))
    controls = []
    observations = []

    def desktop():
        return Frame(directory / "desktop.png", size)

    def check_case(case):
        prefix = case.replace("/", "-").replace(":", "--")

        def load(phase):
            return Frame(directory / f"{prefix}--{phase}.png", size)

        def native_step(phase):
            value = (
                (directory / f"{prefix}--{phase}.step")
                .read_text(encoding="ascii")
                .strip()
            )
            require(re.fullmatch(r"[0-9]{1,9}", value), "malformed native replay step")
            return int(value)

        defect = failure(
            lambda: verify_case(case, mode, load, desktop, native_step, observations)
        )
        if defect is not None:
            return defect
        # Substitute genuine, correctly sized nonblank frames, not native
        # results. Check the precise rejection so a missing tool/file can't pass.
        swaps = {
            "nina/accessibility": ("first-beta", "beta", "wrong selected tab card"),
            "nina/frame-lab:run": (
                "override",
                "baseline",
                "override did not move editor content",
            ),
            "nina/frame-lab-replay:split": (
                "received",
                "flush",
                "received step not visibly awaiting flush",
            ),
            "nina/external-window": (
                "visible",
                "closed",
                "external window title missing",
            ),
        }
        if swap := swaps.get(case, swaps.get(case.split(":")[0])):
            target, source, expected = swap
            rejected = failure(
                lambda: verify_case(
                    case,
                    mode,
                    lambda phase: load(source if phase == target else phase),
                    desktop,
                    native_step,
                )
            )
            if rejected == expected:
                controls.append([case, f"{source} instead of {target}", rejected])
            else:
                return f"visual negative control did not reject {target} substitution as expected"
        if case == "nina/frame-lab-replay:split":
            # Keep both rendered phases and their relative advancement intact.
            # Substitute the adjacent step's real native counter for the received step.
            rejected = failure(
                lambda: verify_case(
                    case,
                    mode,
                    load,
                    desktop,
                    lambda phase: native_step(
                        "flush" if phase == "received" else phase
                    ),
                )
            )
            if rejected == STEP_MISMATCH:
                controls.append([case, "adjacent native step", rejected])
            else:
                return (
                    "visual negative control did not reject mismatched replay counter"
                )
        return None

    def representative():
        frame = Frame(directory / args.representative, size)
        if mode == "inspector":
            lab(frame, "idle")
        elif mode == "external":
            external(frame)
        else:
            selection(frame, mode, 2)

    cases = {case: check_case(case) for case in args.cases}
    print(
        json.dumps(
            {
                "cases": cases,
                "frame": failure(representative),
                "controls": controls,
                "steps": observations,
            }
        )
    )


if __name__ == "__main__":
    main()
