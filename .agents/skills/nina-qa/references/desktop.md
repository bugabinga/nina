# One live desktop per tester

Use the ui-driver guidance for accessibility and the terminal harness for a private detached PTY.
This is isolated desktop plumbing, not a filesystem sandbox.
Only use trusted, disposable fixtures and authorized builds.
Never point at the user's editor, home, projects, shell history or display.
Only the sandboxed profile below may read the installed Nvim configuration and plugins.

## Start

- From the Nina root, build once with `mise run build nina` before parallel sessions.
  For release QA supply the verified, extracted Linux executable instead.
- Run `mise run qa:explore --preflight --binary /absolute/path/to/nina` once before discovery.
  A separate clean session types a throwaway line, clears it with Ctrl+U and uses Shift and `:write` to save exactly `YES:!` followed by a newline.
  A failed probe blocks discovery; it does not identify a Nina bug.
- For a missing X11 backend or lost modifiers, try trusted private tools with `--nested-weston /absolute/path/to/weston` and `--xwayland /absolute/path/to/Xwayland`.
  Use a wrapper for any matching Weston modules and libraries, not a global PATH change.
  Repeat the probe and keep the same flags for discovery.
- Start `mise run --raw qa:explore` in a dedicated detached terminal with a unique socket.
  Pass `--binary /absolute/path/to/nina` for a specific build.
  Do not pipe a fixed script for discovery.
- Linux needs Weston with GL and fake seat, Xwayland, weston-screenshooter, AT-SPI2, gdbus, uv and `nvim` on the task’s PATH.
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
- The task sends XTEST input to a private nested Weston host, with Nina on Wayland.
  It reports PID-scoped AT-SPI role counts and focus, not the contents of the buffer.
  This is not IME, timing or physical device coverage.
- To left-click, send a standalone object such as `{"click":[750,52]}`.
  Choose integer pixel coordinates from the latest original frame, relative to its top left, not a crop or scaled preview.
  Verify the next operation reaches the intended target and leaves its neighbor unchanged.
  Use separate native scenarios for semantic assertions beyond the summary.
- Verify writes against independent expected bytes in the disposable project before shutdown.
  Record visible consequences and recovery, not raw input, clipboard or private contents.
  Keep any necessary before/after screenshots in an assigned private temporary directory until review.

## Personal profile

Use `mise run --raw qa:explore --profile bugabinga` for an owned editor with the installed profile.
Pass the same verified `--binary` as for `--profile clean` (default).
The harness runs Nvim under Bubblewrap with private namespaces, no external network, an empty home at the usual path and read-only mounts for `~/.config/nvim` and `~/.local/share/nvim/site`.
Only the temporary project and startup probe share writable files with the host.
Absolute plugin links keep working; saved sessions, credentials, personal projects, user tool shims and the desktop are not mounted.
Use trusted synthetic files only; Nina itself runs outside Bubblewrap.

Require the `profile=bugabinga` report and a usable workspace before counting coverage.
The probe checks read-only mounts, no prior sessions, the loaded user init and ui2 handlers, then reports effective `cmdheight` and `showtabline`.
Verify task-specific mappings and options separately.
An unloaded init, unavailable required ui2 handlers or denied namespace is a blocker, not permission to load the profile directly or silently substitute clean.
Use clean for attached sessions and restart probes; their sockets must be reachable outside Nvim's namespace.

## Attached session

Start `mise run --raw qa:explore --attached` for a disposable headless Nvim on a private socket.
Leave an edit unsaved and check the original bytes on disk.
Send the standalone JSON string `"reconnect"` to terminate Nina and attach a fresh frontend to the same server.
Check the printed `server_pid` survives, Nina's PID changes, the edit is still dirty and a subsequent edit saves both changes exactly once.
Refresh any external accessibility client for the new PID.
This tests abrupt frontend loss, not graceful detach or Neovim restart.
Never substitute a personal server.

## Bounded terminal job

In an owned session, stage this `probe.sh` in the disposable project before running `:terminal sh ./probe.sh`:

```sh
printf '%s\n' "$$" >> "$HOME/project/launches"
exec sleep 180
```

The PID survives `exec`; check it is live before invoking `:restart` and compare the launch file and live processes afterward.
An expired timer makes continuity inconclusive.
Check for surviving jobs at teardown, including replacements.

## Stop

Send literal `stop` followed by Enter to tear down the fixture, or quit normally inside Nina when testing shutdown.
Wait for exit and verify PID and work directory are gone.
Clean only the tester's private terminal and artifacts.
EOF or ten idle minutes also ends the harness.
A timeout or forced cleanup is not a successful editor quit.
