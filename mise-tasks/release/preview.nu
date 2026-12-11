#!/usr/bin/env -S nu --no-config-file
#MISE description="Render release notes; pass --sync to update the draft PR"

use ../../scripts/release-entry.nu public-entry

const NOTES = 'refs/notes/nina-release'
const BRANCH = 'automation/nina-release-preview'
const FILE = '.github/nina-release-preview.md'
const MARKER = '<!-- nina-release-preview: managed draft; not publication authority -->'
const DEFAULT_BASE = 'ab535d8b7a988e4438c7aecb4d87da3c5a0c6251'

# Capture external failures rather than accepting partial Git or API output.
def checked [result: record] {
    if $result.exit_code != 0 { error make {msg: ($result.stderr | str trim)} }
    $result.stdout | str trim
}

def --wrapped git [...args: string] { checked (^git ...$args | complete) }

def api [repo: string, endpoint: string, method: string = 'GET', data: any = null] {
    let path = $'repos/($repo)/($endpoint)'
    let result = if $data == null {
        ^gh api --method $method $path | complete
    } else {
        $data | to json -r | ^gh api --method $method $path --input - | complete
    }
    checked $result | from json
}

def assemble [base: string, base_version: string, head: string, repo: string] {
    if not ($base =~ '^[0-9a-f]{40}$') { error make {msg: 'Baseline must be a full lowercase commit SHA.'} }
    if not ($base_version =~ '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$') { error make {msg: 'Base version must be plain semver.'} }
    if not ($repo =~ '^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$') { error make {msg: 'Invalid GitHub repository.'} }
    if (git rev-parse --verify $'($base)^{commit}') != $base { error make {msg: 'Baseline is not an exact commit.'} }
    let chain = (git rev-list --first-parent $head | lines)
    if $base not-in $chain { error make {msg: 'Baseline is not on first-parent history.'} }
    let commits = ($chain | take until {|sha| $sha == $base } | reverse)
    let notes = (git notes $'--ref=($NOTES)' list | lines | where {|line| $line != '' } | each {|line| $line | split row ' ' | last })
    mut records = []
    mut gaps = []
    for commit in $commits {
        if $commit not-in $notes { $gaps = ($gaps | append $commit); continue }
        let obj = (try { git notes $'--ref=($NOTES)' show $commit | from json } catch { error make {msg: $'Invalid release snapshot for ($commit).'} })
        let number = ($obj.number? | default null)
        let title = ($obj.title? | default null)
        let kind = ($obj.kind? | default null)
        let migration = ($obj.migration? | default null)
        if (($number | describe) != 'int' or $number <= 0 or ($title | describe) != 'string' or ($title | str trim) == '' or $kind not-in [breaking feature fix internal] or ($migration | describe) != 'string' or ($kind == 'breaking' and ($migration | str trim) == '')) {
            error make {msg: $'Invalid release snapshot for ($commit).'}
        }
        let record = {number: $number, title: $title, kind: $kind, migration: $migration}
        let previous = ($records | where number == $number)
        if not ($previous | is-empty) {
            if ($previous | first) != $record { error make {msg: $'Conflicting snapshots for PR #($number).'} }
        } else { $records = ($records | append $record) }
    }
    let parts = ($base_version | split row '.' | each {|v| $v | into int })
    let kinds = ($records | get -o kind | default [])
    let version = if 'breaking' in $kinds { $'(($parts | get 0) + 1).0.0' } else if 'feature' in $kinds { $'($parts | get 0).(($parts | get 1) + 1).0' } else if 'fix' in $kinds { $'($parts | get 0).($parts | get 1).(($parts | get 2) + 1)' } else { $base_version }
    let prehistory = if $base == $DEFAULT_BASE { ' (initial handoff)' } else { '' }
    mut output = [$MARKER '# Release preview' '' '**DRAFT ONLY: not ready to merge or publish.**' '' $'Proposed version: **($version)**' $"Baseline: `($base)` \(v($base_version)\)" $'History through the baseline is excluded prehistory($prehistory).' $'Main: `($head)`' '']
    for kind in [breaking feature fix] {
        let entries = ($records | where kind == $kind)
        $output = ($output | append $'## ($kind | str capitalize)' | append '')
        if ($entries | is-empty) { $output = ($output | append 'None.') } else {
            for record in $entries { $output = ($output | append (public-entry $record $repo)) }
        }
        $output = ($output | append '')
    }
    $output = ($output | append '## Audit (not release notes)' | append '')
    let internal = ($records | where kind == internal)
    if ($internal | is-empty) { $output = ($output | append 'None.') } else {
        for record in $internal { $output = ($output | append $"- [#($record.number)]\(https://github.com/($repo)/pull/($record.number)\)") }
    }
    $output = ($output | append '' | append '## Unclassified first-parent commits' | append '')
    if ($gaps | is-empty) { $output = ($output | append 'None.') } else {
        for gap in $gaps { $output = ($output | append $'- `($gap)`') }
        $output = ($output | append '' | append '**Incomplete: classify every listed commit before any future release.**')
    }
    {version: $version, body: (($output | append '') | str join "\n"), count: ($records | length)}
}

