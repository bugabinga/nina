"""Select the same Nvim for clean runs and isolated personal profiles."""

import shutil
from pathlib import Path


def executable():
    path = shutil.which('nvim')
    if not path:
        raise RuntimeError('No nvim on PATH')
    return str(Path(path).resolve(strict=True))


def sandbox_editor():
    # A mise installation lives outside /usr. Never bind its parent or HOME.
    binary = executable()
    prefix = Path(binary).parent.parent
    runtime = prefix / 'share/nvim/runtime'
    # ui2 parses Ex commands with the bundled Vim grammar. Archive installs
    # keep the native parsers beside the runtime, not inside it.
    parsers = prefix / 'lib/nvim/parser'
    return [
        '--ro-bind', binary, '/opt/bin/nvim',
        '--ro-bind', str(runtime.resolve(strict=True)), '/opt/share/nvim/runtime',
        '--ro-bind-try', str(parsers), '/opt/lib/nvim/parser',
        '/opt/bin/nvim',
    ]
