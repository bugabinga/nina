# Upstream maintenance notices, not vulnerability exceptions. Remove each tuple
# when the lockfile moves on. Never pass these to cargo audit as ignore flags.
const known = [
    'RUSTSEC-2024-0436 paste 1.0.15'
    'RUSTSEC-2026-0192 ttf-parser 0.25.1'
    'RUSTSEC-2026-0370 zvariant 5.15.1'
    'RUSTSEC-2026-0371 zbus_names 4.3.5'
    'RUSTSEC-2026-0372 zvariant_derive 5.15.1'
]

export def main [lines: list<string>] {
    # The stderr summary may arrive between any two stdout record fields.
    let pattern = '^warning: (?P<count>\d+) allowed warnings found$'
    let summary = ($lines | parse -r $pattern)
    let records = ($lines | where {|line| $line !~ $pattern })
    let notices = ($lines | where {|line| $line =~ '^Warning:' })
    let ids = ($lines | where {|line| $line =~ '^ID:\s+RUSTSEC-' })
    let entries = ($records | str join "\n" | parse -r '(?m)^Crate:[ \t]+(?P<crate>\S+)\nVersion:[ \t]+(?P<version>\S+)\nWarning:[ \t]+(?P<kind>\S+)\nTitle:[^\n]*\nDate:[^\n]*\nID:[ \t]+(?P<id>RUSTSEC-\d{4}-\d+)$')
    let n = ($entries | length)
    let count_ok = if ($summary | is-empty) { $n == 0 } else {
        ($summary | length) == 1 and ($summary.0.count | into int) == $n
    }
    let complete = ($count_ok and ($notices | length) == $n and ($ids | length) == $n)
    let rows = ($entries | each {|e|
        let key = $'($e.id) ($e.crate) ($e.version)'
        {key: $key accepted: ($e.kind == 'unmaintained' and $key in $known)}
    })
    {complete: $complete accepted: ($rows | where accepted | get -o key | default []) rejected: ($rows | where not accepted | get -o key | default [])}
}
