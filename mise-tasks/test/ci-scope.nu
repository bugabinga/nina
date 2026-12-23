#!/usr/bin/env -S nu --no-config-file
#MISE description="Exercise the CI path filter against actual Git changes"

use std/assert

def check [script: string, base: string, expected: string, scenario: string, branch: string = 'test'] {
    let output = ($env.PWD | path join 'result')
    '' | save --force $output
    with-env {BASE: $base, HEAD_BRANCH: $branch, GITHUB_OUTPUT: $output} { ^bash -e -c $script }
    let lines = (open --raw $output | lines)
    let want = if $expected == full { ['kind=full'] } else { [$'kind=($expected)' 'skip_build=true'] }
    assert equal $lines $want $scenario
}

def check-targets [] {
    let workflow = (open ($env.FILE_PWD | path join '../../.github/workflows/targets.yml'))
    let script = ($workflow.jobs.revision.steps | where id? == 'targets' | first | get run)
    let candidate = 'automation/nina-release-preview'
    for case in [
        [event action branch repo draft macos];
        [pull_request opened topic 1 false false]
        [pull_request opened $candidate 2 false false] # Same branch name in a fork.
        [pull_request ready_for_review topic 1 false false]
        [pull_request synchronize $candidate 1 true false]
        [pull_request reopened $candidate 1 true false]
        [pull_request ready_for_review $candidate 1 false true]
        [pull_request synchronize $candidate 1 false true]
        [pull_request reopened $candidate 1 false true]
        [workflow_dispatch null topic 1 false true]
        [push null main 1 false true]
    ] {
        let pr = {head: {ref: $case.branch, repo: {id: $case.repo}}, base: {repo: {id: 1}}, draft: $case.draft}
        {action: $case.action, pull_request: $pr} | to json | save -f event.json
        with-env {GITHUB_EVENT_NAME: $case.event, GITHUB_EVENT_PATH: event.json, GITHUB_OUTPUT: result} {
            '' | save -f result
            ^python3 -c $script
        }
        let outputs = (open -r result | lines | parse '{key}={value}' | transpose -r -d)
        let jobs = ($outputs.matrix | from json)
        let mac = ($jobs | where os == 'macOS')
        assert equal ($outputs.macos | from json) $case.macos
        assert equal ($mac | length) (if $case.macos { 1 } else { 0 })
        if $case.macos {
            assert $mac.0.session
            assert equal $mac.0.artifact 'nina-macos-aarch64.zip'
        }
        assert equal ($jobs | where os != 'macOS' | get check | sort) [Package Package Session]
    }
}

def main [] {
    let workflow = (open ($env.FILE_PWD | path join '../../.github/workflows/scope.yml'))
    let script = ($workflow.jobs.scope.steps | where id? == 'diff' | first | get run)
    let root = $env.PWD
    let temp = (mktemp -d | str trim)
    let failure = (try {
        cd $temp
        check-targets
        ^git init -q
        ^git config user.name fixture
        ^git config user.email fixture@example.invalid
        ^git config commit.gpgsign false
        mkdir .system tests/fixtures docs/manual/assets mise-tasks/test .github/workflows
        '[]' | save tests/fixtures/split-wide-grid.json
        ^git add tests
        ^git commit -qm base
        let base = (git rev-parse HEAD | str trim)
        '{}' | save .system/config.json
        'Notes' | save README.adoc
        ^git add .system README.adoc
        ^git commit -qm metadata
        check $script $base metadata 'metadata and prose'
        check $script '' full 'missing base'
        check $script ('0' | fill -w 40 -c '0') full 'missing history'
        check $script $base full 'managed release' 'automation/nina-release-preview'

        let prose = (git rev-parse HEAD | str trim)
        'title = "Guide"' | save docs/manual/sessions.toml
        ^git add docs
        ^git commit -qm guide
        check $script $prose manual 'manual alone'
        check $script $base manual 'manual with metadata'
        'body {}' | save docs/manual/assets/manual.css
        'test' | save mise-tasks/test/workshop.nu
        ^git add docs mise-tasks
        ^git commit -qm tools
        check $script $base tools 'manual, metadata and tooling'

        for path in [unknown.input docs/workshop.kdl Cargo.lock mise-tasks/fonts.py .github/workflows/ci.yml .github/nina-release.md] {
            'changed' | save $path
            ^git add -- $path
            ^git commit -qm $path
            check $script (git rev-parse HEAD^ | str trim) full $path
        }
        let before_move = (git rev-parse HEAD | str trim)
        ^git mv tests/fixtures/split-wide-grid.json .system/archive.json
        ^git commit -qm move
        check $script $before_move full 'move out of tests'
        check $script $base full 'mixed change'
        null
    } catch {|err| $err.msg })
    cd $root
    rm -r $temp
    if $failure != null { error make {msg: $failure} }
}
