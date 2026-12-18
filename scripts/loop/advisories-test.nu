use std/assert
use advisories.nu

let audit = [
    'Crate:     paste'
    'Version:   1.0.15'
    'Warning:   unmaintained'
    'Title:     no longer maintained'
    'Date:      2024-10-07'
    'ID:        RUSTSEC-2024-0436'
    'warning: 1 allowed warnings found'
]
assert equal (advisories []).accepted []
assert equal (advisories $audit).accepted ['RUSTSEC-2024-0436 paste 1.0.15']
for row in [[index value]; [0 'Crate: other'] [1 'Version: 1.0.16'] [2 'Warning: unsound'] [5 'ID: RUSTSEC-2024-0437']] {
    let changed = (advisories ($audit | update $row.index $row.value))
    assert $changed.complete
    assert equal $changed.accepted []
    assert equal ($changed.rejected | length) 1
}
for position in 0..5 {
    let interleaved = ($audit | drop | insert $position $audit.6)
    assert equal (advisories $interleaved) (advisories $audit)
}
assert not (advisories ($audit | insert 3 $audit.6)).complete
assert not (advisories ($audit | insert 3 'warning: other')).complete
assert not (advisories ($audit | drop)).complete
assert not (advisories ($audit | skip)).complete
assert not (advisories ($audit | update 6 'warning: 2 allowed warnings found')).complete
