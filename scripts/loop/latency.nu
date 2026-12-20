#!/usr/bin/env -S nu --no-config-file
use latency-analysis.nu [manifest populations measure metrics measured-builds]

def progress [activity: string current: int] {
    if $env.PI_LOOP_GATE_PROGRESS? != null {
        {activity: $activity current: $current total: 32} | to json -r | save -rf $env.PI_LOOP_GATE_PROGRESS
    }
}

def report [summary: string verdict: string latency: list refresh: list blockers: list] {
    {
        version: 2
        summary: $summary
        verdict: $verdict
        confidence: estimated
        metrics: []
        tables: [
            {title: 'Input latency' columns: [Population Samples 'Ref p95 ns' 'New p95 ns' 'Ref p99 ns' 'New p99 ns'] rows: $latency}
            {title: 'Refresh delivery' columns: [Population Scheduled 'Ref Nina misses' 'New Nina misses' 'Ref fell behind' 'New fell behind' 'Ref chances' 'New chances' 'Delta pp' 'Ref compositor slips' 'New compositor slips' 'Ref injection slips' 'New injection slips'] rows: $refresh}
            {title: 'Performance blockers' columns: [Population Reason] rows: $blockers}
        ]
    }
}

def blocked [reason: string] {
    report $reason blocked [] [] [[all $reason]] | insert next 'Check scripts/loop/latency-contract.adoc and the Weston collector.'
}

def evaluate [dir: path m: record] {
    mut latency = []
    mut refresh = []
    mut blockers = []
    mut findings = []
    mut complete = []
    mut missing = false
    mut unstable = false
    mut failed = false
    for item in (populations | enumerate) {
        let c = $item.item
        progress $'Checking ($c.id)' $item.index
        if $c.hz in $m.unavailable { continue }
        let r = (try { measure $dir $m $c } catch { null })
        let reason = if $r == null {
            $missing = true
            'Missing or invalid pair'
        } else {
            $complete = ($complete | append $r)
            $latency = ($latency | append [[$c.id $r.a.3 $r.a.0 $r.b.0 $r.a.1 $r.b.1]])
            $refresh = ($refresh | append [[$c.id $r.a.3 $r.a.2 $r.b.2 $r.a.6 $r.b.6 $r.a.7 $r.b.7 ($r.delta.2 | math round -p 6) $r.a.4 $r.b.4 $r.a.5 $r.b.5]])
            if ($r.exceeded | is-not-empty) {
                $failed = true
                let names = ($r.exceeded | each {|i| [p95 p99 misses] | get $i } | str join ', ')
                $'Over budget: ($names)'
            } else if $r.unstable {
                $unstable = true
                'Unstable paired results'
            }
        }
        if $reason != null {
            $blockers = ($blockers | append [[$c.id $reason]])
            $findings = ($findings | append {id: $'perf.($c.id)' severity: error message: $reason})
        }
    }
    progress 'Checked presentation data' 32
    let verdict = if $missing { 'blocked' } else if $failed { 'failed' } else if $unstable { 'inconclusive' } else { 'passed' }
    let issue = if ($blockers | is-empty) { 'within budgets' } else { $'($blockers.0.0): ($blockers.0.1)' }
    let result = (report $'($complete | length) measured populations; ($issue).' $verdict $latency $refresh $blockers | insert findings $findings
        | insert approach 'Seven alternating release pairs per population, 300 inputs per side per pair. Native input to Weston presentation, not physical display latency. A missed refresh counts against Nina only when its commit came after the Weston repaint deadline for the scheduled refresh; compositor and input-delivery slips are reported, not scored. The miss budget compares how often each build falls behind (a Nina miss right after an on-time input, per such chance), not how long it stays behind, which p95 and p99 already price. Compare absolute misses too: parity with a slow reference does not resolve a bottleneck.')
    let with_modes = if ($m.unavailable | is-empty) { $result } else {
        let probe = ($m.modes | where available == false | first)
        $result | insert markdown $'Unsupported: ($probe.hz) Hz. Weston capability probe SHA-256: `($probe.probe)`.'
    }
    if $missing { $with_modes } else { $with_modes | update metrics (metrics $complete) }
}

