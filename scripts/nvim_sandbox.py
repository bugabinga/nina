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
    runtime = Path(binary).parent.parent / 'share/nvim/runtime'
    return [
        '--ro-bind', binary, '/opt/bin/nvim',
        '--ro-bind', str(runtime.resolve(strict=True)), '/opt/share/nvim/runtime',
        '/opt/bin/nvim',
    ]
