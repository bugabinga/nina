"""Run with the dedicated external grid fixture via qa:ui --scenario nina/external-window."""


def run(s):
    s.step("an external grid has a separate native window and readable cells")
    s.ready()
    s.wait(role="window", name="Nina")
    window = s.wait(role="window", name="Nina · External window")
    entry = s.resolve(role="entry", name="External editor", within=window, timeout=8)
    text = s.text(role="entry", name=entry["name"])
    s.check(
        text.splitlines()[0].rstrip() == "External grid  A界Z", "wrong grid content"
    )

    s.step("closing that window leaves the original editor usable")
    s.act("activate", role="button", name="Close external window", within=window)
    s.absent(role="window", name="Nina · External window", timeout=8)
    s.wait(role="entry", name="beta.txt")
    s.act("activate", role="tab", name="alpha.txt")
    s.wait(role="tab", name="alpha.txt", state="selected")
    s.check(
        s.text(role="entry", name="alpha.txt").splitlines()[0].rstrip() == "A界Z",
        "original session did not survive",
    )
