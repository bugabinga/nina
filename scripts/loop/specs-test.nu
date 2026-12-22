# Synthetic receipt checks in a disposable directory, never in the proof ledger.
use std/assert
use specs.nu [evidence-set final-review]

def check [root: path] {
    mkdir ($root | path join objects) ($root | path join integration) ($root | path join NCVDP_IC)
    let evidence = 'synthetic validator control'
    let digest = ($evidence | hash sha256)
    let object = ($root | path join objects $digest)
    $evidence | save $object
    let keys = [completeness fidelity usability visual-quality robustness maintainability performance bottleneck-resolution release-qa cross-spec-behavior]
    let checks = ($keys | reduce -f {} {|key acc| $acc | insert $key {verdict: passed observation: $key digest: $digest} })
    let build = (evidence-set $root)
    for family in [claude openai] {
        let file = ($root | path join integration $'($family).json')
        {role: $family family: $family session: $'synthetic-($family)' implementers: [implementer] model: synthetic fresh: true revision: test spec: integration verdict: passed checks: $checks build: $build} | to json -r | save $file
    }
    let both = {claude: passed openai: passed}
    assert equal (final-review $root test [] []) $both
    assert equal (final-review $root test [synthetic-claude] []).claude not-independent
    assert equal (final-review $root test [] [synthetic-openai]).openai not-independent
    assert equal (final-review $root other [] []).openai stale-or-failed
    let path = ($root | path join integration openai.json)
    let receipt = (open $path)
    $receipt | reject checks.bottleneck-resolution | to json -r | save -f $path
    assert equal (final-review $root test [] []).openai incomplete
    $receipt | update checks.performance.verdict failed | to json -r | save -f $path
    assert equal (final-review $root test [] []).openai 'unverified:performance'
    $receipt | to json -r | save -f $path
    'tampered' | save -f $object
    assert equal (final-review $root test [] []).claude invalid-proof
    $evidence | save -f $object
    '{}' | save ($root | path join NCVDP_IC linux.json)
    assert equal (final-review $root test [] []).openai wrong-build
}

let root = (mktemp -d)
try { check $root } catch {|err| rm -rf $root; error make $err.raw }
rm -rf $root
