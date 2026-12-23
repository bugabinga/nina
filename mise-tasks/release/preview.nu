#!/usr/bin/env -S nu --no-config-file
#MISE description="Render release notes; pass --sync to update the draft PR"

use ../../scripts/release-candidate.nu *

def api [repo: string, endpoint: string, method: string = 'GET', data: any = null] {
    let path = $'repos/($repo)/($endpoint)'
    let result = if $data == null {
        ^gh api --method $method $path | complete
    } else {
        $data | to json -r | ^gh api --method $method $path --input - | complete
    }
    checked $result | from json
}

def main-current [head: string] {
    let remote = (git ls-remote --heads origin refs/heads/main)
    if $remote != $"($head)(char tab)refs/heads/main" { fail 'Main advanced; regenerate from current main.' }
}

def published [repo: string, range: record] {
    verify-prior-tag $range
    let tag = $'v($range.base_version)'
    let release = (api $repo $'releases/tags/($tag)')
    if $release.tag_name? != $tag or $release.draft? != false or $release.prerelease? != ($tag | str contains '-rc') or $release.published_at? == null {
        fail 'Last managed release has not been published.'
    }
}

const RECEIPT = 'nina-release-sync-v1 '

def same-tree [left: string, right: string] {
    (git rev-parse $'($left)^{tree}') == (git rev-parse $'($right)^{tree}')
}

def snapshot-files [base: string, snapshot: record] {
    if $snapshot.file == $MANAGED { candidate-files $base $snapshot } else { {$FILE: $snapshot.body} }
}

def metadata [snapshot: record] {
    {title: $snapshot.title, body: (description $snapshot.body $snapshot.file)}
}

def committed-metadata [sha: string] {
    let file = if (^git cat-file -e $'($sha):($FILE)' | complete).exit_code == 0 { $FILE } else { $MANAGED }
    let body = (git-text $sha $file)
    let pattern = if $file == $FILE { '^Proposed version: \*\*(?P<version>[0-9]+\.[0-9]+\.[0-9]+(?:-rc[1-9][0-9]*)?)\*\*$' } else { '^<!-- nina-release-candidate:v1 (?P<version>[0-9]+\.[0-9]+\.[0-9]+(?:-rc[1-9][0-9]*)?) -->$' }
    let version = ($body | lines | first 6 | parse --regex $pattern | get -o 0.version)
    if $version == null or ($file == $FILE and ($body | lines | first) != $MARKER) { fail 'Reserved branch has no managed notes.' }
    let title = if $file == $FILE { $"Release v($version) \(preview only\)" } else { $'Release v($version)' }
    metadata {title: $title, body: $body, file: $file}
}

def pr-metadata [pr: record] { {title: $pr.title, body: $pr.body} }

def bot-pr [pr: record, repo: string] {
    ($pr | get -o user.login) == 'github-actions[bot]' and (managed-head $pr $repo) and $pr.base.ref? == 'main'
}

def candidate-parents [base: string, previous: string] {
    let ancestor = (^git merge-base --is-ancestor $base $previous | complete)
    if $ancestor.exit_code not-in [0 1] { fail 'Cannot verify main ancestry.' }
    if $ancestor.exit_code == 0 { [$previous] } else { [$previous $base] }
}

def save-pr [repo: string, pr: any, data: record] {
    if $pr == null {
        api $repo pulls POST ($data | merge {head: $BRANCH, base: main, draft: true})
    } else { api $repo $'pulls/($pr.number)' PATCH $data }
}

