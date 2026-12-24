#!/usr/bin/env python3
#MISE description="Open an extracted installation's manual offline in an isolated terminal browser"

import argparse
import os
import shutil
import sys
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description="Open the installed manual in a disposable, offline sandbox.")
    parser.add_argument("prefix", type=Path, help="absolute path to the extracted installation")
    args = parser.parse_args()
    if not args.prefix.is_absolute():
        parser.error("prefix must be absolute")
    prefix = args.prefix.resolve(strict=True)
    if not (prefix / "bin/nina").is_file() or not (prefix / "share/nina/help/index.html").is_file():
        parser.error("prefix must contain bin/nina and share/nina/help/index.html")
    if not sys.stdin.isatty() or not sys.stdout.isatty():
        parser.error("w3m requires an interactive terminal")
    for name in ("bwrap", "dbus-run-session", "xdg-open", "w3m"):
        if not shutil.which(name, path="/usr/bin:/bin"):
            parser.error(f"missing prerequisite: {name}")

    # No host home, runtime directory, display, session bus or filesystem sockets
    # are mounted. Namespace setup must succeed before the command can start.
    command = [
        "/usr/bin/bwrap", "--die-with-parent", "--unshare-all", "--unshare-user", "--unshare-net", "--clearenv",
        "--ro-bind", "/usr", "/usr",
    ]
    for path in ("/bin", "/lib", "/lib64"):
        if os.path.exists(path):
            command.extend(["--ro-bind", path, path])
    command += [
        "--ro-bind", str(prefix), "/opt/nina", "--proc", "/proc", "--dev", "/dev",
        "--tmpfs", "/tmp", "--dir", "/etc", "--dir", "/home", "--dir", "/home/qa",
        "--setenv", "HOME", "/home/qa", "--setenv", "XDG_CONFIG_HOME", "/home/qa/config",
        "--setenv", "XDG_DATA_HOME", "/home/qa/data", "--setenv", "XDG_CACHE_HOME", "/home/qa/cache",
        "--setenv", "XDG_STATE_HOME", "/home/qa/state", "--setenv", "XDG_RUNTIME_DIR", "/home/qa/runtime",
        "--setenv", "PATH", "/usr/bin:/bin", "--setenv", "BROWSER", "/tmp/manual-browser",
        "--setenv", "TERM", os.environ.get("TERM", "xterm"),
        "--chdir", "/home/qa", "--", "/bin/sh", "-c",
        r'''set -eu
printf 'qa:x:%s:%s:QA:/home/qa:/bin/sh\n' "$(id -u)" "$(id -g)" > /etc/passwd
mkdir -m 700 "$XDG_RUNTIME_DIR"
cat > /tmp/manual-browser <<'EOF'
#!/bin/sh
printf '%s\n' "$$" > /tmp/browser-pid
mv /tmp/browser-pid /tmp/browser-started
/usr/bin/w3m "$@" </dev/tty >/dev/tty 2>/dev/tty
printf '%s\n' "$?" > /tmp/browser-status
mv /tmp/browser-status /tmp/browser-exit
EOF
chmod 700 /tmp/manual-browser
exec dbus-run-session -- /bin/sh -c '
    /opt/nina/bin/nina --manual || exit
    n=0
    while [ ! -e /tmp/browser-started ]; do
        n=$((n + 1)); [ "$n" -le 100 ] || { echo "browser did not start" >&2; exit 1; }
        sleep 0.1
    done
    while [ ! -e /tmp/browser-exit ]; do
        kill -0 "$(cat /tmp/browser-started)" 2>/dev/null || { [ -e /tmp/browser-exit ] || { echo "browser terminated without a status" >&2; exit 1; }; }
        sleep 0.1
    done
    exit "$(cat /tmp/browser-exit)"
'
''',
    ]
    os.execvp(command[0], command)


if __name__ == "__main__":
    main()
