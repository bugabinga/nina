#!/usr/bin/env -S nu --no-config-file
#MISE description="Collect fresh evidence for one Nina acceptance gate"

use ../../scripts/tasks.nu [repo-root]

def main [gate: string] {
    cd (repo-root $env.FILE_PWD)
    let report = $env.PI_LOOP_GATE_REPORT
    let fallback = {
        version: 2, verdict: blocked, confidence: deterministic,
        summary: $"($gate): adapter did not complete; inspect runner diagnostics."
    }
    $fallback | to json -r | save -f $report
    let route = match $gate {
        'core-performance' => [core]
        'presentation-performance' => [latency]
        'workspace' => [native]
        'specs' => [specs]
        'scope' => [scope]
        'fast' | 'correctness' | 'configured' | 'replay' | 'release' => [checks $gate]
        _ => { error make {msg: 'Unknown gate'} }
    }
    let script = $"scripts/loop/($route.0).nu"
    let args = ($route | skip 1)
    let pending = (mktemp)
    # Latest local diagnostics per gate under ignored `.pi/loop/debug/GATE/`.
    # Adapters may name this path in reports but never copy its contents there.
    let debug = ('.pi/loop/debug' | path join $gate | path expand)
    rm -rf $debug
    mkdir $debug
    let status = (with-env {PI_LOOP_GATE_REPORT: $pending, NINA_GATE_DEBUG: $debug} {
        try {
            ^nu --no-config-file $script ...$args o> ($debug | path join adapter.out)
            0
        } catch {|err| $err.exit_code? | default 1 }
    })
    let result = try {
        # Loop's single report limit; adapters keep no smaller copy of it.
        if (ls $pending | first | get size) <= 4mib { open --raw $pending | from json }
    }
    rm -f $pending
    if $result.version? != 2 or ($result.verdict? == 'passed') != ($status == 0) {
        error make {msg: 'Missing, excessive or inconsistent gate evidence'}
    }
    $result | to json -r | save -f $report
    exit $status
}
