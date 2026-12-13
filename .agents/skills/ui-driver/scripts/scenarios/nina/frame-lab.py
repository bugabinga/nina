"""Nina Frame lab in a live dev session: tuning, objects, overlay and pick mode.

Requires `NINA_DEV=1` and the two-tab fixture (`alpha.txt` holding `A界Z`, `beta.txt`).
"""

import time

WINDOW = "Nina · Frame lab"


def control(s, row_name, button_name):
    """A button inside the named experiment row; rows repeat `+`, `-` and `Reset`."""
    row = s.resolve(role="panel", name=row_name)
    return s.act("activate", role="button", name=button_name, within=row)


def row_value(s, row_name):
    """The `current · baseline` label of an experiment row (rows also carry a status label)."""
    row = s.resolve(role="panel", name=row_name)
    values = [
        n
        for n in s.tree(role="label")
        if n["path"].startswith(row["path"] + ".") and " · baseline " in n["name"]
    ]
    (value,) = values
    return value["name"]


def run(s):
    s.step("the lab opens beside the workspace without resizing it")
    s.wait(role="window", name=WINDOW)
    # The active buffer's text is the control: nothing in the lab may change it.
    active = s.resolve(role="entry", action="focus")
    before = s.text(role="entry", name=active["name"])

    s.step("palette verdict is shown")
    s.wait(role="label", name="Sidebar · 0 automatic color substitutions")

    s.step("one value steps, reports overridden, and resets alone")
    s.wait(role="label", name="0.80 · baseline 0.80")
    control(s, "Header scale", "+")
    s.wait(role="label", name="0.85 · baseline 0.80")
    s.wait(role="label", name="Overrides active")
    control(s, "Header scale", "Reset")
    s.wait(role="label", name="0.80 · baseline 0.80")
    s.wait(role="label", name="Baseline")

    s.step("a motion constant steps, reports overridden, and resets alone")
    s.wait(role="label", name="0 ms · baseline 0 ms")
    control(s, "Motion duration", "+")
    s.wait(role="label", name="40 ms · baseline 0 ms")
    s.wait(role="label", name="Overrides active")
    control(s, "Motion duration", "Reset")
    s.wait(role="label", name="0 ms · baseline 0 ms")
    s.wait(role="label", name="Baseline")

    s.step("three values step and the whole experiment resets")
    for row in ("Header scale", "Contrast floor · base", "Motion duration"):
        control(s, row, "+")
    s.wait(role="label", name="5.0:1 · baseline 4.5:1")
    s.wait(role="label", name="40 ms · baseline 0 ms")
    s.act("activate", role="button", name="Reset experiment")
    s.wait(role="label", name="0.80 · baseline 0.80")
    s.wait(role="label", name="4.5:1 · baseline 4.5:1")
    s.wait(role="label", name="0 ms · baseline 0 ms")
    s.wait(role="label", name="Baseline")

    s.step("a presented window reports its evidence against the baseline")
    window = s.resolve(role="button", name="Editor window · focused · grid 3")
    s.act("activate", role="button", name=window["name"], path=window["path"])
    # Nvim reports cells; the pixel rectangle is always Nina's layout, and an override moves it.
    s.wait(role="label", name="Geometry · Nina layout")
    s.wait(role="label", name="Cells · reported by Nvim")
    labels = [n["name"] for n in s.tree(role="label")]
    displayed = [
        n[len("Displayed   ") :] for n in labels if n.startswith("Displayed   x ")
    ]
    baseline = [
        n[len("Baseline    ") :] for n in labels if n.startswith("Baseline    x ")
    ]
    # Exactly one pair: a label that vanished would otherwise let any comparison pass.
    s.check(
        len(displayed) == 1 and len(baseline) == 1,
        "the selected object must show exactly one displayed and one baseline rect",
        labels=labels,
    )
    s.check(
        displayed[0] == baseline[0],
        "untuned object must match its baseline",
        displayed=displayed,
        baseline=baseline,
    )

    s.step("a geometric override moves the selected object off its baseline")
    for _ in range(4):
        control(s, "Sidebar scale", "+")
    s.wait(role="label", name="1.20 · baseline 1.00")
    labels = [x["name"] for x in s.tree(role="label")]
    moved = [n[len("Displayed   ") :] for n in labels if n.startswith("Displayed   x ")]
    still = [n[len("Baseline    ") :] for n in labels if n.startswith("Baseline    x ")]
    # Exactly one of each again: a label that vanished must not let the comparison pass.
    # The baseline itself may differ from before, because a wider sidebar gives Nvim a smaller
    # grid and Nvim's own resize changes the cells every baseline is laid out from.
    s.check(
        len(moved) == 1 and len(still) == 1,
        "the selected object must keep exactly one displayed and one baseline rect",
        labels=labels,
    )
    s.check(
        moved[0] != displayed[0],
        "sidebar scale must move the selected tab card",
        before=displayed,
        after=moved,
    )
    s.act("activate", role="button", name="Reset experiment")
    for _ in range(40):
        if row_value(s, "Sidebar scale") == "1.00 · baseline 1.00":
            break
        time.sleep(0.05)
    else:
        s.fail(
            "reset experiment must restore the sidebar scale",
            value=row_value(s, "Sidebar scale"),
        )
    s.wait(role="label", name="Baseline")

    s.step("picking arms and disarms without touching the editor")
    s.act("activate", role="button", name="Pick in editor")
    s.wait(role="label", name="armed · next click selects, nothing reaches Nvim")
    s.act("activate", role="button", name="Cancel pick")
    s.wait(role="label", name="idle")
    s.check(
        s.text(role="entry", name=active["name"]) == before,
        "arming the inspector changed the editor rows",
    )


def end_session(s):
    """Entry point for the last step of a recorded session: finalize and write the capture."""
    run(s)
    s.step("ending the session from the lab finalizes the capture")
    s.act("activate", role="button", name="End session")
    s.exited()
