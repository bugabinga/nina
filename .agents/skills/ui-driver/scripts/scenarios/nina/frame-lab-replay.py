"""Frame lab replay mode: scrub a recorded capture without Nvim or a session.

The capture must contain at least one recorded tuning change and one published flush.
"""

import time

from native_frame import checkpoint

FIRST = "Before the first flush"


def label(tree, prefix):
    return next(
        (
            n["name"]
            for n in tree
            if n["role"] == "label" and n["name"].startswith(prefix)
        ),
        "",
    )


def editor_window(tree):
    for node in tree:
        if node["role"] == "button" and node["name"].startswith("Editor window"):
            return node
    return None


def evidence_line(tree):
    return label(tree, ("Received ", "Flush", "No redraw", "No input"))


def step_count(tree):
    return int(label(tree, "Step ").split()[3])


def replay_checkpoint(phase, tree):
    # Persist only the numeric AT-SPI observation, never the label or capture text.
    checkpoint(phase, replay_step=int(label(tree, "Step ").split()[1]))


def run(s):
    s.step("replay lab lists recorded steps")
    tree = s.ready()
    # Bus registration can precede the first paint.
    deadline = time.monotonic() + 10
    while not label(tree, "Step "):
        if time.monotonic() >= deadline:
            s.fail("the replay lab never showed its step counter")
        time.sleep(0.05)
        tree = s.tree()
    marks = label(tree, "Tuning changes")
    s.check(
        bool(marks) and "[]" not in marks,
        "recorded tuning changes missing from the capture",
        marks=marks,
    )

    s.step("scrub to before any input shows nothing to pick")
    total = step_count(tree)
    for _ in range(total):
        before = label(tree, "Step ")
        if before.startswith("Step 0 /"):
            break
        tree = advance(s, tree, "◀")
        if not tree:
            s.fail("replay did not rewind", at=before)
    s.check(label(tree, "Step ").startswith("Step 0 /"), "not at the start")
    s.wait(role="label", name=FIRST)
    s.wait(role="label", name="No input yet")
    s.absent(role="button", name="Tab card · tab 1")
    replay_checkpoint("empty", tree)

    s.step("stepping on reaches a step with a pickable editor window")
    for _ in range(total):
        before = label(tree, "Step ")
        tree = advance(s, tree)
        if not tree:
            s.fail("replay did not advance", at=before)
        window = editor_window(tree)
        if window:
            break
    else:
        s.fail("no step ever publishes an editor window")
    # The object list shows the newest published frame; the evidence line describes the
    # current step, which either published that frame or is still awaiting a flush.
    evidence = evidence_line(tree)
    s.check(bool(evidence), "no evidence line for the current step")
    s.check(
        "published frame" in evidence
        or "awaiting flush" in evidence
        or evidence.startswith("No "),
        "evidence line neither published nor awaits",
        evidence=evidence[-120:],
    )
    s.act("activate", role="button", name=window["name"], path=window["path"])
    # Nvim reports cells; the pixel rectangle is always Nina's layout of them.
    s.wait(role="label", name="Geometry · Nina layout")
    s.wait(role="label", name="Cells · reported by Nvim")
    tree = s.tree(role="label")
    displayed = [
        n["name"]
        for n in tree
        if n["name"].startswith("Displayed   x ")
    ]
    s.check(
        bool(displayed), "selected object shows no displayed rect", labels=displayed
    )

    s.step("picking is unavailable in replay")
    s.absent(role="button", name="Pick in editor")
    replay_checkpoint("published", tree)


def advance(s, tree, button="▶"):
    """Return the first fresh snapshot that confirms the counter changed."""
    before = label(tree, "Step ")
    s.act("activate", role="button", name=button)
    for _ in range(40):
        tree = s.tree()
        after = label(tree, "Step ")
        if after and after != before:
            return tree
        time.sleep(0.05)
    return None


def split(s):
    """Entry point for a capture whose last flush was split from its events.

    Proves the spec's middle state: the step that received the events is evidence only, and
    the object becomes pickable at the step that flushes.
    """
    run(s)
    s.step("the split step received events without publishing")
    # Nvim flushes every batch, so the split is the only step that received redraw events
    # without flushing, wherever the capture happens to end. Walk until it shows up.
    tree = s.tree()
    for _ in range(step_count(tree)):
        if "awaiting flush" in evidence_line(tree):
            break
        following = advance(s, tree)
        if not following:
            break
        tree = following
    evidence = evidence_line(tree)
    s.check(
        "Received" in evidence and "awaiting flush" in evidence,
        "the split step must be received evidence awaiting a flush",
        evidence=evidence[-160:],
    )
    replay_checkpoint("received", tree)
    before = label(tree, "Step ")
    tree = advance(s, tree)
    s.check(bool(tree), "no step follows the split step", at=before)
    evidence = evidence_line(tree)
    s.check(
        "published frame" in evidence,
        "the following step must publish the frame",
        before=before,
        after=label(tree, "Step "),
        evidence=evidence[-160:],
    )
    replay_checkpoint("flush", tree)


def retained(s):
    """Entry point for a capture ending on a tuning change that no flush published.

    Proves that an experiment is visible from the step that made it, not only from the next
    flush, and that the lab says the frame it shows is not published yet.
    """
    run(s)
    s.step("the last tuning change is visible from its own step")
    tree = s.tree()
    marks = label(tree, "Tuning changes")
    s.check(bool(marks), "no recorded tuning change")
    steps = [
        int(part)
        for part in marks.split("[")[1].split("]")[0].split(",")
        if part.strip()
    ]
    if not steps:
        s.fail("no recorded tuning change", marks=marks)
    target = max(steps)
    for _ in range(step_count(tree)):
        before = label(tree, "Step ")
        if before.startswith(f"Step {target} /"):
            break
        tree = advance(s, tree)
        if not tree:
            s.fail("replay did not advance", target=target, at=before)
    else:
        s.fail("never reached the tuning step", target=target, at=label(tree, "Step "))
    evidence = evidence_line(tree)
    s.check(
        "tuning applied to the retained frame, not yet published" in evidence,
        "the tuning step must report an unpublished override",
        evidence=evidence[-160:],
    )
    state = label(tree, "Frame ")
    s.check(
        "tuning sidebar 1.37" in state and "not yet published" in state,
        "the lab must show the retained tuning and that it is unpublished",
        state=state,
    )
    s.check(
        editor_window(tree) is not None,
        "the retained frame must lay out its objects",
    )
    replay_checkpoint("retained", tree)