def sync [repo: string, head: string, candidate: record] {
    let owner = ($repo | split row '/' | first)
    let prs = (api $repo $'pulls?state=open&head=($owner)%3A($BRANCH | url encode)&base=main&per_page=100')
    if ($prs | length) > 1 { error make {msg: 'Multiple candidate PRs.'} }
    let remote = (git ls-remote --heads origin $'refs/heads/($BRANCH)')
    let pr = if ($prs | is-empty) { null } else { $prs | first }
    let parent = if $pr == null {
        if $remote != '' { error make {msg: 'Reserved branch exists without managed PR.'} }
        $head
    } else {
        let remote_sha = ($remote | split row "\t" | first)
        if ($pr.user.login? != 'github-actions[bot]' or $pr.draft? != true or not (($pr.body? | default '') | str contains $MARKER) or $remote == '' or $pr.head.sha? != $remote_sha) { error make {msg: 'Reserved branch or PR is not the expected bot-owned draft.'} }
        git fetch --no-tags origin $remote_sha | ignore
        $remote_sha
    }
    if (^git cat-file -e $'($head):($FILE)' | complete).exit_code == 0 { error make {msg: 'Reserved preview file already exists on main.'} }
    let temp = (mktemp -d)
    try {
        with-env {GIT_INDEX_FILE: ($temp | path join index), GIT_AUTHOR_NAME: 'github-actions[bot]', GIT_AUTHOR_EMAIL: '41898282+github-actions[bot]@users.noreply.github.com', GIT_COMMITTER_NAME: 'github-actions[bot]', GIT_COMMITTER_EMAIL: '41898282+github-actions[bot]@users.noreply.github.com'} {
            git read-tree $head | ignore
            let blob = (checked ($candidate.body | ^git hash-object -w --stdin | complete))
            git update-index --add --cacheinfo $'100644,($blob),($FILE)' | ignore
            let tree = (git write-tree)
            let ancestor = (^git merge-base --is-ancestor $head $parent | complete)
            if $ancestor.exit_code not-in [0 1] { error make {msg: 'Cannot verify main ancestry.'} }
            if ((git rev-parse $'($parent)^{tree}') != $tree or $ancestor.exit_code == 1) {
                let parents = if $ancestor.exit_code == 1 { ['-p' $parent '-p' $head] } else { ['-p' $parent] }
                let commit = (checked ('Refresh draft release preview' | ^git commit-tree $tree ...$parents | complete))
                git push origin $'($commit):refs/heads/($BRANCH)' | ignore
            }
        }
    } catch {|err| rm -rf $temp; error make $err }
    rm -rf $temp
    let description = if (($candidate.body | encode utf-8 | bytes length) > 60000) { $"($MARKER)\n\n**Draft preview only. Do not merge or publish.**\n\nPreview exceeds the PR body limit; see `($FILE)` for complete notes and gaps." } else { $candidate.body }
    let title = $"Release v($candidate.version) \(preview only\)"
    let updated = if $pr == null { api $repo pulls POST {title: $title, head: $BRANCH, base: main, body: $description, draft: true} } else { api $repo $'pulls/($pr.number)' PATCH {title: $title, body: $description} }
    let lookup = (^gh api --method GET $'repos/($repo)/labels/automation%3Arelease' | complete)
    if $lookup.exit_code != 0 {
        if not ($lookup.stderr | str contains 'HTTP 404') { error make {msg: $lookup.stderr} }
        api $repo labels POST {name: 'automation:release', color: 'C59AFF'} | ignore
    }
    let labels = (api $repo $'issues/($updated.number)/labels' POST {labels: ['automation:release']})
    if 'automation:release' not-in ($labels | get name) { error make {msg: 'GitHub did not add automation:release.'} }
}

def main [--baseline: string, --base-version: string, --head: string = 'HEAD', --repo: string, --sync] {
    let input_base = ($env.INPUT_BASELINE? | default '')
    let input_version = ($env.INPUT_VERSION? | default '')
    let var_base = ($env.VAR_BASELINE? | default '')
    let var_version = ($env.VAR_VERSION? | default '')
    let pair = if $baseline != null or $base_version != null { [$baseline $base_version] } else if $input_base != '' or $input_version != '' { [$input_base $input_version] } else if $var_base != '' or $var_version != '' { [$var_base $var_version] } else { [$DEFAULT_BASE '0.0.0'] }
    let base = ($pair | get 0 | default '')
    let base_version = ($pair | get 1 | default '')
    if $base == '' or $base_version == '' { error make {msg: 'Baseline and base version overrides must be provided together.'} }
    let repository = ($repo | default ($env.REPOSITORY? | default ($env.GITHUB_REPOSITORY? | default '')))
    let resolved_head = (git rev-parse --verify $'($head)^{commit}')
    let candidate = (assemble $base $base_version $resolved_head $repository)
    if not $sync { print -n $candidate.body } else if $candidate.count == 0 { print 'No classified merges; no candidate created or refreshed.' } else { sync $repository $resolved_head $candidate }
}
