"""Nina workspace accessibility: targets, guards, activation, text and style ranges.

Assumes the headless fixture: three tabs (`alpha.txt`, two views of `beta.txt`), `alpha.txt` holding
`A界Z` / `second`, with `FixtureWide` on `界` and `FixtureEnd` on `Z`.
High contrast substitutes both runs; pass `high_contrast=True` to expect that palette.
"""

import sys

from native_frame import checkpoint

WIDE = {
    "fg-color": "18,171,52",
    "bg-color": "18,35,52",
    "weight": "700",
    "style": "italic",
}
END = {
    "fg-color": "171,205,239",
    "bg-color": "33,50,67",
    "underline": "single",
    "strikethrough": "true",
}
HIGH = {"fg-color": "0,255,255", "bg-color": "0,32,80"}


DEV = False


def dev(s):
    """Entry point for a session started with the developer lab: it is expected to be there."""
    global DEV
    DEV = True
    run(s)


def run(s, high_contrast=False):
    def selected(role, name, path=None):
        node = s.wait(role=role, name=name, path=path, state="selected", timeout=8)
        rows = [n for n in s.tree(role=role) if "selected" in n["states"]]
        s.check(
            [row["name"] for row in rows] == [name],
            f"expected exactly one selected {role}",
            selected=[row["name"] for row in rows],
        )
        return node

    s.step("process registers with the accessibility bus")
    s.ready()

    if not DEV:
        s.step("no dev inspector outside dev mode")
        s.absent(name="Frame lab")

    s.step("initial selection is reported")
    selected("item", "beta.txt")
    tabs = s.tree(role="tab", name="beta.txt")
    s.check(len(tabs) == 2, "expected two existing beta views", tabs=tabs)
    selected("tab", "beta.txt", tabs[1]["path"])
    checkpoint("initial")

    s.step("ambiguous selector is rejected before any action")
    s.expect_error("3 matches", s.act, "activate", role="tab")
    s.step("missing selector is rejected before any action")
    s.expect_error("no matching node", s.act, "activate", role="tab", name="missing")

    s.step("tab activation reaches Nvim and is observed")
    s.act("activate", role="tab", name="alpha.txt")
    selected("tab", "alpha.txt")
    buffer = selected("item", "alpha.txt")
    if sys.platform == "linux":
        s.step("buffer item reports its native description")
        s.check(buffer["description"] == "Unmodified", "clean buffer description missing")

    s.step("editor text exposes no activate action")
    s.expect_error(
        "unsupported action: activate",
        s.act,
        "activate",
        role="entry",
        name="alpha.txt",
    )

    s.step("command surface exposes readable text and styles")
    s.wait(role="dialog", name="Command")
    s.check(
        bool(s.text(role="entry", name="Command contents")), "command grid has no text"
    )
    s.styles(0, role="entry", name="Command contents")

    s.step("cursor focus agrees with window activation")
    cursor = s.wait(role="label", name="Row 1, column 1")
    active = any(
        n["role"] == "window" and n["name"] == "Nina" and "active" in n["states"]
        for n in s.tree()
    )
    s.check(
        ("focused" in cursor["states"]) == active,
        "cursor focus disagrees with desktop window activation",
        focused="focused" in cursor["states"],
        window_active=active,
    )

    s.step("visible rows and wide character survive text access")
    content = s.text(role="entry", name="alpha.txt")
    s.check(
        [row.rstrip() for row in content.splitlines()[:2]] == ["A界Z", "second"],
        "rows differ from the fixture",
    )

    s.step("adjacent style ranges use Unicode offsets, not cells")
    for offset, expected in ((1, WIDE), (2, END)):
        if high_contrast:
            expected = expected | HIGH
        run = s.styles(offset, role="entry", name="alpha.txt")
        s.check(
            (run["start"], run["end"]) == (offset, offset + 1),
            f"style run at {offset} is not one character",
            run=run,
        )
        s.check(
            expected.items() <= run["attributes"].items(),
            f"wrong native style at {offset}",
            run=run,
        )

    s.step("the split's status line is its last text row, with its own style")
    # One window, default 'laststatus': Nvim draws its status line on grid 1 below it.
    status = content.split("\n")[-1]
    s.check(
        "alpha.txt" in status and content.count("alpha.txt") == 1,
        "status line is not the split's last text row",
        last=status,
    )
    offset = len(content) - len(status) + status.index("alpha.txt")
    run = s.styles(offset, role="entry", name="alpha.txt")
    s.check(run["start"] <= offset < run["end"], "status style run misses its text", run=run)
    if not high_contrast:
        body = s.styles(content.index("second"), role="entry", name="alpha.txt")
        s.check(
            run["attributes"].get("bg-color") != body["attributes"].get("bg-color"),
            "status line lost its StatusLine background",
            status=run,
            body=body,
        )

    checkpoint("alpha")

    s.step("buffer activation returns to the recent beta view without replacing alpha")
    s.act("activate", role="item", name="beta.txt")
    selected("item", "beta.txt")
    s.wait(role="tab", name="alpha.txt")
    first = s.text(role="entry", name="beta.txt").splitlines()[0].rstrip()
    s.check(first == "Beta", "buffer switch left stale accessible text", first=first)
    tabs = s.tree(role="tab", name="beta.txt")
    s.check(len(tabs) == 2, "expected two existing beta views", tabs=tabs)
    selected("tab", "beta.txt", tabs[1]["path"])
    checkpoint("beta")

    if sys.platform == "linux":
        s.step("Selection belongs to the buffer list, not its actionable items")
        tree = s.tree()
        parent = s.select(tree, role="listbox", name="Buffers")
        item = s.select(tree, path=parent["path"], role="item", name="beta.txt")
        s.check(parent["selection_container"] is True, "buffer list lacks Selection")
        s.check(
            item["selection_container"] is False and "activate" in item["actions"],
            "buffer item should advertise activation, not Selection",
        )

    s.step("focusing another buffer leaves the active buffer selected")
    s.act(
        "focus",
        role="item",
        name="workspace/日本語/a-very-long-buffer-name-with-a-distinct-suffix.lua",
    )
    selected("item", "beta.txt")

    s.step("same-name tabs disambiguate through a fresh path")
    tabs = s.tree(role="tab", name="beta.txt")
    s.check(
        len(tabs) == 2 and "selected" in tabs[1]["states"],
        "expected the more recently visited second beta tab",
        tabs=tabs,
    )
    target = tabs[0]["path"]
    s.expect_error("2 matches", s.act, "activate", role="tab", name="beta.txt")
    s.act("activate", role="tab", name="beta.txt", path=target)
    selected("tab", "beta.txt", target)
    checkpoint("first-beta")


def high_contrast(s):
    """Entry point for `NINA_HIGH_CONTRAST=1`."""
    run(s, high_contrast=True)
