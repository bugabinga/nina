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
    if $release.tag_name? != $tag or $release.draft? != false or $release.prerelease? != false or $release.published_at? == null {
        fail 'Last managed release has not been published.'
    }
}

def sync [repo: string, head: string, range: record, candidate: record] {
    main-current $head
    if $range.prior != '' { published $repo $range }
    if $candidate.file == $MANAGED and (git ls-remote --refs origin $'refs/tags/v($candidate.version)') != '' {
        fail 'Proposed release tag already exists.'
    }
    let owner = ($repo | split row '/' | first)
    let prs = (api $repo $'pulls?state=open&head=($owner)%3A($BRANCH | url encode)&base=main&per_page=100')
    if ($prs | length) > 1 { fail 'Multiple candidate PRs.' }
    let remote = (git ls-remote --heads origin $'refs/heads/($BRANCH)')
    let remote_sha = ($remote | split row (char tab) | first)
    let pr = if ($prs | is-empty) { null } else { $prs | first }
    let parent = if $remote == '' { $head } else { $remote_sha }
    if $remote != '' { git fetch --no-tags origin $remote_sha | ignore }
    if $pr == null {
        if $remote != '' and ($range.prior == '' or (git rev-parse $'($remote_sha)^{tree}') != (git rev-parse $'($range.prior)^{tree}')) {
            fail 'Reserved branch exists without managed PR or matching published release tree.'
        }
    } else {
        if ($pr | get -o user.login) != 'github-actions[bot]' or $remote == '' or $pr.head.sha? != $remote_sha or not (managed-head $pr $repo) or $pr.base.ref? != 'main' {
            fail 'Reserved branch or PR is not the expected bot-owned PR.'
        }
        let preview = (^git cat-file -e $'($remote_sha):($FILE)' | complete).exit_code == 0
        let prior_file = if $preview { $FILE } else { $MANAGED }
        let prior_body = (git-text $remote_sha $prior_file)
        let marker = ($prior_body | lines | first)
        if (if $preview { $marker != $MARKER } else { not ($marker =~ '^<!-- nina-release-candidate:v1 [0-9.]+ -->$') }) or $pr.body? != (description $prior_body $prior_file) {
            fail 'Managed PR body differs from its committed notes.'
        }
    }
    if (^git cat-file -e $'($head):($FILE)' | complete).exit_code == 0 { fail 'Reserved preview file already exists on main.' }
    let files = if $candidate.file == $MANAGED { candidate-files $head $candidate } else { {$FILE: $candidate.body} }
    let temp = (mktemp -d)
    try {
        with-env {GIT_INDEX_FILE: ($temp | path join index), GIT_AUTHOR_NAME: 'github-actions[bot]', GIT_AUTHOR_EMAIL: '41898282+github-actions[bot]@users.noreply.github.com', GIT_COMMITTER_NAME: 'github-actions[bot]', GIT_COMMITTER_EMAIL: '41898282+github-actions[bot]@users.noreply.github.com'} {
            git read-tree $head | ignore
            for file in ($files | columns) {
                let blob = (checked ($files | get $file | ^git hash-object -w --stdin | complete))
                git update-index --add --cacheinfo $'100644,($blob),($file)' | ignore
            }
            let tree = (git write-tree)
            let ancestor = (^git merge-base --is-ancestor $head $parent | complete)
            if $ancestor.exit_code not-in [0 1] { fail 'Cannot verify main ancestry.' }
            if ((git rev-parse $'($parent)^{tree}') != $tree or $ancestor.exit_code == 1) {
                let parents = if $ancestor.exit_code == 1 { ['-p' $parent '-p' $head] } else { ['-p' $parent] }
                let commit = (checked ('Refresh draft release preview' | ^git commit-tree $tree ...$parents | complete))
                if $candidate.file == $MANAGED { verify-candidate $head $commit $repo | ignore }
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
    let body = (description $candidate.body $candidate.file)
    let updated = if $pr == null {
        api $repo pulls POST {title: $candidate.title, head: $BRANCH, base: main, body: $body, draft: true}
    } else if $pr.title? != $candidate.title or $pr.body? != $body {
        api $repo $'pulls/($pr.number)' PATCH {title: $candidate.title, body: $body}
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
    } else { sync $repository $resolved_head $range $candidate }
}
