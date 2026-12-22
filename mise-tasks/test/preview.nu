#!/usr/bin/env -S nu --no-config-file
#MISE description="Test draft release previews against isolated Git repositories"

# Integration tests use isolated Git repositories and a local Nu gh double.
use ../../scripts/release-entry.nu public-entry

const DEFAULT_BASE = 'ab535d8b7a988e4438c7aecb4d87da3c5a0c6251'

def check [condition: bool, message: string] { if not $condition { error make {msg: $message} } }
def --wrapped g [...args: string] {
    let r = (^git ...$args | complete)
    if $r.exit_code != 0 { error make {msg: $r.stderr} }
    $r.stdout | str trim
}
def --wrapped invoke [script: string, base: string, ...args: string] {
    ^nu --no-config-file $script --repo example/nina --baseline $base --base-version 1.2.3 ...$args | complete
}
def --wrapped enabled-preview [script: string, base: string, ...args: string] {
    with-env {NINA_RELEASE_ENABLED: 'true', VAR_BASELINE: $base, VAR_VERSION: '1.2.3'} {
        ^nu --no-config-file $script --repo example/nina ...$args | complete
    }
}
def --wrapped verify [script: string, initial: string, ...args: string] {
    with-env {NINA_RELEASE_ENABLED: 'true', VAR_BASELINE: $initial, VAR_VERSION: '1.2.3'} {
        ^nu --no-config-file $script --repo example/nina ...$args | complete
    }
}
def commit [message: string] { g commit -q --allow-empty -m $message; g rev-parse HEAD }
def note [sha: string, number: int, title: string, kind: string, migration: string = ''] {
    let data = ({number: $number, title: $title, kind: $kind, migration: $migration} | to json -r)
    g notes --ref=refs/notes/nina-release add -f -m $data $sha | ignore
}

# Use the record job's checkout depth and repository-variable wiring, not the producer's checkout.
def run-record [temp: path, case: string, job: string, initial: string, enabled: string, pr: record] {
    let root = ($env.FILE_PWD | path join ../.. | path expand)
    let workflow = (open --raw ($root | path join .github/workflows/release-record.yml) | from yaml)
    let config = ($workflow.jobs | get $job)
    let token = ($config.steps | last | get env.GH_TOKEN)
    check ($token == '${{ github.token }}' and ($config.permissions | get 'pull-requests') == 'read') 'Record must authenticate its PR reads.'
    let fixture_values = {
        '${{ vars.NINA_RELEASE_ENABLED }}': $enabled
        '${{ vars.RELEASE_BASELINE_SHA }}': $initial
        '${{ vars.RELEASE_BASE_VERSION }}': '1.2.3'
    }
    let vars = ($workflow.env | transpose key value | update value {|r| $fixture_values | get $r.value } | transpose -r -d)
    let checkout = $config.steps.0.with
    let depth = ($checkout.fetch-depth? | default 1)
    let branch = ($checkout.ref | str replace 'refs/heads/' '')
    let depth_args = if $depth == 0 { [] } else { ['--depth' ($depth | into string)] }
    let clone = ($temp | path join $case)
    let remote = ($temp | path join remote.git)
    g clone --quiet --branch $branch ...$depth_args $'file://($remote)' $clone | ignore
    let action = if $job == 'capture' { 'closed' } else { 'ready_for_review' }
    let mode = if $job == 'capture' { 'capture' } else { 'preview-live' }
    let event = ($clone | path join event.json)
    {action: $action, repository: {full_name: 'example/nina'}, pull_request: $pr} | to json -r | save $event
    cd $clone
    with-env ($vars | merge {GH_TOKEN: 'fixture-token', GITHUB_EVENT_PATH: $event, GITHUB_REPOSITORY: 'example/nina'}) {
        ^nu --no-config-file ($root | path join mise-tasks/release/record.nu) $mode | complete
    }
}

