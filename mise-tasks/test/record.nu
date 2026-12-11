#!/usr/bin/env -S nu --no-config-file
#MISE description="Test release classification and merge capture"

use std/assert
use ../release/record.nu [classify capture preview-live preview-pr]
use ../../scripts/release-entry.nu public-entry

def event [kind = 'fix'] {
    {action: closed, repository: {full_name: 'owner/nina'}, pull_request: {
        number: 12, title: 'Fix *unsafe* <tag>', body: '', labels: [{name: $'release:($kind)'}],
        base: {ref: main}, merged: true, draft: false, state: open,
        head: {ref: feature, sha: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa, repo: {full_name: 'fork/nina'}}
    }}
}

def rejects [block: closure] {
    let failed = (try { do $block | ignore; false } catch { true })
    assert $failed
}

def run-tests [root: path] {
    let fix = (event)
    let record = (classify $fix)
    assert equal $record.kind fix
    assert equal (public-entry $record 'owner/nina') '- Fix \*unsafe\* &lt;tag&gt; ([#12](https://github.com/owner/nina/pull/12))'
    assert equal (public-entry (classify (event internal)) 'owner/nina') 'Internal: omitted from public release notes.'
    for labels in [[] [{name: 'release:fix'} {name: 'release:feature'}] [{name: 'release:unknown'}]] {
        let bad = ($fix | upsert pull_request.labels $labels)
        rejects { classify $bad }
    }
    rejects { classify ($fix | upsert pull_request.title '123') }
    let reserved = ($fix | upsert pull_request.head.ref 'automation/nina-release-preview' | upsert pull_request.head.repo.full_name 'owner/nina')
    rejects { classify $reserved }
    classify ($reserved | upsert pull_request.head.repo.full_name 'fork/nina') | ignore
    for body in ['' '## Migration' "## Migration\nTBD\n## Testing\nOK" "## Migration\n<!-- placeholder -->"] {
        rejects { classify ((event breaking) | upsert pull_request.body $body) }
    }
    let breaking = (classify ((event breaking) | upsert pull_request.body "## Migration\n<!-- Describe the upgrade. -->\nUse new API.\n<!-- Maintainer:\nselect a label. -->\n## Tests\nOK"))
    assert equal $breaking.migration 'Use new API.'
    assert ((public-entry $breaking 'owner/nina') | str contains 'Migration: Use new API')

    let remote = ($root | path join remote.git)
    let work = ($root | path join work)
    ^git init --bare $remote | ignore
    ^git init -b main $work | ignore
    cd $work
    ^git config user.name Test
    ^git config user.email test@example.com
    ^git remote add origin $remote
    ^git commit --allow-empty -m initial | ignore
    let sha1 = (^git rev-parse HEAD | str trim)
    ^git commit --allow-empty -m merge | ignore
    let sha2 = (^git rev-parse HEAD | str trim)
    ^git push origin main | ignore
    let merged = ($fix | upsert pull_request.merge_commit_sha $sha2)
    let other = ($root | path join other)
    ^git clone -b main $remote $other | ignore
    ^git -C $other config user.name Test
    ^git -C $other config user.email test@example.com
    let hook = ($work | path join .git hooks pre-push)
    '#!/usr/bin/env nu
rm $env.RACE_HOOK
^git -C $env.RACE_OTHER notes --ref=nina-release add -m "{\"other\":true}" $env.RACE_SHA
^git -C $env.RACE_OTHER push origin refs/notes/nina-release
' | save $hook
    ^chmod +x $hook
    with-env {RACE_HOOK: $hook, RACE_OTHER: $other, RACE_SHA: $sha1} { capture $merged $record }
    capture $merged $record
    let concurrent = (^git --git-dir $remote notes --ref=nina-release show $sha1 | from json)
    assert equal $concurrent.other true
    rejects { capture $merged ($record | upsert title changed) }
    rejects { capture ($merged | upsert pull_request.merge_commit_sha 0000000000000000000000000000000000000000) $record }
    let stored = (^git --git-dir $remote notes --ref=nina-release show $sha2 | from json)
    assert equal $stored $record
    assert ($sha1 != $sha2)
    let bin = ($root | path join bin)
    mkdir $bin
    let fake = ($bin | path join gh)
    '#!/usr/bin/env nu
def --wrapped main [...args: string] {
    if ($args | any {|arg| $arg == "--method" }) {
        let payload = (open --raw /dev/stdin | from json)
        $"($args.1) ($payload.state) ($payload.context)\n" | save --append $env.STATUS_LOG
        print "{}"
    } else {
        if ($env.RACE_COUNT? | default "") != "" {
            let count = (open --raw $env.RACE_COUNT | into int)
            ($count + 1 | into string) | save --force $env.RACE_COUNT
            if $count > 0 { return (open --raw $env.RACE_PR) }
        }
        open --raw $env.LIVE_PR
    }
}
' | save $fake
    ^chmod +x $fake
    let live = ($root | path join pr.json)
    let log = ($root | path join status.log)
    $fix.pull_request | to json --raw | save $live
    with-env {PATH: ([$bin] | append $env.PATH), LIVE_PR: $live, STATUS_LOG: $log, GITHUB_REPOSITORY: 'owner/nina'} {
        let rendered = (preview-live $fix)
        assert ($rendered | str contains 'https://github.com/owner/nina/pull/12')
        let statuses = (open --raw $log)
        assert ($statuses | str contains $'statuses/($fix.pull_request.head.sha) pending nina/release-classification')
        assert ($statuses | str contains $'statuses/($fix.pull_request.head.sha) success nina/release-classification')
        let changed = ($root | path join changed.json)
        let count = ($root | path join count)
        $fix.pull_request | upsert labels [] | to json --raw | save $changed
        '0' | save $count
        '' | save --force $log
        with-env {RACE_PR: $changed, RACE_COUNT: $count} { rejects { preview-live $fix } }
        let states = (open --raw $log)
        assert ($states | str contains 'failure nina/release-classification')
        assert (not ($states | str contains 'success nina/release-classification'))

        # Ephemeral GitHub fields (mergeable_state, updated_at) changing mid-run must not abort classification.
        let ephemeral = ($root | path join ephemeral.json)
        $fix.pull_request | upsert mergeable_state 'clean' | upsert updated_at '2026-12-11T23:59:59Z' | to json --raw | save $ephemeral
        '0' | save --force $count
        '' | save --force $log
        with-env {RACE_PR: $ephemeral, RACE_COUNT: $count} {
            let rendered_ephemeral = (preview-live $fix)
            assert ($rendered_ephemeral | str contains 'https://github.com/owner/nina/pull/12')
        }
        assert ((open --raw $log) | str contains 'success nina/release-classification')

        '' | save --force $log
        let readonly_entry = (preview-pr 12 'owner/nina')
        assert equal $readonly_entry '- Fix \*unsafe\* &lt;tag&gt; ([#12](https://github.com/owner/nina/pull/12))'
        assert equal (open --raw $log) ''
        let draft_pr = ($root | path join draft.json)
        $fix.pull_request | upsert draft true | to json --raw | save $draft_pr
        with-env {LIVE_PR: $draft_pr} { rejects { preview-pr 12 'owner/nina' } }
    }
    print 'release-record tests passed'
}

let root = (^mktemp -d | str trim)
let original = $env.PWD
let outcome = (try { run-tests $root; null } catch {|err| $err })
cd $original
rm --recursive --force $root
if $outcome != null { error make {msg: $outcome.msg} }
