# Installed offline manual on Linux

Use the verified, extracted release candidate, not the checkout or an older installation.
Run `mise run --raw qa:manual /absolute/path/to/extracted-prefix` in a dedicated terminal.
The prefix must contain `bin/nina` and `share/nina/help/index.html`.
Bubblewrap, D-Bus, xdg-open and w3m must be installed; missing prerequisites or denied namespaces block this evidence.
Never fall back to a normal browser, the user's desktop or a personal profile.

The task mounts the installation read-only and runs `nina --manual` with a disposable HOME and XDG directories, a private session bus, w3m explicitly selected and network and host sockets unavailable.
It does not use a compositor or test graphical styling.
Confirm the Overview opens, follow its Install and update link, and confirm the destination content.
Quit w3m normally and record the candidate identity, navigation and any failure.
A launcher exit alone does not establish that the manual opened or the link worked.
To check the probe itself against synthetic host profile, browser, bus and network sentinels, run `mise run verify:qa-manual /absolute/path/to/extracted-prefix`.
That check copies the installation to temporary storage and does not replace manual QA.