# Use the actual squash and first-parent history. CI has the commits but not the notes ref.
def test-rejected-release [temp: path, script: path, verifier: path] {
    let rejected = '4b2bdc8b0ff7251666295e88f1377f965a71450e'
    let baseline = 'c9291a8f24cd2b447f85915b4dff7e97bc2debf3'
    let branch = 'refs/heads/automation/nina-release-preview'
    let origin = ($temp | path join qa.git)
    g init --bare -q $origin | ignore
    let checkout = ($temp | path join qa)
    g init -q -b main $checkout | ignore
    cd $checkout
    g config user.name Test | ignore
    g config user.email test@example.org | ignore
    g remote add origin $origin | ignore
    g fetch -q --no-tags ($env.FILE_PWD | path join ../.. | path expand) 5b83cfb9813f281611f8cd55fd93d3da0439338b | ignore
    g reset --hard FETCH_HEAD | ignore
    g update-ref refs/tags/v0.2.1 $baseline | ignore
    let reviewed = (g rev-parse $'($rejected)^')
    let old_head = (g commit-tree (g rev-parse $'($rejected)^{tree}') -p $reviewed -m 'Original candidate')
    note (g rev-parse HEAD~2) 134 'CI' internal
    note (g rev-parse HEAD~1) 125 'Actions' internal
    note (g rev-parse HEAD) 126 'Dependencies' internal
    note (g rev-parse $'($reviewed)^') 127 'Keep trackpad clicks on the line you saw before Neovim scrolled' fix
    note $reviewed 128 'Follow announced Neovim restarts after a Linux socket reset' fix
    let breaking = (g rev-parse $'($reviewed)~2')
    note $breaking 122 'Follow Neovim’s ui2 layout and keep edits visible across session changes' breaking 'Adjust Neovim’s ui2 message targets instead of relying on Nina’s old command box, message card or docked pager.
Try `:set cmdheight=1` to reserve a row for short messages.
If a window now fits fewer rows or columns, remove its font or line spacing override to inherit the editor’s metrics.'
    let base = (commit 'Fix reattachment')
    note $base 999 'Restore grids on reattachment' fix
    g push -q origin main $'($old_head):($branch)' | ignore

    let refused = (^nu --no-config-file $verifier --repo bugabinga/nina $reviewed $old_head --merged $rejected | complete)
    check ($refused.exit_code != 0 and ($refused.stderr | str contains 'QA rejected')) 'Publisher accepted #124.'
    # A tag created after checkout must also stop the bot before it changes the branch.
    g --git-dir $origin update-ref refs/tags/v1.0.0 $rejected | ignore
    let tagged = (^nu --no-config-file $script --repo bugabinga/nina --sync | complete)
    check ($tagged.exit_code != 0 and (g ls-remote origin $branch | split row (char tab) | first) == $old_head) 'Replaced a tagged release.'
    g --git-dir $origin update-ref -d refs/tags/v1.0.0 $rejected | ignore
    let synced = (^nu --no-config-file $script --repo bugabinga/nina --sync | complete)
    check ($synced.exit_code == 0) $synced.stderr
    let head = (g ls-remote origin $branch | split row (char tab) | first)
    let draft = (open $env.FAKE_STATE)
    check ($draft.draft and $draft.title == 'Release v1.0.0' and ($draft.body | str contains $baseline) and ($draft.body | str contains $rejected)) 'Replacement draft lost its baseline or rejection audit.'
    check ((g diff --name-only $base $head) == '.github/nina-release.md') 'Expected a notes-only replacement.'
    let squash = (g commit-tree (g rev-parse $'($head)^{tree}') -p $base -m 'Replacement')
    let args = [--repo bugabinga/nina $base $head --merged $squash]
    let proof = (^nu --no-config-file $verifier ...$args | complete)
    check ($proof.exit_code == 0) $proof.stderr
    let release = ($proof.stdout | from json)
    check ($release.version == '1.0.0' and ($release.public_notes | str contains 'Migration: Adjust Neovim')) 'Replacement lost its version or migration.'
    check (($release.public_notes | parse --regex '/pull/(?P<pr>\d+)' | get pr) == ['122' '127' '128' '999']) 'Replacement lost a change or published an audit entry.'
    g update-ref refs/tags/v1.0.0 $rejected | ignore
    let conflict = (^nu --no-config-file $verifier ...$args | complete)
    check ($conflict.exit_code != 0 and ($conflict.stderr | str contains 'already tagged')) 'Accepted a tag on #124 as a replacement retry.'
    g update-ref -d refs/tags/v1.0.0 $rejected | ignore
    g update-ref refs/tags/v1.0.0 $squash | ignore
    let retry = (^nu --no-config-file $verifier ...$args | complete)
    check ($retry.exit_code == 0 and $retry.stdout == $proof.stdout) 'Cannot resume publication on the exact replacement tag.'
    g update-ref -d refs/tags/v1.0.0 $squash | ignore
    note $reviewed 128 'Edited after review' fix
    let changed = (^nu --no-config-file $script --repo bugabinga/nina | complete)
    check ($changed.exit_code != 0 and ($changed.stderr | str contains 'snapshots')) 'Reused changed release snapshots.'
}

