# Coverage accounting, not an independent judgment of the implementation.
# Read the inventory from the launch commit, never from a mutable checklist.
def recorded [file: path, base: string] {
    if not ($file | path exists) { return false }
    try {
        let note = (open $file)
        if $note.revision !~ '^[0-9a-f]{40}$' { return false }
        ^git merge-base --is-ancestor $base $note.revision
        ^git merge-base --is-ancestor $note.revision HEAD
        for field in [implementation verification] {
            let path = ($note | get $field)
            if (^git cat-file -t $'($note.revision):($path)' | str trim) != 'blob' { return false }
            if (^git cat-file -t $'HEAD:($path)' | str trim) != 'blob' { return false }
        }
        $note.observation | str trim | is-not-empty
    } catch { false }
}

def main [] {
    let base = $env.NINA_SCOPE
    if $base !~ '^[0-9a-f]{40}$' { error make {msg: 'Expected the full launch commit.'} }
    ^git merge-base --is-ancestor $base HEAD
    let specs = (^git ls-tree -r --name-only $base -- .system/specs | lines
        | parse -r '^\.system/specs/(?P<bundle>[^/]+)/index\.html$' | get bundle)
    if ($specs | is-empty) { error make {msg: 'No spec bundles at launch.'} }
    let dir = ('.pi/loop/implementation' | path join $base)
    let rows = ($specs | each {|spec|
        let ok = (recorded ($dir | path join $'($spec).json') $base)
        [$spec $ok]
    })
    let missing = ($rows | where {|row| not $row.1 })
    let count = ($missing | length)
    let report = {
        version: 2 confidence: deterministic
        verdict: (if $count == 0 { 'passed' } else { 'failed' })
        summary: $'($count) of ($specs | length) specs lack an implementation record.'
        approach: 'Check launch inventory, commit ancestry, implementation and verification file references and a reported observation. This does not establish semantic acceptance.'
        metrics: [{name: 'Missing records' unit: specs value: $count target: 0 direction: lower}]
        tables: [{title: 'Implementation inventory' columns: [Bundle Recorded] rows: $rows}]
        findings: ($missing | each {|row| {id: ($row.0 | hash sha256) severity: error message: $'Missing or invalid record: ($row.0)'}})
    }
    $report | to json -r | save -f $env.PI_LOOP_GATE_REPORT
    if $count > 0 { exit 1 }
}
