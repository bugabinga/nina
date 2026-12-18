"""Nina Frame lab in a live dev session: tuning, objects, overlay and pick mode.

Requires `NINA_DEV=1` and the three-tab fixture (`alpha.txt` holding `A界Z`, two views of `beta.txt`).
"""

import time

from native_frame import checkpoint

WINDOW = "Nina · Frame lab"


def control(s, row_name, button_name):
    """A button inside the named experiment row; rows repeat `+`, `-` and `Reset`."""
    return s.act(
        "activate",
        role="button",
        name=button_name,
        within={"role": "panel", "name": row_name},
    )


def check_override(s, row, baseline, changed):
    s.wait(role="label", name=baseline)
    control(s, row, "+")
    s.wait(role="label", name=changed)
    s.wait(role="label", name="Overrides active")
    control(s, row, "Reset")
    s.wait(role="label", name=baseline)
    s.wait(role="label", name="Baseline")


def object_rects(s):
    labels = [n["name"] for n in s.tree(role="label")]
    displayed = [
        n.removeprefix("Displayed   ") for n in labels if n.startswith("Displayed   x ")
    ]
    baseline = [
        n.removeprefix("Baseline    ") for n in labels if n.startswith("Baseline    x ")
    ]
    s.check(
        len(displayed) == 1 and len(baseline) == 1,
        "the selected object must show exactly one displayed and one baseline rect",
        labels=labels,
    )
    return displayed[0], baseline[0]


def run(s):
    s.step("the lab opens beside the workspace without resizing it")
    s.wait(role="window", name=WINDOW)
    # The active buffer's text is the control: nothing in the lab may change it.
    # The command surface can also expose a focusable entry.
    active = s.wait(role="item", name="beta.txt", state="selected")
    s.resolve(role="entry", name=active["name"], action="focus", timeout=8)
    before = s.text(role="entry", name=active["name"])

    s.step("palette verdict is shown")
    s.wait(role="label", name="Sidebar · 0 automatic color substitutions")
    checkpoint("baseline")

    s.step("one value steps, reports overridden, and resets alone")
    check_override(s, "Header scale", "0.80 · baseline 0.80", "0.85 · baseline 0.80")

    s.step("a motion constant steps, reports overridden, and resets alone")
    check_override(
        s, "Completion fade", "0 ms · baseline 0 ms", "40 ms · baseline 0 ms"
    )

    s.step("three values step and the whole experiment resets")
    for row in ("Header scale", "Contrast floor · base", "Completion fade"):
        control(s, row, "+")
    s.wait(role="label", name="5.0:1 · baseline 4.5:1")
    s.wait(role="label", name="40 ms · baseline 0 ms")
    s.act("activate", role="button", name="Reset experiment")
    s.wait(role="label", name="0.80 · baseline 0.80")
    s.wait(role="label", name="4.5:1 · baseline 4.5:1")
    s.wait(role="label", name="0 ms · baseline 0 ms")
    s.wait(role="label", name="Baseline")

    s.step("a presented window reports its evidence against the baseline")
    s.act("activate", role="button", name="Editor window · focused · grid 3")
    # Nvim reports cells; the pixel rectangle is always Nina's layout, and an override moves it.
    s.wait(role="label", name="Geometry · Nina layout")
    s.wait(role="label", name="Cells · reported by Nvim")
    displayed, baseline = object_rects(s)
    s.check(
        displayed == baseline,
        "untuned object must match its baseline",
        displayed=displayed,
        baseline=baseline,
    )

    s.step("a geometric override moves the selected object off its baseline")
    for _ in range(4):
        control(s, "Sidebar scale", "+")
    s.wait(role="label", name="1.20 · baseline 1.00")
    # A sidebar resize can change the grid, so the baseline itself may also move.
    moved, _ = object_rects(s)
    s.check(
        moved != displayed,
        "sidebar scale must move the selected editor window",
        before=displayed,
        after=moved,
    )
    checkpoint("override")
    s.act("activate", role="button", name="Reset experiment")
    for _ in range(40):
        tree = s.tree()
        row = s.select(tree, role="panel", name="Sidebar scale")
        values = [
            n["name"]
            for n in tree
            if n["role"] == "label"
            and n["path"].startswith(row["path"] + ".")
            and " · baseline " in n["name"]
        ]
        s.check(len(values) == 1, "expected one sidebar scale value", values=values)
        if values[0] == "1.00 · baseline 1.00":
            break
        time.sleep(0.05)
    else:
        s.fail("reset experiment must restore the sidebar scale", values=values)
    s.wait(role="label", name="Baseline")

    s.step("picking arms and disarms without touching the editor")
    s.act("activate", role="button", name="Pick in editor")
    s.wait(role="label", name="armed · next click selects, nothing reaches Nvim")
    checkpoint("armed")
    s.act("activate", role="button", name="Cancel pick")
    s.wait(role="label", name="idle")
    s.check(
        s.text(role="entry", name=active["name"]) == before,
        "arming the inspector changed the editor rows",
    )
    checkpoint("idle")


def end_session(s):
    """Entry point for the last step of a recorded session: finalize and write the capture."""
    run(s)
    s.step("ending the session from the lab finalizes the capture")
    s.act("activate", role="button", name="End session")
    s.exited()
    checkpoint("ended")