def retried [retries: list] {
    let result = $in
    if ($retries | is-empty) { return $result }
    let notes = ($retries | each {|r| {id: $'retry.($r.case).($r.pair)' severity: warning message: $'Pair ($r.pair + 1) of ($r.case) rerun once: ($r.reason)'} })
    $result | update findings {|r| $r.findings | append $notes }
}

def collect [dir: path debug: path] {
    progress 'Checking native presentation collector' 0
    let collector = ($env.FILE_PWD | path join latency-collect.nu)
    if ($collector | path type) != 'file' {
        return (blocked 'No native input → applied surface commit → Weston presentation collector.')
    }
    let nonce = (random uuid)
    let revision = (^git rev-parse --verify HEAD | str trim)
    if (^git status --porcelain | is-not-empty) { return (blocked 'Dirty candidate cannot be bound to a release build.') }
    # Never reprocess a pre-existing capture. Keep the full collector log and
    # failed-run Weston logs locally; report only the structured reason line.
    let outcome = (do { ^nu --no-config-file $collector $dir $nonce } | complete)
    $outcome.stderr | save -f ($debug | path join collector.log)
    let failures = ($dir | path join failures)
    if ($failures | path exists) { cp -r $failures $debug }
    # Keep every pair's rows (numbers only, ~7 MB) so a budget failure can be
    # traced to the pairs and inputs that regressed.
    let rows = (glob ($dir | path join '*.json'))
    if ($rows | is-not-empty) {
        mkdir ($debug | path join capture)
        $rows | each {|file| cp $file ($debug | path join capture) } | ignore
    }
    if $outcome.exit_code != 0 {
        # Build tools redraw progress with bare carriage returns on the same line.
        let lines = ($outcome.stderr | split row -r '[\r\n]' | where {|line| $line starts-with 'collector failed: ' })
        let reason = if ($lines | is-empty) { 'no structured reason' } else {
            $lines | last | str replace 'collector failed: ' '' | str substring 0..199
        }
        return (blocked $'Native presentation collection failed: ($reason)')
    }
    # Measured executables are fingerprinted; only a new HEAD rebinds the result.
    if (^git rev-parse --verify HEAD | str trim) != $revision {
        return (blocked 'Candidate changed during collection.')
    }
    let data = (manifest $dir $nonce $revision)
    let builds = (measured-builds $data)
    evaluate $dir $data | update tables {|result|
        $result.tables | append {title: 'Measured builds' columns: [Side Revision 'Cargo.lock SHA-256' 'Executable SHA-256'] rows: $builds}
    } | retried ($data.retries? | default []) | quietness $data
}

# Other programs' CPU during each pair: recorded, never a reason to discard.
def quietness [data: record] {
    let result = $in
    let loads = ($data.foreign_loads? | default [])
    if ($loads | is-empty) { return $result }
    let worst = ($loads | sort-by { $in.2 } | last)
    let busy = ($loads | where { $in.2 > 1 } | length)
    let reruns = ($data.saturated_reruns? | default [])
    let rerun = if ($reruns | is-empty) { 'No pair ran on a saturated machine.' } else {
        let first = ($reruns | first)
        $'Pairs rerun once after other programs saturated the machine, at least ($data.saturation_limit) cores: ($reruns | length), e.g. ($first.0) pair ($first.1 + 1) at ($first.2) cores: ($first.3).'
    }
    let note = $'Measured during ordinary desktop use. Other programs used at most ($worst.2) CPU cores in any second of a scored run, in ($worst.0) pair ($worst.1 + 1), busiest ($worst.3); ($busy) of ($loads | length) pairs saw more than one core. ($rerun)'
    $result | upsert markdown {|r| [($r.markdown? | default '') $note] | where {|line| $line != '' } | str join "\n\n" }
}

def main [] {
    let dir = (mktemp -d -t nina-latency.XXXXXXXX)
    let debug = $env.NINA_GATE_DEBUG
    let result = (try { collect $dir $debug } catch {|err|
        $err.msg | save -f ($debug | path join error.txt)
        blocked 'Invalid native presentation capture or collector failure.'
    })
    rm -rf $dir
    let result = if $result.verdict == 'passed' { $result } else {
        let hint = ($result.next? | default '')
        $result | upsert next ($'($hint) Local diagnostics: .pi/loop/debug/presentation-performance/' | str trim)
    }
    $result | to json -r | save -rf $env.PI_LOOP_GATE_REPORT
    if $result.verdict != 'passed' { exit 1 }
}
