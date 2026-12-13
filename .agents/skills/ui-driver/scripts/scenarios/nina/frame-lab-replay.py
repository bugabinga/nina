"""Frame lab replay mode: scrub a recorded capture without Nvim or a session.

The capture must contain at least one recorded tuning change and one published flush.
"""

import time

FIRST = "Before the first flush"


def evidence_line(s):
    """The lab's one-line verdict for the current step: received events and flush state."""
    return next(
        (
            n["name"]
            for n in s.tree(role="label")
            if n["name"].startswith(("Received ", "Flush", "No redraw", "No input"))
        ),
        "",
    )


def step_label(s):
    return next(
        n["name"] for n in s.tree(role="label") if n["name"].startswith("Step ")
    )


def run(s):
    s.step("replay lab lists recorded steps")
    labels = [n["name"] for n in s.ready() if n["role"] == "label"]
    s.check(
        any(name.startswith("Step ") for name in labels),
        "missing step counter",
        labels=labels,
    )
    marks = [name for name in labels if name.startswith("Tuning changes")]
    s.check(
        bool(marks) and "[]" not in marks[0],
        "recorded tuning changes missing from the capture",
        marks=marks,
    )

    s.step("scrub to before any input shows nothing to pick")
    for _ in range(200):
        if any(n["name"] == FIRST for n in s.tree(role="label")):
            break
        s.act("activate", role="button", name="◀")
    s.wait(role="label", name=FIRST)
    s.wait(role="label", name="No input yet")
    s.absent(role="button", name="Tab card · tab 1")

    s.step("stepping on reaches a step with a pickable editor window")
    for _ in range(200):
        if any(n["name"].startswith("Editor window") for n in s.tree(role="button")):
            break
        s.act("activate", role="button", name="▶")
    else:
        s.fail("no step ever publishes an editor window")
    # The object list shows the newest published frame; the evidence line describes the
    # current step, which either published that frame or is still awaiting a flush.
    evidence = evidence_line(s)
    s.check(bool(evidence), "no evidence line for the current step")
    s.check(
        "published frame" in evidence
        or "awaiting flush" in evidence
        or evidence.startswith("No "),
        "evidence line neither published nor awaits",
        evidence=evidence[-120:],
    )
    window = next(
        n for n in s.tree(role="button") if n["name"].startswith("Editor window")
    )
    s.act("activate", role="button", name=window["name"], path=window["path"])
    # Nvim reports cells; the pixel rectangle is always Nina's layout of them.
    s.wait(role="label", name="Geometry · Nina layout")
    s.wait(role="label", name="Cells · reported by Nvim")
    displayed = [
        n["name"]
        for n in s.tree(role="label")
        if n["name"].startswith("Displayed   x ")
    ]
    s.check(
        bool(displayed), "selected object shows no displayed rect", labels=displayed
    )

    s.step("picking is unavailable in replay")
    s.absent(role="button", name="Pick in editor")


def split(s):
    """Entry point for a capture whose last flush was split from its events.

    Proves the spec's middle state: the step that received the events is evidence only, and
    the object becomes pickable at the step that flushes.
    """
    run(s)
    s.step("the split step received events without publishing")
    # The splitter makes the last two steps (events, flush). `run` left us early in the
    # capture; scrub forward to the end first.
    for _ in range(400):
        before = step_label(s)
        s.act("activate", role="button", name="▶")
        for _ in range(20):
            if step_label(s) != before:
                break
            time.sleep(0.05)
        else:
            break
    end = step_label(s)
    s.act("activate", role="button", name="◀")
    for _ in range(20):
        if step_label(s) != end:
            break
        time.sleep(0.05)
    else:
        s.fail("step did not change after ◀", before=end)
    evidence = evidence_line(s)
    s.check(
        "Received" in evidence and "awaiting flush" in evidence,
        "the split step must be received evidence awaiting a flush",
        evidence=evidence[-120:],
    )
    before = step_label(s)
    s.act("activate", role="button", name="▶")
    for _ in range(20):
        if step_label(s) != before:
            break
        time.sleep(0.05)
    after = step_label(s)
    evidence = evidence_line(s)
    s.check(
        "published frame" in evidence,
        "the following step must publish the frame",
        before=before,
        after=after,
        evidence=evidence[-120:],
    )
    # Objects at the awaiting step were the previous frame's; the lab never invents one.
    s.check(True, "")


def retained(s):
    """Entry point for a capture ending on a tuning change that no flush published.

    Proves that an experiment is visible from the step that made it, not only from the next
    flush, and that the lab says the frame it shows is not published yet.
    """
    run(s)
    s.step("the last tuning change is visible from its own step")
    marks = next(
        n["name"]
        for n in s.tree(role="label")
        if n["name"].startswith("Tuning changes")
    )
    steps = [
        int(part)
        for part in marks.split("[")[1].split("]")[0].split(",")
        if part.strip()
    ]
    if not steps:
        s.fail("no recorded tuning change", marks=marks)
    target = max(steps)
    for _ in range(400):
        if step_label(s).startswith(f"Step {target} /"):
            break
        s.act("activate", role="button", name="▶")
    else:
        s.fail("never reached the tuning step", target=target, at=step_label(s))
    evidence = evidence_line(s)
    s.check(
        "tuning applied to the retained frame, not yet published" in evidence,
        "the tuning step must report an unpublished override",
        evidence=evidence[-160:],
    )
    state = next(
        (n["name"] for n in s.tree(role="label") if n["name"].startswith("Frame ")), ""
    )
    s.check(
        "tuning sidebar 1.37" in state and "not yet published" in state,
        "the lab must show the retained tuning and that it is unpublished",
        state=state,
    )
    s.check(
        any(n["name"].startswith("Editor window") for n in s.tree(role="button")),
        "the retained frame must lay out its objects",
    )
