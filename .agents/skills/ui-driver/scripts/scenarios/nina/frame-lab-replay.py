"""Frame lab replay mode: scrub a recorded capture without Nvim or a session.

The capture must contain at least one recorded tuning change and one published flush.
"""

FIRST = "Before the first flush"


def run(s):
    s.step("replay lab lists recorded flushes")
    tree = s.ready()
    flush = [
        n["name"]
        for n in tree
        if n["role"] == "label" and n["name"].startswith("Flush ")
    ]
    s.check(
        bool(flush),
        "missing flush counter",
        labels=[n["name"] for n in tree if n["role"] == "label"],
    )
    marks = [
        n["name"]
        for n in tree
        if n["role"] == "label" and n["name"].startswith("Tuning changes")
    ]
    s.check(
        bool(marks) and "[]" not in marks[0],
        "recorded tuning changes missing from the capture",
        marks=marks,
    )

    s.step("scrub to before the first flush shows no pickable object")
    for _ in range(200):
        if any(n["name"] == FIRST for n in s.tree(role="label")):
            break
        s.act("activate", role="button", name="◀")
    s.wait(role="label", name=FIRST)
    s.absent(role="button", name="Tab card · tab 1")

    s.step("stepping forward reaches a flush with a pickable editor window")
    s.act("activate", role="button", name="▶")
    s.absent(name=FIRST)
    for _ in range(200):
        if any(n["name"].startswith("Editor window") for n in s.tree(role="button")):
            break
        s.act("activate", role="button", name="▶")
    else:
        s.fail("no flush ever publishes an editor window")
    (window,) = [
        n for n in s.tree(role="button") if n["name"].startswith("Editor window")
    ]
    s.act("activate", role="button", name=window["name"], path=window["path"])
    s.wait(role="label", name="Geometry · reported by Nvim")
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