def main [] {
    let script = ($env.NINA_PREVIEW_SCRIPT? | default ($env.FILE_PWD | path join ../release/preview.nu) | path expand)
    let temp = (mktemp -d)
    let start = $env.PWD
    try {
        let default_repo = ($temp | path join default-range)
        mkdir $default_repo
        cd $default_repo
        g init -q -b main | ignore
        g config user.name Test | ignore
        g config user.email test@example.org | ignore
        g fetch -q ($env.FILE_PWD | path join ../.. | path expand) $DEFAULT_BASE | ignore
        g checkout -q -B main FETCH_HEAD | ignore
        let default_gap = (commit 'after initial handoff')
        let default_preview = (^nu --no-config-file $script --repo example/nina | complete)
        check ($default_preview.exit_code == 0) $default_preview.stderr
        check (($default_preview.stdout | str contains $DEFAULT_BASE) and ($default_preview.stdout | str contains $default_gap) and ($default_preview.stdout | str contains 'initial handoff')) 'Default baseline or prehistory missing.'
        let setup = '0d6845893f6747afc523639dc5c2e6ce3893c288'
        g fetch -q ($env.FILE_PWD | path join ../.. | path expand) $setup | ignore
        let bootstrap = (^nu --no-config-file $script --repo bugabinga/nina --head $setup | complete)
        check ($bootstrap.exit_code == 0) $bootstrap.stderr
        check (($bootstrap.stdout | split row 'internal setup before capture' | length) == 3) 'Both setup merges must be audited.'
        check (not ($bootstrap.stdout | str contains 'Incomplete:')) 'Both known setup merges should be accounted for.'
        g checkout -q --detach $setup | ignore
        let missing = (commit 'unrecorded change')
        let incomplete = (^nu --no-config-file $script --repo bugabinga/nina | complete)
        check ($incomplete.stdout | str contains $missing) 'An unrelated missing snapshot must still block release.'
        let repo = ($temp | path join repo)
        mkdir $repo
        cd $repo
        g init -q -b main | ignore
        g config user.name Test | ignore
        g config user.email test@example.org | ignore
        '[workspace]
members = ["crates/nina", "crates/nina-core"]

[workspace.package]
version = "0.1.0-dev"
' | save Cargo.toml
        for name in [nina nina-core] {
            mkdir $'crates/($name)'
            $'[package](char nl)name = "($name)"(char nl)version.workspace = true(char nl)' | save $'crates/($name)/Cargo.toml'
        }
        'version = 4

[[package]]
name = "nina"
version = "0.1.0-dev"

[[package]]
name = "nina-core"
version = "0.1.0-dev"

[[package]]
name = "unrelated"
version = "0.1.0-dev"
source = "registry+https://github.com/rust-lang/crates.io-index"
' | save Cargo.lock
        g add . | ignore
        let base = (commit baseline)
        let missing = (commit unclassified)
        let empty = (invoke $script $base)
        check ($empty.exit_code == 0) $empty.stderr
        check ($empty.stdout | str contains $missing) 'Missing note must be reported.'
        let no_candidate = (invoke $script $base --sync)
        check ($no_candidate.exit_code == 0 and ($no_candidate.stdout | str contains 'No classified merges')) 'No candidate for zero snapshots.'
        let partial = (^nu --no-config-file $script --repo example/nina --baseline $base | complete)
        check ($partial.exit_code != 0) 'Partial baseline override must fail.'
        let fix = (commit fix)
        note $fix 10 'Fix [link](https://evil.invalid) <script>' fix
        check ((invoke $script $base).stdout | str contains '**1.2.4**') 'Fix must bump patch.'
        let internal = (commit internal)
        note $internal 11 'Private audit title' internal
        let feature = (commit feature)
        note $feature 15 'New feature' feature
        check ((invoke $script $base).stdout | str contains '**1.3.0**') 'Feature must bump minor.'
        let breaking = (commit breaking)
        note $breaking 12 'Breaking change' breaking 'Use new API'
        let duplicate = (commit duplicate)
        note $duplicate 10 'Fix [link](https://evil.invalid) <script>' fix
        let preview = (invoke $script $base)
        check ($preview.exit_code == 0) $preview.stderr
        check ($preview.stdout | str contains '**2.0.0**') 'Breaking change must bump major.'
        check (($preview.stdout | split row 'https://github.com/example/nina/pull/10' | length) == 2) 'Duplicate PR must render once.'
        let shared = (public-entry {number: 12, title: 'Breaking change', kind: breaking, migration: 'Use new API'} example/nina)
        check ($preview.stdout | str contains $shared) 'Shared public renderer output missing.'
        check ($preview.stdout | str contains "\n  - Migration: Use new API") 'Migration must render on its own Markdown line.'
        check ($preview.stdout | str contains '## Audit (not release notes)') 'Audit section missing.'
        check (not ($preview.stdout | str contains 'Private audit title')) 'Internal title leaked.'
        check ($preview.stdout | str contains '/pull/11') 'Internal PR trace missing.'
        check (not ($preview.stdout | str contains '<script>')) 'Unsafe title.'
        let again = (invoke $script $base)
        check ($again.stdout == $preview.stdout) 'Repeated preview changed.'
        g init --bare -q ($temp | path join remote.git) | ignore
        g remote add origin ($temp | path join remote.git) | ignore
        g push -q origin main | ignore
        let bin = ($temp | path join bin)
        mkdir $bin
        let gh = ($bin | path join gh)
        r#'
#!/usr/bin/env -S nu --no-config-file

def --wrapped main [...args: string] {
    if $args.0 == 'pr' {
        if $args != ['pr' 'ready' '1' '--undo' '--repo' 'example/nina'] { exit 2 }
        open $env.FAKE_STATE | upsert draft true | to json -r | save -f $env.FAKE_STATE
        return
    }
    let method = if $args.1 == '--method' { $args.2 } else { $args.3? | default 'GET' }
    let path = if $args.1 == '--method' { $args.3 } else { $args.1 }
    let state_path = $env.FAKE_STATE
    mut state = if ($state_path | path exists) { open $state_path } else { null }
    if ($path | str contains '/statuses/') or ($method == 'GET' and $path == 'repos/example/nina/pulls/1') {
        if $env.GH_TOKEN? != 'fixture-token' { exit 3 }
        if ($path | str contains '/statuses/') {
            let data = (open --raw /dev/stdin | from json)
            $"($path) ($data.state) ($data.context)\n" | save --append $env.FAKE_STATUS
            print '{}'
        } else {
            let live = if $args.1 == '--method' {
                let sha = (^git ls-remote --heads origin refs/heads/automation/nina-release-preview | split row (char tab) | first)
                $state | upsert head.sha $sha
            } else { $state }
            $live | to json -r | print
        }
    } else if $path == 'repos/example/nina/pulls?state=open&base=main&per_page=100' {
        [[$state]] | to json -r | print
    } else if ($path | str ends-with "/labels/automation%3Arelease") {
        if not ($env.FAKE_LABEL | path exists) { print -e "HTTP 404"; exit 1 }
        {name: "automation:release"} | to json -r | print
    } else if $path == "repos/example/nina/labels" {
        let data = (open --raw /dev/stdin | from json)
        if $data.name != "automation:release" { exit 2 }
        "registered" | save -f $env.FAKE_LABEL
        {name: "automation:release"} | to json -r | print
    } else if ($path | str ends-with "/issues/1/labels") {
        let data = (open --raw /dev/stdin | from json)
        if $data.labels != ["automation:release"] { exit 2 }
        $state = ($state | upsert labels [other "automation:release"])
        $state | to json -r | save -f $state_path
        [{name: other} {name: "automation:release"}] | to json -r | print
    } else if ($path | str contains '/releases/tags/') {
        if not ($env.FAKE_PUBLISHED | path exists) { print -e 'HTTP 404'; exit 1 }
        {tag_name: ($path | split row '/' | last), draft: false, prerelease: false, published_at: '2026-01-01'} | to json -r | print
    } else if $method == "GET" {
        if $state == null or ($state | get -o state | default '') == 'closed' { print "[]" } else {
            let sha = (^git ls-remote --heads origin refs/heads/automation/nina-release-preview | split row "\t" | first)
            [($state | upsert head.sha $sha)] | to json -r | print
        }
    } else {
        let data = (open --raw /dev/stdin | from json)
        if ($env.FAKE_FAILURE | path exists) and (open --raw $env.FAKE_FAILURE) == $method {
            rm $env.FAKE_FAILURE
            print -e $"Injected PR ($method) failure"
            exit 1
        }
        if $method == "POST" {
            if $data.draft != true or $data.base != "main" or $data.head != "automation/nina-release-preview" { exit 2 }
            $state = {number: 1, user: {login: "github-actions[bot]"}, draft: true, head: {sha: "", ref: $data.head, repo: {full_name: "example/nina"}}, base: {ref: $data.base}, title: $data.title, body: $data.body}
        } else { $state = ($state | upsert body $data.body | upsert title $data.title) }
        $state | to json -r | save -f $state_path
        $state | to json -r | print
    }
}
'# | str trim --left | save -f $gh
        ^chmod +x $gh
        with-env {PATH: ($env.PATH | prepend $bin), FAKE_STATE: ($temp | path join state.json), FAKE_LABEL: ($temp | path join label), FAKE_PUBLISHED: ($temp | path join published), FAKE_STATUS: ($temp | path join statuses), FAKE_FAILURE: ($temp | path join failure), GH_TOKEN: 'fixture-token'} {
            let first_run = (invoke $script $base --sync)
            check ($first_run.exit_code == 0) $first_run.stderr
            let state = (open ($temp | path join state.json))
            check ('automation:release' in $state.labels and 'other' in $state.labels) 'Labels not retained.'
            check ($state.body | str contains '/pull/10') 'Draft body lacks notes.'
            let branch = 'refs/heads/automation/nina-release-preview'
            let first = (g ls-remote origin $branch | split row "\t" | first)
            let rerun = (invoke $script $base --sync)
            check ($rerun.exit_code == 0) $rerun.stderr
            check ((g ls-remote origin $branch | split row "\t" | first) == $first) 'Repeat changed candidate commit.'
            let next = (commit next)
            note $next 13 'Next fix' fix
            g push -q origin main | ignore
            let update = (invoke $script $base --sync)
            check ($update.exit_code == 0) $update.stderr
            let second = (g ls-remote origin $branch | split row "\t" | first)
            g fetch -q origin $second | ignore
            g merge-base --is-ancestor $first $second | ignore
            g merge-base --is-ancestor $next $second | ignore
            let large = (commit large)
            note $large 14 ('' | fill -c A -w 61000) feature
            g push -q origin main | ignore
            let oversized = (invoke $script $base --sync)
            check ($oversized.exit_code == 0) $oversized.stderr
            let full = (g ls-remote origin $branch | split row "\t" | first)
            g fetch -q origin $full | ignore
            g merge-base --is-ancestor $large $full | ignore
            check ((open ($temp | path join state.json)).body | str contains 'exceeds the PR body limit') 'Large body fallback missing.'
            check ((g show $'($full):.github/nina-release-preview.md') | str contains ('' | fill -c A -w 61000)) 'Full notes missing from candidate.'
            let state = (open $env.FAKE_STATE)
            $state | upsert user.login intruder | to json -r | save -f $env.FAKE_STATE
            let rejected = (invoke $script $base --sync)
            check ($rejected.exit_code != 0) 'Unowned draft accepted.'
            check ((g ls-remote origin $branch | split row "\t" | first) == $full) 'Unowned branch changed.'
            $state | upsert body $'($state.body) changed' | to json -r | save -f $env.FAKE_STATE
            check ((invoke $script $base --sync).exit_code != 0) 'Edited PR body accepted.'
            $state | to json -r | save -f $env.FAKE_STATE

            let not_eligible = (enabled-preview $script $base --sync)
            check ($not_eligible.exit_code == 0) $not_eligible.stderr
            check ((g ls-remote origin $branch | split row "\t" | first) == $full) 'Opt-in overlooked an unclassified change.'
            note $missing 9 'Reviewed historical change' internal
            let opted_out = (invoke $script $base --sync)
            check ($opted_out.exit_code == 0) $opted_out.stderr
            let preview_head = (g ls-remote origin $branch | split row (char tab) | first)
            check ((g diff --name-only $large $preview_head) == '.github/nina-release-preview.md') 'Complete history alone produced a release candidate.'
            let candidate = (enabled-preview $script $base --sync)
            check ($candidate.exit_code == 0) $candidate.stderr
            let state = (open $env.FAKE_STATE)
            check ($state.title == 'Release v2.0.0' and $state.draft) 'Candidate must be versioned and remain draft.'
            let reviewed = (g ls-remote origin $branch | split row "\t" | first)
            g fetch -q origin $reviewed | ignore
            let workspace = (g show $'($reviewed):Cargo.toml' | from toml)
            let packages = (g show $'($reviewed):Cargo.lock' | from toml | get package)
            check ($workspace.workspace.package.version == '2.0.0') 'Workspace version was not set.'
            check (($packages | where name =~ '^nina' | get version) == ['2.0.0' '2.0.0']) 'Workspace lock entries were not set.'
            check (($packages | where name == unrelated | get 0.version) == '0.1.0-dev') 'Unrelated lock entry changed.'
            let verifier = ($script | path dirname | path join verify-candidate.nu)
            let tree = (g rev-parse $'($reviewed)^{tree}')
            let merged = (g commit-tree $tree -p $large -m 'Squash candidate')
            let proof = (verify $verifier $base $large $reviewed --merged $merged)
            check ($proof.exit_code == 0) $proof.stderr
            let release = ($proof.stdout | from json)
            check ($release.version == '2.0.0' and ($release.public_notes | str contains 'Migration: Use new API')) 'Verifier lost version or migration.'
            check (not ($release.public_notes | str contains '/pull/11')) 'Public notes contain internal PR.'
            check ((verify $verifier $base $next $reviewed --merged $merged).exit_code != 0) 'Candidate accepted against the wrong base.'
            let bad_merge = (g commit-tree (g rev-parse $'($large)^{tree}') -p $large -m 'Wrong squash')
            check ((verify $verifier $base $large $reviewed --merged $bad_merge).exit_code != 0) 'Different squash tree accepted.'
            let pr = ($state | upsert draft false | upsert state open | upsert base.repo.full_name 'example/nina' | upsert head.sha $reviewed | update labels {|r| $r.labels | each {|name| {name: $name} } })
            $pr | to json -r | save -f $env.FAKE_STATE
            g push -q origin $'($reviewed):refs/pull/1/head' refs/notes/nina-release | ignore
            let live = (run-record $temp live preview $base 'true' $pr)
            check ($live.exit_code == 0) $live.stderr
            let statuses = (open --raw $env.FAKE_STATUS)
            check ($statuses | str contains $'statuses/($reviewed) success nina/release-classification') 'Verified candidate did not receive success on its head.'
            let disabled = (run-record $temp disabled preview $base 'false' $pr)
            check ($disabled.exit_code != 0 and ($disabled.stderr | str contains 'candidates are disabled')) 'Disabled repository accepted a candidate.'
            let edited = ($pr | update body {|r| $'($r.body) edited' })
            $edited | to json -r | save -f $env.FAKE_STATE
            let live_edit = (run-record $temp edited-preview preview $base 'true' $pr)
            check ($live_edit.exit_code != 0 and ($live_edit.stderr | str contains 'body differs')) 'Edited live body passed classification.'
            let impostor = ($pr | upsert head.ref 'feature' | upsert labels [{name: 'automation:release'} {name: 'release:fix'}])
            $impostor | to json -r | save -f $env.FAKE_STATE
            let label_only = (run-record $temp impostor preview $base 'true' $impostor)
            check ($label_only.exit_code != 0 and ($label_only.stderr | str contains 'ordinary classification')) 'Label impostor passed classification.'
            $pr | to json -r | save -f $env.FAKE_STATE
            g reset --hard $merged | ignore
            g push -q origin main | ignore
            let stale = (run-record $temp stale preview $base 'true' $pr)
            # W_9 L28: current candidate checks are required, so a candidate whose reviewed main moved is refused.
            check ($stale.exit_code != 0 and ($stale.stderr | str contains 'main advanced') and ($stale.stderr | str contains 'refresh it')) 'Candidate kept classification against a stale base.'
            let closed = ($pr | upsert state closed | upsert merged true | upsert merge_commit_sha $merged)
            let edited_closed = ($closed | update body {|r| $'($r.body) edited' })
            $edited_closed | to json -r | save -f $env.FAKE_STATE
            check ((verify $verifier $base $large $reviewed --merged $merged --pr-json $env.FAKE_STATE).exit_code != 0) 'Publication verifier accepted the edited body.'
            let merge_edit = (run-record $temp edited-capture capture $base 'true' $closed)
            check ($merge_edit.exit_code != 0 and ($merge_edit.stderr | str contains 'body differs')) 'Edited closed PR passed capture.'
            $closed | to json -r | save -f $env.FAKE_STATE
            let checked = (verify $verifier $base $large $reviewed --merged $merged --pr-json $env.FAKE_STATE)
            check ($checked.exit_code == 0 and $checked.stdout == $proof.stdout) 'Publication verifier rejected trusted merged PR metadata.'
            let notes_before = (g ls-remote origin refs/notes/nina-release)
            let recorded = (run-record $temp captured capture $base 'true' $closed)
            check ($recorded.exit_code == 0) $recorded.stderr
            check ((g ls-remote origin refs/notes/nina-release) == $notes_before) 'Candidate squash created an ordinary merge note.'
            rm $env.FAKE_STATE
            let maintenance = (commit maintenance)
            note $maintenance 50 'Maintenance only' internal
            g push -q origin main | ignore
            check ((enabled-preview $script $base --sync).exit_code != 0) 'Started another candidate before prior release was tagged.'
            g -c tag.gpgSign=false tag -a -m 'Fixture release' v2.0.0 $merged | ignore
            check ((enabled-preview $script $base --sync).exit_code != 0) 'Treated a tag as publication.'
            'published' | save $env.FAKE_PUBLISHED
            'POST' | save $env.FAKE_FAILURE
            let create_failed = (enabled-preview $script $base --sync)
            check ($create_failed.exit_code != 0 and ($create_failed.stderr | str contains 'Injected PR POST failure')) 'Candidate creation did not reach the simulated POST failure.'
            check (not ($env.FAKE_STATE | path exists)) 'Failed POST created a PR.'
            let orphan = (g ls-remote origin $branch | split row (char tab) | first)
            check ($orphan != $reviewed) 'POST failed before the candidate push.'
            let parents = (g show -s --format=%P $orphan | split row ' ' | each {|sha| ['-p' $sha] } | flatten)
            let wrong_tree = (g ls-tree $maintenance -- Cargo.toml | ^git mktree | str trim)
            let forged = (g commit-tree $wrong_tree ...$parents -m (g show -s --format=%B $orphan))
            g push -q origin $'($forged):refs/heads/forgery-fixture' | ignore
            let bare = ($temp | path join remote.git)
            g --git-dir $bare update-ref $branch $forged $orphan | ignore
            let arbitrary_orphan = (enabled-preview $script $base --sync)
            check ($arbitrary_orphan.exit_code != 0 and ($arbitrary_orphan.stderr | str contains 'unexpected paths')) $'Wrong result for a forged orphan with the right receipt but the wrong tree: ($arbitrary_orphan.stderr)'
            check (not ($env.FAKE_STATE | path exists)) 'Rejected orphan still created a PR.'
            g --git-dir $bare update-ref $branch $orphan $forged | ignore
            let next_release = (enabled-preview $script $base --sync)
            check ($next_release.exit_code == 0) $next_release.stderr
            let second_head = (g ls-remote origin $branch | split row "\t" | first)
            check ($second_head == $orphan) 'POST retry did not reuse the independently verified head.'
            let maintenance_proof = (verify $verifier $base $maintenance $second_head)
            check ($maintenance_proof.exit_code == 0) $maintenance_proof.stderr
            let second_release = ($maintenance_proof.stdout | from json)
            check ($second_release.version == '2.0.1' and $second_release.public_notes == "Maintenance release.\n") 'Maintenance did not cut a fresh patch release.'
            open $env.FAKE_STATE | upsert draft false | upsert head.sha $second_head | to json -r | save -f $env.FAKE_STATE
            let newer = (commit newer)
            note $newer 51 'Fix after candidate review' fix
            g push -q origin main | ignore
            'PATCH' | save $env.FAKE_FAILURE
            let update_failed = (enabled-preview $script $base --sync)
            check ($update_failed.exit_code != 0 and ($update_failed.stderr | str contains 'Injected PR PATCH failure')) 'Candidate refresh did not reach the simulated PATCH failure.'
            let pending = (g ls-remote origin $branch | split row (char tab) | first)
            let old_pr = (open $env.FAKE_STATE)
            check ($pending != $second_head and $old_pr.draft) 'PATCH failure should leave a pushed candidate and an old draft body.'
            $old_pr | update body {|pr| $'($pr.body) edited' } | to json -r | save -f $env.FAKE_STATE
            let edit_during_retry = (enabled-preview $script $base --sync)
            check ($edit_during_retry.exit_code != 0 and ($edit_during_retry.stderr | str contains 'pre-push draft')) 'Recovery overwrote tampered pre-push metadata.'
            check ((g ls-remote origin $branch | split row (char tab) | first) == $pending) 'Ref changed on rejected recovery.'
            $old_pr | to json -r | save -f $env.FAKE_STATE
            let latest = (commit 'main advanced while candidate metadata was stale')
            note $latest 52 'Another fix on main' fix
            g push -q origin main | ignore
            let refreshed = (enabled-preview $script $base --sync)
            check ($refreshed.exit_code == 0) $refreshed.stderr
            let refreshed_head = (g ls-remote origin $branch | split row (char tab) | first)
            check ($refreshed_head != $pending and (open $env.FAKE_STATE).draft) 'Retry did not refresh the existing draft to current main.'
            g merge-base --is-ancestor $pending $refreshed_head | ignore
            let recovered = (verify $verifier $base $latest $refreshed_head)
            check ($recovered.exit_code == 0) $recovered.stderr
            check (($recovered.stdout | from json | get public_notes) | str contains '/pull/52') 'Recovered candidate omitted changes on current main.'

            # A candidate merged after main advanced squashes onto the wrong base. Nothing may treat that
            # squash as a release; the next sync rebuilds the candidate with the commits it would drop.
            let late = (commit 'merged while the candidate was open')
            note $late 53 'Late fix merged before the candidate' fix
            g push -q origin main | ignore
            let stale_squash = (g commit-tree (g rev-parse $'($refreshed_head)^{tree}') -p $late -m 'Squash of a stale candidate')
            let after = (g commit-tree (g rev-parse $'($stale_squash)^{tree}') -p $stale_squash -m 'Merged after the stale squash')
            note $after 54 'Fix merged after the stale squash' fix
            g push -q origin $'($after):refs/heads/main' | ignore
            g reset --hard $after | ignore
            let stale_pr = ($pr | upsert state closed | upsert merged true | upsert merge_commit_sha $stale_squash | upsert head.sha $refreshed_head)
            $stale_pr | to json -r | save -f $env.FAKE_STATE
            g push -q origin $'($refreshed_head):refs/pull/1/head' refs/notes/nina-release | ignore
            let stale_verify = (verify $verifier $base $late $refreshed_head --merged $stale_squash)
            check ($stale_verify.exit_code != 0 and ($stale_verify.stderr | str contains 'main advanced') and ($stale_verify.stderr | str contains 'supersedes')) $'Stale squash accepted as a release: ($stale_verify.stderr)'
            # The record job records nothing, succeeds, and lets the following Release preview supersede the squash.
            let stale_capture = (run-record $temp stale-capture capture $base 'true' $stale_pr)
            check ($stale_capture.exit_code == 0 and ($stale_capture.stdout | str contains 'supersedes')) $'Stale squash capture must hand over to the preview: ($stale_capture.stderr) ($stale_capture.stdout)'
            check ((^git notes --ref=refs/notes/nina-release show $stale_squash | complete).exit_code != 0) 'Stale squash created an ordinary merge note.'
            let superseded = (enabled-preview $script $base --sync)
            check ($superseded.exit_code == 0) $superseded.stderr
            let rebuilt = (g ls-remote origin $branch | split row (char tab) | first)
            g fetch -q origin $rebuilt | ignore
            let rebuilt_parents = (g show -s --format=%P $rebuilt | split row ' ')
            check ($refreshed_head in $rebuilt_parents and $after in $rebuilt_parents) 'Rebuilt candidate must continue the merged branch head on current main.'
            let rebuilt_notes = (g show $'($rebuilt):.github/nina-release.md')
            check (($rebuilt_notes | str contains '/pull/53') and ($rebuilt_notes | str contains '/pull/54')) 'Rebuilt candidate omitted a change the stale squash would have dropped.'
            check ($rebuilt_notes | str contains $stale_squash) 'Rebuilt candidate did not audit the superseded squash.'
            check ((g diff --name-only $after $rebuilt) == '.github/nina-release.md') 'Rebuilt candidate must keep the version the stale squash already set on main.'
            let rebuilt_proof = (verify $verifier $base $after $rebuilt)
            check ($rebuilt_proof.exit_code == 0) $rebuilt_proof.stderr
            let rebuilt_release = ($rebuilt_proof.stdout | from json)
            check ($rebuilt_release.version == '2.0.1' and ($rebuilt_release.public_notes | str contains '/pull/54')) 'Rebuilt candidate lost the version or a late fix.'
            let rebuilt_pr = (open $env.FAKE_STATE)
            check ($rebuilt_pr.title == 'Release v2.0.1' and $rebuilt_pr.draft) 'Rebuilt candidate must reopen as a draft.'
            check ((enabled-preview $script $base --sync).exit_code == 0) 'A repeated sync after recovery must be a no-op.'
            check ((g ls-remote origin $branch | split row (char tab) | first) == $rebuilt) 'Repeated sync changed the rebuilt candidate.'

            with-env {NINA_RELEASE_ENABLED: 'true', FAKE_STATE: ($temp | path join replacement.json)} {
                test-rejected-release $temp $script $verifier
            }
        }
        note $duplicate 10 'Conflict' fix
        check ((invoke $script $base --head $duplicate).exit_code != 0) 'Conflicting snapshot accepted.'
        print 'release preview integration tests passed'
    } catch {|err| cd $start; rm -rf $temp; error make $err }
    cd $start
    rm -rf $temp
}
