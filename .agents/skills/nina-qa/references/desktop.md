# One live desktop per tester

Use the ui-driver guidance for accessibility and the terminal harness for a private detached PTY.
This is isolated desktop plumbing, not a filesystem sandbox.
Only use trusted, disposable fixtures and authorized builds.
Never point at the user's editor, home, projects, plugins, shell history or display.

## Start

- From the Nina root, build once with `mise run build nina` before parallel sessions.
  For release QA supply the verified, extracted Linux executable instead.
- Start `mise run --raw qa:explore` in a dedicated detached terminal with a unique socket.
  Pass `--binary /absolute/path/to/nina` for a specific build.
  Do not pipe a fixed script for discovery.
- Linux needs Weston with GL and fake seat, Xwayland, weston-screenshooter, AT-SPI2, gdbus, uv and /usr/bin/nvim.
  Missing prerequisites → blocked, never fall back to a real desktop.
- Wait for PID, disposable project directory, frame path and first roles report.
  Stage synthetic files inside that project, including Unicode as needed.
  The editor starts there with clean ui2 and cmdheight=0.
  Use normal editor commands to change options or load a reviewed fixture.

## Act and observe

Send **one literal JSON line** to the owned terminal pane, then Enter.
A string sends US ASCII typing; a nested array holds one simultaneous X keysym chord.
For example:

```json
[":edit demo.sh\n"]
["G",["Control_L","u"]]
["A # checked",["Escape"],":write\n"]
[]
```

- Wait for a new roles report and inspect the actual PNG with the image reader before deciding what to do next.
  The same private frame path is replaced each turn.
  An empty batch refreshes the observation without input.
  Sample again when state is changing; a short delay does not prove completion.
- The task uses a private XTEST keyboard targeting a nested Weston host, with Nina on Wayland.
  It reports PID-scoped AT-SPI role counts and focus, not the contents of the buffer.
  This is not pointer, IME, timing or physical keyboard coverage.
  Use separate native scenarios for semantic assertions beyond the summary.
- Verify writes against independent expected bytes in the disposable project before shutdown.
  Record visible consequences and recovery, not raw input, clipboard or private contents.
  Keep any necessary before/after screenshots in an assigned private temporary directory until review.

## Stop

Send literal `stop` followed by Enter to tear down the fixture, or quit normally inside Nina when testing shutdown.
Wait for exit and verify PID and work directory are gone.
Clean only the tester's private terminal and artifacts.
EOF or ten idle minutes also ends the harness.
A timeout or forced cleanup is not a successful editor quit.
