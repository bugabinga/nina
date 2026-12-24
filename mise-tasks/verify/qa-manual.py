#!/usr/bin/env python3
#MISE description="Verify the offline manual sandbox with synthetic host sentinels"

import argparse
import fcntl
import os
import pty
import select
import shutil
import socket
import subprocess
import tempfile
import termios
import time
import uuid
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description="Verify an extracted installation's isolated manual probe.")
    parser.add_argument("prefix", type=Path)
    args = parser.parse_args()
    prefix = args.prefix.resolve(strict=True)
    if not (prefix / "bin/nina").is_file() or not (prefix / "share/nina/help/index.html").is_file():
        parser.error("prefix must contain bin/nina and share/nina/help/index.html")

    with tempfile.TemporaryDirectory(prefix="nina-manual-isolation-") as temp:
        root = Path(temp)
        installation = root / "install"
        shutil.copytree(prefix, installation, symlinks=True)
        profile = root / "sentinel-profile"
        profile.mkdir()
        (profile / "marker").write_text("untouched")
        browser = profile / "browser"
        browser.write_text(f"#!/bin/sh\ntouch '{profile}/browser-used'\n")
        browser.chmod(0o755)
        name = "nina-manual-" + uuid.uuid4().hex
        with socket.socket(socket.AF_UNIX) as host_bus, socket.socket() as host_network:
            host_bus.bind("\0" + name)
            host_bus.listen()
            host_network.bind(("127.0.0.1", 0))
            host_network.listen()
            port = host_network.getsockname()[1]
            binary = installation / "bin/nina"
            real = installation / "bin/nina-real"
            binary.rename(real)
            binary.write_text(f'''#!/usr/bin/python3
import os, socket
from pathlib import Path
checks = [not Path({str(profile)!r}).exists(), os.environ.get("HOME") == "/home/qa",
          os.environ.get("BROWSER") == "/tmp/manual-browser", not os.environ.get("DISPLAY"),
          os.environ.get("DBUS_SESSION_BUS_ADDRESS", "").startswith("unix:")]
for family, address in [(socket.AF_UNIX, {chr(0)!r} + {name!r}), (socket.AF_INET, ("127.0.0.1", {port}))]:
    s = socket.socket(family)
    s.settimeout(1)
    try:
        s.connect(address)
        checks.append(False)
    except OSError:
        checks.append(True)
    s.close()
with open("/dev/tty", "w") as terminal:
    print("ISOLATION:", checks, file=terminal, flush=True)
if not all(checks):
    raise SystemExit(1)
os.execv("/opt/nina/bin/nina-real", ["nina-real", "--manual"])
''')
            binary.chmod(0o755)
            env = os.environ.copy()
            env.update(HOME=str(profile), XDG_CONFIG_HOME=str(profile), XDG_DATA_HOME=str(profile),
                       XDG_CACHE_HOME=str(profile), XDG_STATE_HOME=str(profile), XDG_RUNTIME_DIR=str(profile),
                       BROWSER=str(browser), DISPLAY=":148", DBUS_SESSION_BUS_ADDRESS="unix:abstract=" + name,
                       TERM="xterm")
            master, slave = pty.openpty()

            def attach_terminal():
                os.setsid()
                fcntl.ioctl(slave, termios.TIOCSCTTY, 0)

            # The sentinel HOME deliberately has no mise trust state or installed tools.
            launcher = Path(__file__).resolve().parents[1] / "qa/manual.py"
            process = subprocess.Popen([launcher, installation],
                                       stdin=slave, stdout=slave, stderr=slave, env=env,
                                       preexec_fn=attach_terminal)
            os.close(slave)
            output = b""
            stage = 0
            try:
                deadline = time.monotonic() + 30
                while process.poll() is None and time.monotonic() < deadline:
                    ready, _, _ = select.select([master], [], [], 0.1)
                    if ready:
                        try:
                            output += os.read(master, 65536)
                        except OSError:
                            break
                    if stage == 0 and b"Viewing <Overview" in output:
                        os.write(master, b"\t\t\n")
                        stage = 1
                    if stage == 1 and b"Viewing <Install and update" in output:
                        os.write(master, b"q")
                        stage = 2
                    if stage == 2 and b"Do you want to exit" in output:
                        os.write(master, b"y")
                        stage = 3
                process.wait(timeout=5)
                if process.returncode or stage != 3 or b"ISOLATION: [True, True, True, True, True, True, True]" not in output:
                    raise RuntimeError(f"isolated manual probe failed: exit={process.returncode}, stage={stage}\n{output.decode(errors='replace')}")
                for listener in (host_bus, host_network):
                    listener.setblocking(False)
                    try:
                        connection, _ = listener.accept()
                    except BlockingIOError:
                        continue
                    connection.close()
                    raise RuntimeError("host sentinel received a connection")
                if (profile / "marker").read_text() != "untouched" or (profile / "browser-used").exists():
                    raise RuntimeError("host profile or browser sentinel was used")
                print("Isolated manual: profile, browser, host bus and network excluded; Overview → Install and update; normal exit.")
            finally:
                if process.poll() is None:
                    process.kill()
                    process.wait()
                os.close(master)


if __name__ == "__main__":
    main()
