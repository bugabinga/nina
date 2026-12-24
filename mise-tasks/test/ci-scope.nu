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
    # These are the protected check names. Skip before scheduling, even on a ready candidate.
    for os in [Linux Windows macOS] {
        let job = ($workflow.jobs | get ($os | str lowercase))
        assert equal $job.name $'Native / ($os)'
        assert equal $job.if "github.event_name == 'workflow_dispatch' || github.event_name == 'push'"
        let optional = ($job | get -o continue-on-error)
        if $os == 'Linux' {
            assert equal $optional null
        } else {
            assert equal $optional "${{ github.event_name == 'push' }}"
        }
        let steps = ($job.steps | get -o name | compact)
        assert equal ($steps | last 2) ['Build, extract and verify the native package' 'Upload verified ZIP']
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
