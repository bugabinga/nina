#!/usr/bin/env -S nu --no-config-file
# Synthetic arithmetic and wire-format tests only. Never feed these to a gate.
use std/assert
use latency-analysis.nu [assess manifest measure metrics populations samples measured-builds]

const period = 16666667
const window = 5000000

# Input i arrives as refresh i expires, due at refresh i + 1, which expires
# one period later; latency is in [period, 2 * period).
def series [offset: int latency: int] {
    0..299 | each {|i|
        let t = ($offset + $i * $period)
        [$i $t ($t + 1) ($t + $latency) ($i + 1) ($i + 1) $i]
    }
}

# One undisturbed repaint per presenting refresh, latched after its commit.
def paints [rows: list] {
    $rows | each {|r|
        let expiry = ($r.1 + $period)
        [$r.5 ($r.2 + 1) $r.3 ($expiry - $window) $expiry $expiry]
    }
}

# Sample k misses refresh k + 1 and appears with k + 1 in refresh k + 2.
def late [rows: list k: int commit: int] {
    $rows | update $k {|r| $r | update 2 $commit | update 3 ($rows | get ($k + 1)).3 | update 5 ($k + 2) }
}

def attribution [] {
    let rows = (series 1 20000000)
    let reps = (paints $rows)
    let t = ($rows.100.1)
    let missed = {|rows reps| samples $rows $reps $period | select missed onsets chances slips }
    let gone = ($reps | drop nth 100)
    let after = ($t + $period - $window + 1000)
    assert equal (do $missed $rows $reps) {missed: 0 onsets: 0 chances: 300 slips: {compositor: 0 injection: 0}}
    assert equal (do $missed (late $rows 100 $after) $gone) {missed: 1 onsets: 1 chances: 299 slips: {compositor: 0 injection: 0}}
    assert equal (do $missed (late $rows 100 ($t + 2)) $gone) {missed: 0 onsets: 0 chances: 299 slips: {compositor: 1 injection: 0}}
    let aimed = ($gone | update 100 {|r| $r | update 4 ($t + 2 * $period - 1) | update 3 ($t + 2 * $period - 1 - $window) })
    assert equal (do $missed (late $rows 100 $after) $aimed) {missed: 0 onsets: 0 chances: 299 slips: {compositor: 1 injection: 0}}
    let delayed = (late $rows 100 $after | update 100.1 ($t + 6000000))
    assert equal (do $missed $delayed $gone) {missed: 0 onsets: 0 chances: 299 slips: {compositor: 0 injection: 1}}
    assert error { samples (late $rows 100 $after) ($gone | update 100.1 ($after - 1)) $period }
    assert error { samples $rows ($reps | update 7.2 ($rows.7.3 + 1)) $period }
    assert error { samples $rows $gone $period }
    assert error { samples $rows ($reps | update 7.3 0) $period }
    assert error { samples $rows ($reps | update 7.1 0) $period }
    assert error { samples ($rows | update 100.1 ($t - 1)) $reps $period }
}

