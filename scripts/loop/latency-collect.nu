#!/usr/bin/env -S nu --no-config-file
# Capability probe only. Never feed deliberate paint stalls to gate analysis.
def progress [activity: string] {
    if $env.PI_LOOP_GATE_PROGRESS? != null {
        {activity: $activity current: 0 total: 32} | to json -r | save -rf $env.PI_LOOP_GATE_PROGRESS
    }
}

def main [dir: path nonce: string] {
    if ($dir | path type) != 'dir' or (ls -a $dir | is-not-empty) or ($nonce | is-empty) {
        error make {msg: 'Expected a fresh private capture directory and nonce'}
    }
    if (^git status --porcelain | is-not-empty) {
        error make {msg: 'Refusing to probe a dirty candidate'}
    }
    progress 'Building release candidate for native presentation probe'
    with-env {CARGO_BUILD_JOBS: '3' RAYON_NUM_THREADS: '3'} {
        ^mise run build nina --release
    }
    let probe = ($env.FILE_PWD | path join latency probe.py)
    let binary = ('target/release/nina' | path expand --strict)
    progress 'Building private Weston with periodic headless scanout'
    let run = (^python3 -IB $probe $binary 60 144 | complete)
    if $run.exit_code != 0 {
        print -e $run.stderr
        error make {msg: 'Private Weston probe failed'}
    }
    let observations = ($run.stdout | lines | each { from json --strict })
    for hz in [60 144] {
        let rows = ($observations | where probe_hz == $hz)
        let controls = ($rows | where {|row| $row.stalled? != null })
        if $controls.stalled != [false true false] or $controls.1.msc <= $controls.1.target_refresh {
            error make {msg: $'Incomplete native stall control at ($hz) Hz'}
        }
        if ($rows | length) != 4 or ($rows.3.samples | length) != 300 {
            error make {msg: $'Incomplete native editing run at ($hz) Hz'}
        }
        for row in $rows { print ($row | to json -r) }
    }
    error make {msg: 'Probe only: continuous clean editing verified, remaining populations and paired capture unavailable.'}
}
