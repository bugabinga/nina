#!/usr/bin/env -S nu --no-config-file
#MISE description="Exercise the CI metadata filter against actual Git changes"

def check [script: string, base: string, expected: bool, scenario: string] {
    let output = ($env.PWD | path join 'result')
    '' | save --force $output
    with-env {BASE: $base, GITHUB_OUTPUT: $output} { ^bash -e -c $script }
    if (((open --raw $output | str trim) == 'metadata=true') != $expected) {
        error make {msg: $"Wrong CI scope for ($scenario)"}
    }
}

def main [] {
    let workflow = (open ($env.FILE_PWD | path join '../../.github/workflows/scope.yml'))
    let script = ($workflow.jobs.scope.steps | where id? == 'diff' | first | get run)
    let root = $env.PWD
    let temp = (mktemp -d | str trim)
    let failure = (try {
        cd $temp
        ^git init -q
        ^git config user.name fixture
        ^git config user.email fixture@example.invalid
        ^git config commit.gpgsign false
        mkdir .system tests/fixtures
        '[]' | save tests/fixtures/split-wide-grid.json
        ^git add tests
        ^git commit -qm base
        let base = (git rev-parse HEAD | str trim)
        '{}' | save .system/config.json
        'Notes' | save README.adoc
        ^git add .system README.adoc
        ^git commit -qm metadata
        check $script $base true 'metadata and prose'
        check $script '' false 'missing base'
        ^git mv tests/fixtures/split-wide-grid.json .system/archive.json
        ^git commit -qm move
        check $script $base false 'mixed changes including a move out of tests'
        'new' | save unknown.input
        ^git add unknown.input
        ^git commit -qm unknown
        check $script (git rev-parse HEAD^ | str trim) false 'unrecognized input'
        null
    } catch {|err| $err.msg })
    cd $root
    rm -r $temp
    if $failure != null { error make {msg: $failure} }
}
