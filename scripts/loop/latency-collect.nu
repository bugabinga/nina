#!/usr/bin/env -S nu --no-config-file
# Capability probe only. No manifest until refresh ordinals and paired runs exist.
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
    mut missing_msc = true
    for hz in [60 144] {
        progress $'Checking Weston GL presentation at ($hz) Hz'
        let observations = (^python3 -I $probe $binary $hz | lines | each { from json --strict })
        if $env.LAST_EXIT_CODE != 0 or ($observations | length) != 3 {
            error make {msg: $'Incomplete native probe at ($hz) Hz'}
        }
        for row in $observations {
            print ($row | to json -r)
            if $row.msc != 0 { $missing_msc = false }
        }
    }
    if $missing_msc {
        error make {msg: 'Weston reported zero MSC at both rates; no independent refresh counter. Cannot measure misses.'}
    }
    error make {msg: 'Probe only: scheduled workload populations and paired capture are unavailable.'}
}
