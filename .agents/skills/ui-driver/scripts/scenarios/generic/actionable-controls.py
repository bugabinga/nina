"""Actionable controls are reachable, named and distinguishable.

Run against any process that should be operable through native accessibility.
Catches whole classes of defects rather than one specific flow.
"""

ROLES_WITH_ACTIVATE = ("button", "tab", "item", "menuitem", "checkbox", "radio")


def run(s):
    s.step("process registers with the accessibility bus")
    tree = s.ready()
    s.check(bool(tree), "no accessible nodes at all", count=len(tree))

    s.step("at most one window is active")
    windows = [n for n in tree if n["role"] == "window"]
    active = [n["name"] for n in windows if "active" in n["states"]]
    s.check(
        len(active) <= 1,
        "more than one window claims to be active",
        active=active,
    )
    # Unfocused is normal for a background app; worth knowing, not a defect.
    s.advise(bool(active), "no window is active", windows=[n["name"] for n in windows])

    s.step("actionable controls advertise activate")
    missing = [
        n
        for n in tree
        if n["role"] in ROLES_WITH_ACTIVATE and "activate" not in n["actions"]
    ]
    s.check(
        not missing,
        "controls without a native activate action",
        nodes=[(n["path"], n["role"], n["name"]) for n in missing],
    )

    s.step("actionable controls are visible")
    hidden = [
        n
        for n in tree
        if n["role"] in ROLES_WITH_ACTIVATE
        and "showing" not in n["states"]
        and "visible" not in n["states"]
    ]
    s.check(
        not hidden,
        "actionable controls that are neither showing nor visible",
        nodes=[(n["path"], n["role"], n["name"]) for n in hidden],
    )

    s.step("actionable names are unique per role")
    seen: dict[tuple[str, str], list[str]] = {}
    for n in tree:
        if n["role"] in ROLES_WITH_ACTIVATE:
            seen.setdefault((n["role"], n["name"]), []).append(n["path"])
    duplicates = {k: v for k, v in seen.items() if len(v) > 1}
    # Legal, and sometimes unavoidable (two tabs showing one buffer); still worth a look.
    s.advise(
        not duplicates,
        "same-role controls share a name; a user cannot tell them apart",
        duplicates={f"{r}:{name}": paths for (r, name), paths in duplicates.items()},
    )

    s.step("unnamed controls are not actionable")
    unnamed = [
        (n["path"], n["role"])
        for n in tree
        if n["role"] in ROLES_WITH_ACTIVATE and not n["name"].strip()
    ]
    s.check(
        not unnamed,
        "actionable controls with an empty name",
        nodes=unnamed,
    )