# Only resume a push that can be reconstructed from trusted main and reviewed notes.
# Parent 1 is the PR head whose metadata was valid before that push (or main on creation).
def recover [repo: string, head: string, remote: string, pr: any, initial: list<string>, anchor: string] {
    let message = (git show -s --format=%B $remote | lines | last)
    if not ($message | str starts-with $RECEIPT) { fail 'Reserved branch lacks a recoverable sync receipt.' }
    let receipt = ($message | str replace $RECEIPT '' | from json)
    let base = $receipt.base
    exact-commit $base
    if $base not-in (first-parents $head) { fail 'Interrupted sync was not based on trusted main.' }
    let parents = (git show -s --format=%P $remote | split row ' ')
    let previous = $parents.0
    if $parents != (candidate-parents $base $previous) { fail 'Unexpected parents for interrupted sync.' }
    let range = (release-range $base $repo $initial)
    if $range.prior != $anchor or ($range.records | is-empty) { fail 'Interrupted sync belongs to another release range.' }
    if $pr == null {
        if $receipt.pr != null or ($previous != $base and ($anchor == '' or not (same-tree $previous $anchor))) {
            fail 'Reserved orphan branch does not match an interrupted PR creation.'
        }
    } else if $pr.draft? != true or $receipt.pr != $pr.number or (pr-metadata $pr) != (committed-metadata $previous) {
        fail 'Managed PR title or body does not match the pre-push draft.'
    }
    if $receipt.candidate and not (eligible $range) { fail 'Interrupted release candidate is no longer eligible.' }
    let snapshot = (render $range $base $repo $receipt.candidate)
    verify-tree $base $remote (snapshot-files $base $snapshot)
    main-current $head
    if $pr != null {
        let live = (api $repo $'pulls/($pr.number)')
        if not (bot-pr $live $repo) or $live.draft? != true or $live.head.sha? != $remote or (pr-metadata $live) != (pr-metadata $pr) {
            fail 'Managed draft changed during recovery.'
        }
    }
    # Restore a consistent draft first. A fresh push then uses it as the next recovery anchor.
    save-pr $repo $pr (metadata $snapshot)
}

