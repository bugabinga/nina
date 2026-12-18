#!/usr/bin/env -S nu --no-config-file
# Compare the same four release workloads, not a historical wall-clock sample.
const baseline = '99a64bdf4b5959382f4d0632593564eb71474998'
const workloads = [
    flush_highlighted_split_edit
    flush_single_line_edit_on_200x60_split
    replay_canonical_split_wide_fixture
    scene_build_and_hit_test_14tabs_60bufs
]
const columns = ['Workload' 'Reference ns' 'Candidate ns' 'Paired Δ %' 'MAD pp' 'Reference alloc/op' 'Candidate alloc/op']
const pairs = 7

# Divan 0.1.21 prints a tree, not JSON. Read only the median column; in
# particular, max alloc, dealloc and byte counts are not allocation counts.
def parse-divan [output: string] {
    let blocks = ($output | lines | split list -r --split before '^[├╰]─ ')
    let header = ($blocks.0 | last | split words)
    if $header != [presentation fastest slowest median mean samples iters] {
        error make {msg: 'Unexpected Divan columns'}
    }
    let cases = ($blocks | skip 1 | each {|block|
        let fields = ($block.0 | split row '│' | each { str trim })
        let name = ($fields.0 | split row -r '\s+' | get 1)
        if ($fields | length) != 6 or $fields.4 != '501' or $fields.5 != '4008' {
            error make {msg: 'Incomplete Divan samples'}
        }
        let time = ($fields.2 | parse -r '^(?<n>[0-9]+(?:\.[0-9]+)?) (?<unit>ns|µs|ms|s)$' | first)
        let ns = (($time.n | into float) * ({ns: 1, µs: 1000, ms: 1000000, s: 1000000000} | get $time.unit))
        let alloc = ($block | enumerate | where {|line| $line.item =~ '^│?\s+alloc:\s+│' })
        if $ns <= 0 or ($alloc | length) != 1 {
            error make {msg: 'Missing timing or allocation observation'}
        }
        let counts = ($block | get ($alloc.0.index + 1) | str substring 1.. | split row '│')
        let bytes = ($block | get ($alloc.0.index + 2) | str substring 1.. | split row '│')
        let count = ($counts.2 | str trim)
        if ($counts | length) != 6 or ($bytes | length) != 6 or $count !~ '^[0-9]+(?:\.[0-9]+)?$' {
            error make {msg: 'Invalid allocation count'}
        }
        {name: $name, ns: $ns, alloc: ($count | into float)}
    })
    if ($cases | get name | sort) != $workloads {
        error make {msg: 'Divan workload inventory changed'}
    }
    $cases
}

def progress [activity: string, current: int] {
    if $env.PI_LOOP_GATE_PROGRESS? != null {
        {activity: $activity, current: $current, total: $pairs} | to json -r | save -f $env.PI_LOOP_GATE_PROGRESS
    }
}

def measure [tree: path, target: path, cpu: string] {
    cd $tree
    let output = ($target | path join divan.txt)
    mkdir $target
    # Inherit the parent's mise toolchain for both trees. Do not trust or
    # activate the temporary checkout's config. Keep build stderr out of JSON.
    with-env {CARGO_TARGET_DIR: $target, DIVAN_SAMPLE_COUNT: '501', DIVAN_SAMPLE_SIZE: '8'} {
        ^taskset -c $cpu mise --no-config run --skip-tools bench o> $output e> ($target | path join bench.log)
    }
    if (ls $output | first | get size) > 256kib { error make {msg: 'Oversized Divan output'} }
    parse-divan (open --raw $output)
}

def collect-pairs [temp: path, reference: path] {
    let candidate = $env.PWD
    for file in [mise-tasks/bench.nu crates/nina-core/benches/presentation.rs tests/fixtures/split-wide-grid.json] {
        if (open --raw $file) != (open --raw ($reference | path join $file)) {
            error make {msg: 'Benchmark task, workload or fixture differs from frozen revision'}
        }
    }
    let allowed = (open --raw /proc/self/status | parse -r 'Cpus_allowed_list:\s+(?<list>[0-9,-]+)' | first | get list)
    let cpu = ($allowed | split row -r '[,-]' | last)
    let a = ($temp | path join reference-target)
    let b = ($temp | path join candidate-target)
    # Compile on all available cores before pinning timed runs to one CPU.
    progress 'Building and warming both release benchmarks' 0
    measure $reference $a $allowed | ignore
    measure $candidate $b $allowed | ignore
    1..$pairs | each {|i|
        progress $'Paired release benchmarks on CPU ($cpu)' ($i - 1)
        if $i mod 2 == 1 {
            let old = (measure $reference $a $cpu)
            {old: $old, new: (measure $candidate $b $cpu)}
        } else {
            let new = (measure $candidate $b $cpu)
            {old: (measure $reference $a $cpu), new: $new}
        }
    }
}

