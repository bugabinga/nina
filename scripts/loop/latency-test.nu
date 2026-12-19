#!/usr/bin/env -S nu --no-config-file
# Synthetic arithmetic and wire-format tests only. Never feed these to a gate.
use std/assert
use latency-analysis.nu [assess manifest measure metrics populations samples measured-builds]

def series [offset: int latency: int] {
    0..299 | each {|i|
        let t = ($offset + $i * 16666667)
        [$i $t ($t + 1) ($t + $latency) ($i + 1) ($i + 1) $i]
    }
}

def check [dir: path] {
    let cases = (populations)
    assert equal ($cases.id | uniq | length) 32
    let src = (series 1 100)
    assert error { samples ($src | drop 1) }
    assert error { samples ($src | update 2.6 1) }
    assert error { samples ($src | update 2.4 4) }
    assert error { samples ($src | update 2.3 0) }
    let a = (samples $src)
    let b = (samples (series 1 103))
    let runs = (0..6 | each { {reference: $a candidate: $b} })
    assert equal (assess $runs).exceeded []
    assert equal (metrics [(assess $runs)] | get value) [3.0 3.0 0.0]
    assert error { assess ($runs | drop 1) }
    let tails = (0..299 | each {|i| if $i >= 297 { 106 } else { 100 } })
    let heavy = ($tails | update 296 106)
    let paired = ($runs | each {|pair| $pair | update candidate {times: $heavy missed: 1} })
    assert equal (assess $paired).exceeded [1 2]
    assert equal (assess ($paired | update 0.candidate {times: $tails missed: 0})).b.1 106
    let noisy = ($paired | update 0.candidate {times: $a.times missed: 0} | update 1.candidate {times: $a.times missed: 0})
    assert (assess $noisy).unstable

    let sig = ('test' | hash sha256)
    let ref = '99a64bdf4b5959382f4d0632593564eb71474998'
    let sha = (^git rev-parse HEAD | str trim)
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
        version: 1 reference: '99a64bdf4b5959382f4d0632593564eb71474998' candidate: 'candidate'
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
            reference: {revision: $m.reference refresh_ns: 16666667 samples: (series $times.0 100)}
            candidate: {revision: $m.candidate refresh_ns: 16666667 samples: (series $times.1 107)}
        } | to json -r | save -r ($dir | path join $'($c.id).($i).json')
    }
    assert equal (measure $dir $verified $c).exceeded [0 1]
    assert error { measure $dir $verified $cases.1 }

    # With a quiet limit, every scored pair must carry a load within it.
    let quiet = ($verified | insert quiet_limit 0.75)
    assert error { measure $dir $quiet $c }
    let load = {|i peak|
        let file = ($dir | path join $'($c.id).($i).json')
        open $file | upsert foreign_load {peak: $peak mean: 0.2} | to json -r | save -rf $file
    }
    for i in 0..6 { do $load $i 0.5 }
    assert equal (measure $dir $quiet $c).exceeded [0 1]
    do $load 3 0.9
    assert error { measure $dir $quiet $c }
}

def main [] {
    let dir = (mktemp -d -t nina-test-latency.XXXXXXXX)
    try { check $dir } catch {|err|
        rm -rf $dir
        error make $err.raw
    }
    rm -rf $dir
}