def sync [repo: string, head: string, range: record, candidate: record, initial: list<string>] {
    main-current $head
    if (^git cat-file -e $'($head):($FILE)' | complete).exit_code == 0 { fail 'Reserved preview file already exists on main.' }
    if $range.prior != '' { published $repo $range }
    if $candidate.file == $MANAGED and (git ls-remote --refs origin $'refs/tags/v($candidate.version)') != '' {
        fail 'Proposed release tag already exists.'
    }
    let owner = ($repo | split row '/' | first)
    let prs = (api $repo $'pulls?state=open&head=($owner)%3A($BRANCH | url encode)&base=main&per_page=100')
    if ($prs | length) > 1 { fail 'Multiple candidate PRs.' }
    let remote = (git ls-remote --heads origin $'refs/heads/($BRANCH)')
    let remote_sha = ($remote | split row (char tab) | first)
    let open_pr = if ($prs | is-empty) { null } else { $prs | first }
    let parent = if $remote == '' { $head } else { $remote_sha }
    if $remote != '' { git fetch --no-tags origin $remote_sha | ignore }
    if $open_pr != null and ($remote == '' or $open_pr.head.sha? != $remote_sha or not (bot-pr $open_pr $repo)) {
        fail 'Reserved branch or PR is not the expected bot-owned PR.'
    }
    let pr = if $open_pr == null {
        # A merged candidate leaves its notes on main as a stale squash; its branch head needs no recovery.
        let superseded = if $remote == '' { false } else {
            $range.superseded | any {|sha| (git rev-parse $'($sha):($MANAGED)') == (git rev-parse $'($remote_sha):($MANAGED)') }
        }
        if $remote == '' or $superseded or ($range.prior != '' and (same-tree $remote_sha $range.prior)) { null } else {
            recover $repo $head $remote_sha null $initial $range.prior
        }
    } else if (pr-metadata $open_pr) == (committed-metadata $remote_sha) { $open_pr } else {
        recover $repo $head $remote_sha $open_pr $initial $range.prior
    }
    let files = (snapshot-files $head $candidate)
    let temp = (mktemp -d)
    try {
        with-env {GIT_INDEX_FILE: ($temp | path join index), GIT_AUTHOR_NAME: 'github-actions[bot]', GIT_AUTHOR_EMAIL: '41898282+github-actions[bot]@users.noreply.github.com', GIT_COMMITTER_NAME: 'github-actions[bot]', GIT_COMMITTER_EMAIL: '41898282+github-actions[bot]@users.noreply.github.com'} {
            git read-tree $head | ignore
            for file in ($files | columns) {
                let blob = (checked ($files | get $file | ^git hash-object -w --stdin | complete))
                git update-index --add --cacheinfo $'100644,($blob),($file)' | ignore
            }
            let tree = (git write-tree)
            let parents = (candidate-parents $head $parent)
            if ((git rev-parse $'($parent)^{tree}') != $tree or ($parents | length) != 1) {
                let flags = ($parents | each {|sha| ['-p' $sha] } | flatten)
                let receipt = ({base: $head, pr: $pr.number?, candidate: ($candidate.file == $MANAGED)} | to json -r)
                let message = $"Refresh draft release preview\n\n($RECEIPT)($receipt)"
                let commit = (checked ($message | ^git commit-tree $tree ...$flags | complete))
                verify-tree $head $commit $files
                main-current $head
                if $pr != null and $pr.draft? != true {
                    checked (^gh pr ready ($pr.number | into string) --undo --repo $repo | complete) | ignore
                    let draft = (api $repo $'pulls/($pr.number)')
                    if $draft.draft? != true or $draft.head.sha? != $remote_sha or $draft.body? != $pr.body {
                        fail 'Managed PR changed while returning it to draft.'
                    }
                }
                git push origin $'($commit):refs/heads/($BRANCH)' | ignore
            }
        }
    } catch {|err| rm -rf $temp; error make $err }
    rm -rf $temp
    main-current $head
    let data = (metadata $candidate)
    let updated = if $pr == null or (pr-metadata $pr) != $data {
        if $pr != null {
            let live = (api $repo $'pulls/($pr.number)')
            if not (bot-pr $live $repo) or (pr-metadata $live) != (pr-metadata $pr) { fail 'Managed PR metadata changed during sync.' }
        }
        save-pr $repo $pr $data
    } else { $pr }
    let lookup = (^gh api --method GET $'repos/($repo)/labels/automation%3Arelease' | complete)
    if $lookup.exit_code != 0 {
        if not ($lookup.stderr | str contains 'HTTP 404') { fail $lookup.stderr }
        api $repo labels POST {name: 'automation:release', color: 'C59AFF'} | ignore
    }
    let labels = (api $repo $'issues/($updated.number)/labels' POST {labels: ['automation:release']})
    if 'automation:release' not-in ($labels | get name) { fail 'GitHub did not add automation:release.' }
}

def main [--baseline: string, --base-version: string, --head: string = 'HEAD', --repo: string, --sync] {
    let input_base = ($env.INPUT_BASELINE? | default '')
    let input_version = ($env.INPUT_VERSION? | default '')
    let overrides = ($baseline != null or $base_version != null or $input_base != '' or $input_version != '')
    if (enabled) and $overrides { fail 'Release candidates use repository baseline variables, not dispatch overrides.' }
    let pair = if $baseline != null or $base_version != null {
        [($baseline | default '') ($base_version | default '')]
    } else if $input_base != '' or $input_version != '' { [$input_base $input_version] } else { initial-pair }
    let repository = ($repo | default ($env.REPOSITORY? | default ($env.GITHUB_REPOSITORY? | default '')))
    let resolved_head = (git rev-parse --verify $'($head)^{commit}')
    let range = (release-range $resolved_head $repository $pair)
    let candidate = (render $range $resolved_head $repository (eligible $range))
    if not $sync { print -n $candidate.body } else if ($range.records | is-empty) {
        print 'No classified merges; no candidate created or refreshed.'
    } else { sync $repository $resolved_head $range $candidate $pair }
}