def compare [runs: list] {
    if ($runs | length) != $pairs { error make {msg: 'Incomplete Divan pairs'} }
    let results = ($workloads | each {|name|
        let samples = ($runs | each {|pair|
            let a = ($pair.old | where name == $name | first)
            let b = ($pair.new | where name == $name | first)
            {old: $a.ns, new: $b.ns, before: $a.alloc, after: $b.alloc, delta: (100 * ($b.ns - $a.ns) / $a.ns)}
        })
        let delta = ($samples.delta | math median)
        let mad = ($samples.delta | each {|x| ($x - $delta) | math abs } | math median)
        let before = ($samples.before | math median)
        let after = ($samples.after | math median)
        let row = [$name ($samples.old | math median) ($samples.new | math median) $delta $mad $before $after]
        # Never pass a noisy comparison: require stable allocations and ≥6/7
        # paired observations on the passing side, with MAD within the budget.
        let unstable = (($samples.before | uniq | length) != 1 or ($samples.after | uniq | length) != 1)
        let within = ($samples | where delta <= 3 | length)
        let noisy = ($mad > 3 or ($within > 1 and $within < 6))
        {name: $name, row: $row, delta: $delta, additional: ($after - $before), noisy: $noisy, unstable: $unstable}
    })
    let worst = ($results.delta | math max)
    let extra = ($results.additional | math max)
    let issues = ($results | each {|r|
        let reasons = [
            (if $r.delta > 3 { 'median regression exceeds 3%' })
            (if $r.additional > 0 { 'additional allocations' })
            (if $r.noisy { 'timing MAD >3 pp or fewer than 6/7 pairs agree on budget' })
            (if $r.unstable { 'allocation counts varied between runs' })
        ] | compact
        if ($reasons | is-not-empty) {
            {id: $'core.($r.name)', severity: error, message: ($reasons | str join '; ')}
        }
    })
    let verdict = if ($results | any {|r| $r.noisy or $r.unstable }) { 'inconclusive' } else if ($issues | is-not-empty) { 'failed' } else { 'passed' }
    let summary = if $verdict == 'passed' { 'All four release workloads meet timing and allocation budgets.' } else {
        $'($issues.0.id): ($issues.0.message)'
    }
    {
        version: 2, verdict: $verdict, confidence: estimated, summary: $summary
        approach: '7 alternating CPU-pinned pairs vs 99a64bd; 501 samples × 8 iterations per workload. Median paired changes; median alloc calls per operation.'
        metrics: [
            {name: 'Worst median regression', value: $worst, unit: '%', target: 3, direction: lower}
            {name: 'Additional hot-path allocations', value: $extra, unit: 'allocations/op', target: 0, direction: lower}
        ]
        findings: $issues
        tables: [{title: 'Core performance', columns: $columns, rows: $results.row}]
    }
}

def main [] {
    let temp = (mktemp -d -p /var/tmp nina-core.XXXXXXXX)
    let reference = ($temp | path join reference)
    let result = try {
        progress 'Preparing isolated reference 99a64bd' 0
        ^git worktree add --quiet --detach $reference $baseline
        let runs = (collect-pairs $temp $reference)
        progress 'Comparing workloads' $pairs
        compare $runs
    } catch {|err|
        let reason = if $err.msg =~ '^(Unexpected Divan|Incomplete Divan|Missing timing|Invalid allocation|Divan workload|Oversized Divan|Benchmark task)' {
            $err.msg
        } else { 'Reference setup or benchmark measurement failed; inspect mise run bench.' }
        {
            version: 2, verdict: blocked, confidence: deterministic, summary: $reason
            metrics: [], tables: [{title: 'Core performance', columns: $columns, rows: []}]
            findings: [{id: core.measurement, severity: error, message: $reason}]
        }
    }
    if ($reference | path join .git | path exists) { ^git worktree remove --force $reference }
    # Divan output and build/run stderr only, not the Cargo targets.
    let debug = $env.NINA_GATE_DEBUG
    for side in [reference candidate] {
        for file in [divan.txt bench.log] {
            let source = ($temp | path join $'($side)-target' $file)
            if ($source | path exists) { cp $source ($debug | path join $'($side)-($file)') }
        }
    }
    rm -rf $temp
    let result = if $result.verdict == 'passed' { $result } else {
        $result | upsert next ([($result.next? | default '') 'Local Divan output and logs: .pi/loop/debug/core-performance/'] | str join ' ' | str trim)
    }
    $result | to json -r | save -f $env.PI_LOOP_GATE_REPORT
    if $result.verdict != 'passed' { exit 1 }
}
