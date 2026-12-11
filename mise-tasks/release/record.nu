#!/usr/bin/env -S nu --no-config-file
#MISE description="Classify a PR or capture its reviewed merge record"

use ../../scripts/release-entry.nu public-entry

const NOTES = 'refs/notes/nina-release'
const CONTEXT = 'nina/release-classification'

def fail [message: string] { error make {msg: $message} }

def --wrapped git [...args: string] {
    let result = (^git ...$args | complete)
    if $result.exit_code != 0 { fail $'git ($args.0) failed' }
    $result.stdout | str trim
}

def --wrapped git-result [...args: string] { ^git ...$args | complete }

def --wrapped gh [...args: string] {
    let result = (^gh api ...$args | complete)
    if $result.exit_code != 0 { fail 'GitHub API request failed' }
    $result.stdout
}

def status [repo: string, sha: string, state: string, description: string] {
    let payload = ({state: $state, context: $CONTEXT, description: $description} | to json --raw)
    let result = ($payload | ^gh api $'repos/($repo)/statuses/($sha)' --method POST --input - | complete)
    if $result.exit_code != 0 { fail 'GitHub status write failed' }
}

export def classify [event: record] {
    let pr = $event.pull_request
    let repo = $event.repository.full_name
    let head_repo = ($pr.head.repo.full_name? | default '')
    let head_ref = ($pr.head.ref? | default '')
    if $head_ref == '' or $head_repo == '' { fail 'PR head repository and branch are required' }
    if $head_ref == 'automation/nina-release-preview' and ($head_repo | str lowercase) == ($repo | str lowercase) { fail 'reserved release-preview PR cannot use ordinary classification' }
    let number = $pr.number
    if ($number | describe) != 'int' or $number <= 0 { fail 'invalid PR number' }
    let title = $pr.title
    if ($title | describe) != 'string' or ($title | str trim | is-empty) or ($title =~ '[\r\n]') or not ($title =~ '[\p{L}]') { fail 'title must be a human-readable single line' }
    let labels = ($pr.labels | get name | where {|x| $x | str starts-with 'release:' })
    let valid = ['release:breaking' 'release:feature' 'release:fix' 'release:internal']
    if ($labels | length) != 1 or $labels.0 not-in $valid { fail 'exactly one known release:* label is required' }
    let kind = ($labels.0 | str replace 'release:' '')
    mut migration = ''
    if $kind == 'breaking' {
        let body = ($pr.body? | default '')
        let matches = ($body | parse --regex '(?ms)^## Migration[\t ]*\r?\n(?P<note>.*?)(?:^#{1,2}[\t ]+|\z)')
        if ($matches | is-empty) { fail 'breaking changes require a ## Migration heading' }
        $migration = ($matches.0.note | str replace --all --regex '(?s)<!--.*?-->' '' | str trim)
        if ($migration | is-empty) or ($migration =~ '(?i)^[\s*_`~\-\[\]().:!]*(tbd|todo|n/?a|none|placeholder|coming soon)[\s*_`~\-\[\]().:!]*$') { fail 'migration text is required, not a placeholder' }
    }
    {number: $number, title: ($title | str trim), kind: $kind, migration: $migration}
}

export def capture [event: record, record: record] {
    let pr = $event.pull_request
    let sha = ($pr.merge_commit_sha? | default '')
    if ($event.action? != 'closed') or ($pr.merged? != true) or ($pr.base.ref? != 'main') or not ($sha =~ '^[0-9a-f]{40}$') { fail 'capture requires a merged PR targeting main with a valid merge SHA' }
    git fetch origin '+refs/heads/main:refs/remotes/origin/main' | ignore
    if (git-result merge-base --is-ancestor $sha refs/remotes/origin/main).exit_code != 0 { fail 'merge commit is not reachable from trusted main' }
    let content = ($record | to json --raw)
    for _ in 1..5 {
        let remote = (git ls-remote --refs origin $NOTES)
        if $remote != '' { git fetch origin $'+($NOTES):($NOTES)' | ignore } else { git update-ref -d $NOTES | ignore }
        let existing = (git-result notes $'--ref=($NOTES)' show $sha)
        if $existing.exit_code == 0 {
            let old = (try { $existing.stdout | from json } catch { fail 'existing note is not valid JSON' })
            if $old != $record { fail 'merge record already exists with different metadata' }
            return
        }
        git notes $'--ref=($NOTES)' add -m $content $sha | ignore
        let pushed = (git-result push origin $'($NOTES):($NOTES)')
        if $pushed.exit_code == 0 { return }
    }
    fail 'could not push merge record after retries'
}

