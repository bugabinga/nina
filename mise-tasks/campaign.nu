#!/usr/bin/env -S nu --no-config-file
#MISE description="Run a standalone Nina campaign: core, presentation, or workspace (isolated Linux desktop)"

use ../scripts/tasks.nu [repo-root]

def main [kind: string] {
    cd (repo-root $env.FILE_PWD)
    let script = match $kind {
        core => 'core'
        presentation => 'latency'
        workspace => 'native'
        _ => { error make {msg: 'Choose core, presentation or workspace.'} }
    }
    if (^git status --porcelain | is-not-empty) { error make {msg: 'Commit changes before measuring a candidate.'} }
    let revision = (^git rev-parse --verify HEAD | str trim)
    let dir = ('.pi/loop/campaigns' | path join $revision $kind (random uuid) | path expand)
    mkdir ($dir | path join artifacts)
    let report = ($dir | path join report.json)
    print $'Campaign report: ($report)'
    let status = with-env {
        PI_LOOP_GATE_REPORT: $report
        PI_LOOP_GATE_PROGRESS: ($dir | path join progress.json)
        PI_LOOP_ARTIFACTS: ($dir | path join artifacts)
        NINA_GATE_DEBUG: $dir
    } {
        ^nu --no-config-file $'scripts/loop/($script).nu' | complete
    }
    if not ($report | path exists) {
        print -e $status.stderr
        error make {msg: 'Campaign ended without a report.'}
    }
    let result = (open $report)
    print $result.summary
    if (^git rev-parse HEAD | str trim) != $revision or (^git status --porcelain | is-not-empty) {
        error make {msg: 'Candidate changed during measurement. Discard these results.'}
    }
    if $status.exit_code != 0 or $result.verdict != 'passed' { exit 1 }
}
