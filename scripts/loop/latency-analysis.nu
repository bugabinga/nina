# Native collector contract: see latency-contract.adoc.
const reference = '99a64bdf4b5959382f4d0632593564eb71474998'
const budgets = [3 5 0.2]
# Same-binary runs differ by up to about two fall-behind events; a
# regression needs more extra events than this noise floor.
const fall_behind_floor = 5
# A reference behind from its first input offers one or two chances per run;
# below about one clean run's worth its rate is undefined.
const fall_behind_min_chances = 300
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
    if ($m.version | describe) != 'int' or $m.version != 2 or $m.nonce != $nonce or $m.reference != $reference or $m.candidate != $revision or $m.source != 'weston-gl-native' or $m.feedback != 'wp_presentation_feedback.presented' or $m.clock != 'CLOCK_MONOTONIC' {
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

# Repaint records: [refresh, latch_ns, presented_ns, scheduled_ns,
# intended_ns, refresh_expiry_ns], one per presenting refresh, in order.
# Weston schedules every repaint a fixed window before its presentation.
def repaint-window [repaints: list period: int] {
    if ($repaints | is-empty) { error make {msg: 'Missing repaint records'} }
    mut last = [0 0]
    for r in $repaints {
        if ($r | describe) != 'list<int>' or ($r | length) != 6 {
            error make {msg: 'Malformed repaint record'}
        }
        if $r.0 <= $last.0 or $r.1 < $last.1 or $r.3 >= $r.4 or $r.2 < $r.5 {
            error make {msg: 'Inconsistent repaint record'}
        }
        $last = [$r.0 $r.1]
    }
    let window = ($repaints | each {|r| $r.4 - $r.3 } | uniq)
    if ($window | length) != 1 or $window.0 >= $period {
        error make {msg: 'Repaint window not fixed'}
    }
    $window.0
}

# Score a missed refresh only when Nina was late. Its deadline for refresh T
# is Weston's repaint for T: T's expiry minus the fixed repaint window.
# compositor: Weston had the commit in time, or meant to present the frame by
# T and did not. injection: Nina's response from the nominal input time
# (expiry of T - 1) fits the window; only the late delivery missed it.
def attribute [r: list rec: list window: int period: int] {
    let expiry = ($rec.5 - ($r.5 - $r.4) * $period)
    let deadline = ($expiry - $window)
    let lateness = ($r.1 - ($expiry - $period))
    if $lateness < 0 { error make {msg: 'Input before its refresh'} }
    if $r.5 == $r.4 { return 'on-time' }
    # Weston meant to present by T: it aimed before T + 1 expired.
    if $r.2 <= $deadline or $rec.4 < ($expiry + $period) {
        'compositor'
    } else if ($r.2 - $lateness) <= $deadline {
        'injection'
    } else {
        'nina'
    }
}

# Each sample's intended refresh comes from a continuous one-update-per-tick
# workload. Do not equate idle gaps, callback intervals or RPCs with misses.
export def samples [rows: list repaints: list period: int] {
    if ($rows | length) != 300 { error make {msg: 'Incomplete pair'} }
    let window = (repaint-window $repaints $period)
    mut next = 0
    mut slips = {compositor: 0 injection: 0}
    mut last_input = 0
    mut last_commit = 0
    mut last_tick = 0
    mut last_present = 0
    mut missed = 0
    # Falling behind: a Nina miss right after an on-time input. Each input
    # presented after an on-time one (and the first) is a chance to.
    mut onsets = 0
    mut chances = 0
    mut behind = false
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
        while $next < ($repaints | length) and ($repaints | get $next).0 < $r.5 { $next += 1 }
        let rec = ($repaints | get -o $next)
        if $rec == null or $rec.0 != $r.5 or $rec.2 != $r.3 or $rec.1 < $r.2 {
            error make {msg: 'Presentation without its repaint record'}
        }
        let class = (attribute $r $rec $window $period)
        if not $behind {
            $chances += 1
            if $class == 'nina' { $onsets += 1 }
        }
        $behind = ($r.5 > $r.4)
        match $class {
            nina => { $missed += 1 }
            compositor => { $slips.compositor += 1 }
            injection => { $slips.injection += 1 }
            _ => {}
        }
        $times = ($times | append ($r.3 - $r.1))
        $last_input = $r.1
        $last_commit = $r.2
        $last_tick = $r.5
        $last_present = $r.3
    }
    {times: $times missed: $missed onsets: $onsets chances: $chances slips: $slips first: $rows.0.1 last: $last_present}
}

# Report pooled nearest-rank percentiles. Removing any one pair must not
# reverse an otherwise passing verdict (sensitivity, not a confidence bound).
# [p95, p99, Nina misses, samples, compositor slips, injection slips,
#  fall-behind onsets, chances]
def stats [runs: list] {
    let t = ($runs.times | flatten | sort)
    let n = ($t | length)
    let slips = $runs.slips
    [($t | get (($n * 95 // 100) - 1)) ($t | get (($n * 99 // 100) - 1)) ($runs.missed | math sum) $n ($slips.compositor | math sum) ($slips.injection | math sum) ($runs.onsets | math sum) ($runs.chances | math sum)]
}

def compare [runs: list] {
    let a = (stats $runs.reference)
    let b = (stats $runs.candidate)
    # Misses are scored by how often Nina falls behind, not how long it
    # stays there: a build that never recovers is one onset per run, and
    # staying behind already costs it p95 and p99.
    let delta = [
        (100 * ($b.0 - $a.0) / $a.0)
        (100 * ($b.1 - $a.1) / $a.1)
        (100 * ($b.6 / $b.7 - $a.6 / $a.7))
    ]
    # Events beyond what the reference's rate predicts for the candidate's chances.
    let excess = ($b.6 - $a.6 / $a.7 * $b.7)
    let exceeded = (0..2 | where {|i|
        ($delta | get $i) > ($budgets | get $i) and ($i != 2 or ($a.7 >= $fall_behind_min_chances and $excess > $fall_behind_floor))
    })
    {a: $a b: $b delta: $delta excess: $excess exceeded: $exceeded}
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
        let both = ([reference candidate] | each {|side|
            let run = ($raw | get $side)
            if $run.revision != ($m | get $side) or ($run.refresh_ns | describe) != 'int' or (($run.refresh_ns * $case.hz - 1_000_000_000) | math abs) > 1_000_000 {
                error make {msg: 'Wrong revision or refresh'}
            }
            let values = (samples $run.samples $run.repaints $run.refresh_ns)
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
