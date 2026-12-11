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
def commit [message: string] { g commit -q --allow-empty -m $message; g rev-parse HEAD }
def note [sha: string, number: int, title: string, kind: string, migration: string = ''] {
    let data = ({number: $number, title: $title, kind: $kind, migration: $migration} | to json -r)
    g notes --ref=refs/notes/nina-release add -f -m $data $sha | ignore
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
        let repo = ($temp | path join repo)
        mkdir $repo
        cd $repo
        g init -q -b main | ignore
        g config user.name Test | ignore
        g config user.email test@example.org | ignore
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
    let method = ($args | get 2)
    let path = ($args | get 3)
    let state_path = $env.FAKE_STATE
    mut state = if ($state_path | path exists) { open $state_path } else { null }
    if ($path | str ends-with "/labels/automation%3Arelease") {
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
    } else if $method == "GET" {
        if $state == null { print "[]" } else {
            let sha = (^git ls-remote --heads origin refs/heads/automation/nina-release-preview | split row "\t" | first)
            [($state | upsert head.sha $sha)] | to json -r | print
        }
    } else {
        let data = (open --raw /dev/stdin | from json)
        if $method == "POST" {
            if $data.draft != true or $data.base != "main" or $data.head != "automation/nina-release-preview" { exit 2 }
            $state = {number: 1, user: {login: "github-actions[bot]"}, draft: true, head: {sha: ""}, body: $data.body}
        } else { $state = ($state | upsert body $data.body) }
        $state | to json -r | save -f $state_path
        $state | to json -r | print
    }
}
'# | str trim --left | save -f $gh
        ^chmod +x $gh
        with-env {PATH: ($env.PATH | prepend $bin), FAKE_STATE: ($temp | path join state.json), FAKE_LABEL: ($temp | path join label)} {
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
            let state = (open ($temp | path join state.json) | upsert user.login intruder)
            $state | to json -r | save -f ($temp | path join state.json)
            let rejected = (invoke $script $base --sync)
            check ($rejected.exit_code != 0) 'Unowned draft accepted.'
            check ((g ls-remote origin $branch | split row "\t" | first) == $full) 'Unowned branch changed.'
        }
        note $duplicate 10 'Conflict' fix
        check ((invoke $script $base).exit_code != 0) 'Conflicting snapshot accepted.'
        print 'release preview integration tests passed'
    } catch {|err| cd $start; rm -rf $temp; error make $err }
    cd $start
    rm -rf $temp
}