def check [dir: path] {
    let cases = (populations)
    assert equal ($cases.id | uniq | length) 32
    let src = (series 1 20000000)
    let reps = (paints $src)
    assert error { samples ($src | drop 1) $reps $period }
    assert error { samples ($src | update 2.6 1) $reps $period }
    assert error { samples ($src | update 2.4 4) $reps $period }
    assert error { samples ($src | update 2.3 0) $reps $period }
    attribution
    let a = (samples $src $reps $period)
    let b = (samples (series 1 20600000) (paints (series 1 20600000)) $period)
    let runs = (0..6 | each { {reference: $a candidate: $b} })
    assert equal (assess $runs).exceeded []
    assert equal (metrics [(assess $runs)] | get value) [3.0 3.0 0.0]
    assert error { assess ($runs | drop 1) }
    let tails = (0..299 | each {|i| if $i >= 297 { 106 } else { 100 } })
    let heavy = ($tails | update 296 106)
    let none = {compositor: 0 injection: 0}
    let flat = {times: (0..299 | each { 100 }) missed: 0 onsets: 0 chances: 300 slips: $none}
    let paired = ($runs | each {|pair| $pair | update reference $flat | update candidate {times: $heavy missed: 1 onsets: 1 chances: 300 slips: $none} })
    assert equal (assess $paired).exceeded [1 2]
    assert equal (assess ($paired | update 0.candidate {times: $tails missed: 0 onsets: 0 chances: 300 slips: $none})).b.1 106
    let noisy = ($paired | update 0.candidate $flat | update 1.candidate $flat)
    assert (assess $noisy).unstable

    # A reference that falls behind once and never recovers stays one onset
    # per run; a candidate that falls behind as often but recovers is not
    # worse. One that falls behind more often is.
    let stuck = {times: $tails missed: 250 onsets: 1 chances: 50 slips: $none}
    let recovers = {|n| {times: $tails missed: (3 * $n) onsets: $n chances: (300 - 2 * $n) slips: $none} }
    let race = {|n| 0..6 | each { {reference: $stuck candidate: (do $recovers $n)} } }
    assert equal (assess (do $race 6)).exceeded []
    assert equal (assess (do $race 12)).exceeded [2]

    # Noise floor: same-binary runs differ by about two fall-behind events.
    # Five extra events over a clean reference exceed 0.2 pp, yet are not a
    # regression; six are.
    let none_ref = {|n| 0..6 | each {|i| {reference: {times: $tails missed: 0 onsets: 0 chances: 300 slips: $none} candidate: {times: $tails missed: 0 onsets: (if $i == 0 { $n } else { 0 }) chances: 300 slips: $none}} } }
    assert equal (assess (do $none_ref 5)).exceeded [] 'five extra events sit on the noise floor'
    assert equal (assess (do $none_ref 6)).exceeded [2] 'six extra events are a regression'

    # A reference behind from its first input has no rate to compare.
    let stuck_ref = {|n| 0..6 | each {|i| {reference: {times: $tails missed: 299 onsets: 0 chances: 1 slips: $none} candidate: {times: $tails missed: $n onsets: $n chances: 290 slips: $none}} } }
    assert equal (assess (do $stuck_ref 2)).exceeded [] 'events against an unmeasured rate'
    assert equal (assess (do $stuck_ref 2)).unstable false 'dropping the pair without a reference event changes nothing'

    let sig = ('test' | hash sha256)
    let sha = (^git rev-parse HEAD | str trim)
    # Exercise build binding even in a shallow CI checkout. The real manifest
    # below still requires the exact historical reference.
    let ref = if (^git rev-parse --is-shallow-repository | str trim) == 'true' { $sha } else { '99a64bdf4b5959382f4d0632593564eb71474998' }
    let builds = {
        reference: {lock: (^git show $'($ref):Cargo.lock' | hash sha256) binary: $sig}
        candidate: {lock: (^git show $'($sha):Cargo.lock' | hash sha256) binary: $sig}
    }
    let paired_builds = {reference: $ref candidate: $sha builds: $builds}
    assert equal (measured-builds $paired_builds | length) 2
    assert error { measured-builds ($paired_builds | update builds.candidate.lock $sig) }
    assert error { measured-builds ($paired_builds | reject builds.reference.binary) }
    let binding = {nonce: sample host: $sig collector: $sig toolchain: $sig}
    let m = ($binding | merge {
        version: 2 reference: '99a64bdf4b5959382f4d0632593564eb71474998' candidate: 'candidate'
        source: weston-gl-native feedback: wp_presentation_feedback.presented clock: CLOCK_MONOTONIC
        modes: [{hz: 60 available: true} {hz: 144 available: true}]
    })
    $m | to json -r | save -r ($dir | path join manifest.json)
    assert error { manifest $dir stale candidate }
    let verified = (manifest $dir sample candidate)
    assert equal $verified.unavailable []
    let c = $cases.0
    for i in 0..6 {
        let start = (1 + 12_000_000_000 * $i)
        let end = ($start + 6_000_000_000)
        let times = if $i mod 2 == 0 { [$start $end] } else { [$end $start] }
        $binding | merge {
            case: $c.id pair: $i
            reference: {revision: $m.reference refresh_ns: $period samples: (series $times.0 20000000) repaints: (paints (series $times.0 20000000))}
            candidate: {revision: $m.candidate refresh_ns: $period samples: (series $times.1 21400000) repaints: (paints (series $times.1 21400000))}
        } | to json -r | save -r ($dir | path join $'($c.id).($i).json')
    }
    assert equal (measure $dir $verified $c).exceeded [0 1]
    assert error { measure $dir $verified $cases.1 }

    # Other programs' load is recorded, never a reason to reject a pair.
    let file = ($dir | path join $'($c.id).3.json')
    open $file | upsert foreign_load {peak: 3.5 mean: 1.2 busiest: 'node 350%'} | to json -r | save -rf $file
    assert equal (measure $dir $verified $c).exceeded [0 1]
}

def main [] {
    let dir = (mktemp -d -t nina-test-latency.XXXXXXXX)
    try { check $dir } catch {|err|
        rm -rf $dir
        error make $err.raw
    }
    rm -rf $dir
}
