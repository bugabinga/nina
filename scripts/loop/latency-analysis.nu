# Native collector contract: see latency-contract.adoc.
const reference = '99a64bdf4b5959382f4d0632593564eb71474998'
const budgets = [3 5 0.2]
const labels = ['Worst p95 regression' 'Worst p99 regression' 'Worst missed refresh increase']

export def populations [] {
    [60 144] | each {|hz|
        [clean bugabinga] | each {|profile|
            [off on] | each {|motion|
                [editing scrolling completion split] | each {|work|
                    {id: $'($work).($profile).($motion).($hz)' hz: $hz}
                }
            } | flatten
        } | flatten
    } | flatten
}

def read-json [path: path] {
    if ($path | path type) != 'file' or (ls -D $path | first | get size) > 256kb {
        error make {msg: 'Missing or oversized telemetry'}
    }
    open --raw $path | from json --strict
}

# Only call after manifest binds both SHAs to the expected revisions.
export def measured-builds [data: record] {
    [reference candidate] | each {|side|
        let sha = ($data | get $side)
        let binary = ($data.builds | get $side)
        let lock = (^git show $'($sha):Cargo.lock' | hash sha256)
        if $binary.lock != $lock or $binary.binary !~ '^[a-f0-9]{64}$' {
            error make {msg: 'Unverified release build'}
        }
        [$side $sha $lock $binary.binary]
    }
}

export def manifest [dir: path nonce: string revision: string] {
    let m = (read-json ($dir | path join manifest.json))
    if ($m.version | describe) != 'int' or $m.version != 1 or $m.nonce != $nonce or $m.reference != $reference or $m.candidate != $revision or $m.source != 'weston-gl-native' or $m.feedback != 'wp_presentation_feedback.presented' or $m.clock != 'CLOCK_MONOTONIC' {
        error make {msg: 'Unbound capture or wrong presentation boundary'}
    }
    for key in [host toolchain collector] {
        if ($m | get $key) !~ '^[0-9a-f]{64}$' { error make {msg: 'Missing environment fingerprint'} }
    }
    # The collector must probe both modes. Unknown capability is not an exclusion.
    let modes = ($m.modes | each {|mode|
        if ($mode.hz | describe) != 'int' or ($mode.available | describe) != 'bool' { error make {msg: 'Malformed refresh mode'} }
        if $mode.available == false and $mode.reason == 'unsupported-mode' and $mode.probe =~ '^[0-9a-f]{64}$' {
            let path = ($dir | path join $'probe-($mode.hz).json')
            let probe = (read-json $path)
            if $probe.nonce != $nonce or $probe.request_hz != $mode.hz or $probe.source != 'weston-gl-headless' or $probe.status != 'unsupported-mode' or (open --raw $path | hash sha256) != $mode.probe {
                error make {msg: 'Unverified refresh exclusion'}
            }
            $mode.hz
        } else if $mode.available != true {
            error make {msg: 'No refresh capability proof'}
        }
    })
    if ($m.modes.hz | sort) != [60 144] or ($modes | length) == 2 { error make {msg: 'No comparable refresh modes'} }
    $m | insert unavailable $modes
}

# Each sample's intended refresh comes from a continuous one-update-per-tick
# workload. Do not equate idle gaps, callback intervals or RPCs with misses.
export def samples [rows: list] {
    if ($rows | length) != 300 { error make {msg: 'Incomplete pair'} }
    mut last_input = 0
    mut last_commit = 0
    mut last_tick = 0
    mut last_present = 0
    mut missed = 0
    let start = $rows.0.4
    mut times = []
    for item in ($rows | enumerate) {
        let r = $item.item
        if ($r | describe) != 'list<int>' or ($r | length) != 7 {
            error make {msg: 'Malformed sample'}
        }
        if $r.0 != $item.index or $r.6 != $r.0 or $r.1 <= $last_input or $r.2 < $r.1 or $r.2 < $last_commit or $r.3 <= $r.2 or $r.3 < $last_present {
            error make {msg: 'Invalid input, applied ID or presentation order'}
        }
        if $start <= 0 or $r.4 != $start + $item.index or $r.5 < $r.4 or $r.5 < $last_tick or (($r.5 == $last_tick) != ($r.3 == $last_present)) {
            error make {msg: 'Inconsistent compositor refresh sequence'}
        }
        if $r.5 > $r.4 { $missed += 1 }
        $times = ($times | append ($r.3 - $r.1))
        $last_input = $r.1
        $last_commit = $r.2
        $last_tick = $r.5
        $last_present = $r.3
    }
    {times: $times missed: $missed first: $rows.0.1 last: $last_present}
}