def read-pr [repo: string, number: int] {
    let pr = (gh $'repos/($repo)/pulls/($number)' | from json)
    if $pr.number != $number or not ($pr.head.sha =~ '^[0-9a-f]{40}$') { fail 'invalid live PR identity or head SHA' }
    $pr
}

def resolve-repo [explicit?: string] {
    let from_arg = ($explicit | default '' | str trim)
    if $from_arg != '' { return $from_arg }
    for key in ['GH_REPO' 'GITHUB_REPOSITORY'] {
        let val = ($env | get -o $key | default '' | str trim)
        if $val != '' { return $val }
    }
    let res = (^gh repo view --json nameWithOwner --jq .nameWithOwner | complete)
    if $res.exit_code != 0 { fail 'could not determine GitHub repository; pass --repo OWNER/REPO or set GH_REPO' }
    $res.stdout | str trim
}

export def preview-pr [number: int, repo?: string] {
    if $number <= 0 { fail 'invalid PR number' }
    let full_repo = (resolve-repo $repo)
    if not ($full_repo =~ '^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$') { fail 'invalid GitHub repository name' }
    let pr = (read-pr $full_repo $number)
    if $pr.base.ref != 'main' or $pr.draft? == true { fail 'PR must target main and not be draft' }
    public-entry (classify {repository: {full_name: $full_repo}, pull_request: $pr}) $full_repo
}

def pr-fingerprint [pr: record] {
    {
        number: $pr.number
        state: $pr.state
        draft: $pr.draft
        title: $pr.title
        body: ($pr.body? | default '')
        labels: ($pr.labels | get name | sort)
        base_ref: $pr.base.ref
        head_sha: $pr.head.sha
        head_ref: ($pr.head.ref? | default '')
        head_repo: ($pr.head.repo.full_name? | default '')
    }
}

export def preview-live [event: record] {
    let repo = $event.repository.full_name
    let number = $event.pull_request.number
    if not ($repo =~ '^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$') or ($repo | str lowercase) != ($env.GITHUB_REPOSITORY? | default '' | str lowercase) or ($number | describe) != 'int' or $number <= 0 { fail 'invalid event repository or PR number' }
    for _ in 1..3 {
        let pr = (read-pr $repo $number)
        let fp = (pr-fingerprint $pr)
        let sha = $pr.head.sha
        status $repo $sha pending 'Checking current PR metadata'
        let outcome = (try {
            if $pr.state != 'open' or $pr.base.ref != 'main' or $pr.draft != false { fail 'PR must be open, non-draft, and target main' }
            let record = (classify {repository: {full_name: $repo}, pull_request: $pr})
            {ok: true, text: (public-entry $record $repo)}
        } catch {|err| {ok: false, text: $err.msg} })
        if (pr-fingerprint (read-pr $repo $number)) != $fp { continue }
        if $outcome.ok { status $repo $sha success 'Classification valid' } else { status $repo $sha failure 'Classification invalid' }
        let latest = (try { read-pr $repo $number } catch {|err|
            status $repo $sha pending 'Could not recheck PR metadata'
            error make {msg: $err.msg}
        })
        if (pr-fingerprint $latest) != $fp {
            status $repo $sha pending 'PR metadata changed; rechecking'
            continue
        }
        if not $outcome.ok { fail $outcome.text }
        return $outcome.text
    }
    fail 'PR metadata kept changing; classification remains pending'
}

export def main [
    mode: string
    event_path?: string
    --pr: int              # Preview an existing PR read-only via `gh` (preview mode only)
    --repo: string         # GitHub repository `OWNER/REPO` when using `--pr`
] {
    let result = if $mode == 'preview' and $pr != null {
        if $event_path != null { fail 'pass either --pr or an event JSON path, not both' }
        preview-pr $pr $repo
    } else {
        if $pr != null { fail '--pr is only supported with preview' }
        let path = ($event_path | default ($env.GITHUB_EVENT_PATH? | default ''))
        if $path == '' { fail 'event JSON path, --pr <NUMBER>, or GITHUB_EVENT_PATH is required' }
        let event = (open --raw $path | from json)
        match $mode {
            'preview-live' => { preview-live $event }
            'preview' => {
                if $event.pull_request.base.ref != 'main' or $event.pull_request.draft? == true { fail 'PR must target main and not be draft' }
                public-entry (classify $event) $event.repository.full_name
            }
            'capture' => {
                let record = (classify $event)
                capture $event $record
                'Merge record captured.'
            }
            _ => { fail 'expected preview, preview-live or capture' }
        }
    }
    if ($env.GITHUB_STEP_SUMMARY? | default '') != '' { $'($result)\n' | save --append $env.GITHUB_STEP_SUMMARY }
    print $result
}
