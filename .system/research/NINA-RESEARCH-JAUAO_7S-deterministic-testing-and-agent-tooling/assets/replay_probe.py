"""Offline observation of the pinned, text-only redraw projection next to this file."""
import json
from pathlib import Path


blocks = json.loads(Path(__file__).with_name('split-wide-grid.json').read_text())
events = [(name, args) for name, *calls in blocks for args in calls]


def replay(partitions, premature=False):
    grids, frames = {}, []

    def publish():
        frames.append(tuple((g, tuple(map(tuple, rows))) for g, rows in sorted(grids.items())))

    for chunk in partitions:
        for name, args in chunk:
            if name == 'grid_resize':
                g, width, height = args
                old = grids.get(g, [])
                grids[g] = [[old[y][x] if y < len(old) and x < len(old[y]) else ' '
                             for x in range(width)] for y in range(height)]
            elif name == 'grid_destroy':
                grids.pop(args[0])
            elif name == 'grid_clear':
                for row in grids[args[0]]:
                    row[:] = [' '] * len(row)
            elif name == 'grid_line':
                g, y, x, cells, _wrap = args
                for cell in cells:
                    for _ in range(cell[2] if len(cell) == 3 else 1):
                        grids[g][y][x] = cell[0]
                        x += 1
            elif name == 'flush':
                publish()
            else:
                raise ValueError(name)
        if premature:
            publish()
    return frames


whole = replay([events])
single = [[e] for e in events]
assert whole == replay(single) and len(whole) == 8
assert whole != replay(single, premature=True)
assert sum(rows[0][:7] == ('n', 'i', 'n', 'a', '界', '', 'Z') for _, rows in whole[-1]) == 2
print(f'{len(events)} event calls; {len(whole)} flushes; wide cell + continuation + Z in both splits; premature publication detected')