# Report pooled nearest-rank percentiles. Removing any one pair must not
# reverse an otherwise passing verdict (sensitivity, not a confidence bound).
def stats [runs: list] {
    let t = ($runs.times | flatten | sort)
    let n = ($t | length)
    [($t | get (($n * 95 // 100) - 1)) ($t | get (($n * 99 // 100) - 1)) ($runs.missed | math sum) $n]
}

def compare [runs: list] {
    let a = (stats $runs.reference)
    let b = (stats $runs.candidate)
    let delta = [
        (100 * ($b.0 - $a.0) / $a.0)
        (100 * ($b.1 - $a.1) / $a.1)
        (100 * ($b.2 - $a.2) / $a.3)
    ]
    {a: $a b: $b delta: $delta exceeded: (0..2 | where {|i| ($delta | get $i) > ($budgets | get $i) })}
}

export def assess [runs: list] {
    if ($runs | length) != 7 { error make {msg: 'Expected seven paired runs'} }
    let result = (compare $runs)
    let unstable = ([0 1 2 3 4 5 6] | any {|i| (compare ($runs | drop nth $i)).exceeded != $result.exceeded })
    $result | insert unstable $unstable
}

export def measure [dir: path m: record case: record] {
    let data = (0..6 | each {|pair|
        let raw = (read-json ($dir | path join $'($case.id).($pair).json'))
        if ($raw.pair | describe) != 'int' or $raw.nonce != $m.nonce or $raw.case != $case.id or $raw.pair != $pair or $raw.host != $m.host or $raw.toolchain != $m.toolchain or $raw.collector != $m.collector {
            error make {msg: 'Stale or incomparable pair'}
        }
        # The collector scores only pairs measured on a quiet machine; check it.
        if $m.quiet_limit? != null and (($raw.foreign_load?.peak? | default inf) > $m.quiet_limit) {
            error make {msg: 'Pair measured on a busy machine'}
        }
        let both = ([reference candidate] | each {|side|
            let run = ($raw | get $side)
            if $run.revision != ($m | get $side) or ($run.refresh_ns | describe) != 'int' or (($run.refresh_ns * $case.hz - 1_000_000_000) | math abs) > 1_000_000 {
                error make {msg: 'Wrong revision or refresh'}
            }
            let values = (samples $run.samples)
            # Independently check the driven interval, not just the requested mode.
            let expected = (299 * $run.refresh_ns)
            let elapsed = ($run.samples.299.1 - $values.first)
            if (($elapsed - $expected) | math abs) > (2 * $run.refresh_ns) {
                error make {msg: 'Input stream does not span the scheduled refresh interval'}
            }
            $values
        })
        let order = (if $pair mod 2 == 0 { $both } else { $both | reverse })
        if $order.0.last >= $order.1.first { error make {msg: 'Non-alternating or overlapping runs'} }
        {reference: $both.0 candidate: $both.1 first: $order.0.first last: $order.1.last}
    })
    for i in 1..6 {
        if ($data | get $i).first <= ($data | get ($i - 1)).last { error make {msg: 'Reused pair'} }
    }
    assess $data
}

export def metrics [results: list] {
    0..2 | each {|i|
        {
            name: ($labels | get $i)
            unit: (if $i == 2 { 'percentage points' } else { '%' })
            value: ($results | each {|r| $r.delta | get $i } | math max)
            target: ($budgets | get $i)
            direction: lower
        }
    }
}
