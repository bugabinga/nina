#!/usr/bin/env -S nu --no-config-file
#MISE description="Test replay diagnostics against valid and damaged fixtures"

# Every probe run below writes its step summary to a private file, so a deliberately damaged
# fixture never puts a FAIL block into the real job summary; this test writes one clear line
# there instead.

def main [] {
    let root = ($env.FILE_PWD | path join '../..' | path expand)
    let checker = ($env.FILE_PWD | path join '../replay.nu' | path expand)
    let fixture = ($root | path join '.system' 'research' 'NINA-RESEARCH-JAUAO_7S-deterministic-testing-and-agent-tooling' 'assets' 'split-wide-grid.json')
    let temp = (mktemp -d | str trim)
    let failure = (try {
        let summary = ($temp | path join 'summary')
        let good = (with-env {GITHUB_STEP_SUMMARY: $summary} { ^nu --no-config-file $checker | complete })
        if $good.exit_code != 0 { error make {msg: $"canonical replay failed: ($good.stdout) ($good.stderr)"} }
        let report = (open --raw $summary)
        for expected in ['Research fixture probe: PASS' 'Scope: text-only expectation' 'mise run replay'] {
            if not ($report | str contains $expected) { error make {msg: $"summary missing: ($expected)"} }
        }
        let corrupted = ($temp | path join 'corrupted fixture.json')
        let original = (open --raw $fixture)
        let changed = ($original | str replace '"界"' '"X"')
        if $original == $changed { error make {msg: 'wide-cell input not found'} }
        $changed | save $corrupted
        let bad = (with-env {GITHUB_STEP_SUMMARY: $summary} { ^nu --no-config-file $checker $corrupted | complete })
        if $bad.exit_code == 0 { error make {msg: 'corrupted fixture unexpectedly passed'} }
        for expected in ['frame 7, grid 4, row 0, cell 4' 'expected "界", got "X"' 'mise run replay --' $corrupted] {
            if not ($bad.stdout | str contains $expected) { error make {msg: $"failure output missing ($expected): ($bad.stdout)"} }
        }
        if not ((open --raw $summary) | str contains 'Research fixture probe: FAIL') { error make {msg: 'failure missing from summary'} }
        let missing_flush = ($temp | path join 'missing-flush.json')
        $original | from json | drop 1 | to json --raw | save $missing_flush
        let truncated = (with-env {GITHUB_STEP_SUMMARY: $summary} { ^nu --no-config-file $checker $missing_flush | complete })
        if $truncated.exit_code == 0 or not ($truncated.stdout | str contains 'frame count: expected 8, got 7') {
            error make {msg: $"missing flush not detected: ($truncated.stdout) ($truncated.stderr)"}
        }
        null
    } catch {|err| $err.msg })
    rm -r $temp
    if $failure != null { error make {msg: $failure} }
    let passed = 'Replay checker tests passed: canonical fixture, corrupted wide cell, missing flush.'
    print $passed
    if ($env.GITHUB_STEP_SUMMARY? | is-not-empty) { $"($passed)\n" | save --append $env.GITHUB_STEP_SUMMARY }
}
