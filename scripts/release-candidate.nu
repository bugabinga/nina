use release-entry.nu public-entry

export const NOTES = 'refs/notes/nina-release'
export const BRANCH = 'automation/nina-release-preview'
export const FILE = '.github/nina-release-preview.md'
export const MANAGED = '.github/nina-release.md'
export const MARKER = '<!-- nina-release-preview: managed draft; not publication authority -->'
export const DEFAULT_BASE = 'ab535d8b7a988e4438c7aecb4d87da3c5a0c6251'

# Release QA rejected #124. Never publish this squash; rebuild v1.0.0 with the reattachment fix.
const QA_REJECTED = '4b2bdc8b0ff7251666295e88f1377f965a71450e'

# Capture external failures rather than accepting partial Git or API output.
export def checked [result: record] {
    if $result.exit_code != 0 { error make {msg: ($result.stderr | str trim)} }
    $result.stdout | str trim
}

export def --wrapped git [...args: string] { checked (^git ...$args | complete) }

def assemble [base: string, base_version: string, head: string, repo: string, skipped: list<string>] {
    if not ($base =~ '^[0-9a-f]{40}$') { error make {msg: 'Baseline must be a full lowercase commit SHA.'} }
    if not ($base_version =~ '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$') { error make {msg: 'Base version must be plain semver.'} }
    if not ($repo =~ '^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$') { error make {msg: 'Invalid GitHub repository.'} }
    if (git rev-parse --verify $'($base)^{commit}') != $base { error make {msg: 'Baseline is not an exact commit.'} }
    let chain = (first-parents $head)
    if $base not-in $chain { error make {msg: 'Baseline is not on first-parent history.'} }
    let commits = ($chain | take until {|sha| $sha == $base } | reverse)
    let notes = (git notes $'--ref=($NOTES)' list | lines | where {|line| $line != '' } | each {|line| $line | split row ' ' | last })
    mut records = []
    mut gaps = []
    # Reviewed exceptions for the two setup merges before capture was working.
    # These are audit entries, not reconstructed GitHub merge events.
    let bootstrap = {
        '9a921b8e9cfdf3235641846bcc6b388ba0ae916d': 1
        '0d6845893f6747afc523639dc5c2e6ce3893c288': 3
    }
    mut setup = []
    for commit in $commits {
        # Unreleased candidate squashes are audited separately, never classified as changes.
        if $commit in $skipped { continue }
        if $commit not-in $notes {
            if $repo == 'bugabinga/nina' and $commit in $bootstrap {
                $setup = ($setup | append {sha: $commit, number: ($bootstrap | get $commit)})
            } else { $gaps = ($gaps | append $commit) }
            continue
        }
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
    {version: $version, records: $records, setup: $setup, gaps: $gaps, baseline: $base, base_version: $base_version}
}

export def render [range: record, head: string, repo: string, candidate: bool] {
    let version = if $candidate and $range.version == $range.base_version {
        let parts = ($range.version | split row '.')
        $'($parts.0).($parts.1).(($parts.2 | into int) + 1)'
    } else { $range.version }
    let title = if $candidate { $'Release v($version)' } else { $"Release v($version) \(preview only\)" }
    let marker = if $candidate { $'<!-- nina-release-candidate:v1 ($version) -->' } else { $MARKER }
    let heading = if $candidate { $'# ($title)' } else { '# Release preview' }
    let warning = if $candidate { '**Merge only after the current candidate checks pass.**' } else { '**DRAFT ONLY: not ready to merge or publish.**' }
    let prehistory = if $range.baseline == $DEFAULT_BASE { ' (initial handoff)' } else { '' }
    let public = (render-public $range.records $repo false)
    let audit = ($range.records | where kind == internal | each {|r| $"- [#($r.number)]\(https://github.com/($repo)/pull/($r.number)\)" })
    let setup = ($range.setup | each {|r| $"- [#($r.number)]\(https://github.com/($repo)/pull/($r.number)\) · internal setup before capture: `($r.sha)`" })
    let audit = ($audit | append $setup | append ($range.superseded? | default [] | each {|sha| $"- Stale candidate squash, superseded and never published: `($sha)`" }))
    let audit = if $range.anchor? == $QA_REJECTED {
        $audit | append $"- Release QA rejected #124; never publish this squash: `($QA_REJECTED)`"
    } else { $audit }
    let gaps = ($range.gaps | each {|sha| $'- `($sha)`' })
    let audit_md = if ($audit | is-empty) { 'None.' } else { $audit | str join "\n" }
    let gaps_md = if ($gaps | is-empty) { 'None.' } else {
        ($gaps | append '' | append '**Incomplete: classify every listed commit before any future release.**' | str join "\n")
    }
    let body = ([$marker $heading '' $warning '' $'Proposed version: **($version)**' $"Baseline: `($range.baseline)` \(v($range.base_version)\)" $'History through the baseline is excluded prehistory($prehistory).' $'Main: `($head)`' '' $public '## Audit (not release notes)' '' $audit_md '' '## Unclassified first-parent commits' '' $gaps_md ''] | str join "\n")
    let file = if $candidate { $MANAGED } else { $FILE }
    {version: $version, title: $title, body: $body, file: $file}
}


def render-public [records: list, repo: string, populated_only: bool] {
    mut entries_md = []
    for kind in [breaking feature fix] {
        let entries = ($records | where kind == $kind)
        if $populated_only and ($entries | is-empty) { continue }
        $entries_md = ($entries_md | append $'## ($kind | str capitalize)' | append '')
        if ($entries | is-empty) { $entries_md = ($entries_md | append 'None.') } else {
            for record in $entries { $entries_md = ($entries_md | append (public-entry $record $repo)) }
        }
        $entries_md = ($entries_md | append '')
    }
    $entries_md | str join "\n"
}

export def first-parents [sha: string] { git rev-list --first-parent $sha | lines }

export def enabled [] { ($env.NINA_RELEASE_ENABLED? | default '') == 'true' }

export def fail [message: string] { error make {msg: $message} }

export def exact-commit [sha: string] {
    if not ($sha =~ '^[0-9a-f]{40}$') or (git rev-parse --verify $'($sha)^{commit}') != $sha {
        fail 'Expected an exact commit SHA.'
    }
}

export def git-text [sha: string, file: string] {
    let result = (^git cat-file blob $'($sha):($file)' | complete)
    if $result.exit_code != 0 { fail $'Cannot read ($file) at ($sha).' }
    $result.stdout
}

export def initial-pair [] {
    let base = ($env.VAR_BASELINE? | default '')
    let version = ($env.VAR_VERSION? | default '')
    if $base == '' and $version == '' { [$DEFAULT_BASE '0.0.0'] } else { [$base $version] }
}

# A stale squash names a different main than its parent. Keep the last on-base squash as
# the bot branch's tree anchor, even when QA disqualified it as a release baseline.
export def release-range [head: string, repo: string, initial: list<string>, merged?: string] {
    mut prior = (git log --first-parent -1 --format=%H $head -- $MANAGED)
    mut superseded = []
    while $prior != '' and (git rev-parse $'($prior)^1') != (reviewed-main $prior) {
        $superseded = ($superseded | append $prior)
        $prior = (git log --first-parent -1 --format=%H $'($prior)^1' -- $MANAGED)
    }
    let anchor = $prior
    if $anchor == $QA_REJECTED {
        # Only a publication retry may find a tag, directly on the replacement being verified.
        let tag = (git tag --list '--format=%(objectname)' v1.0.0)
        if $tag != '' and $tag != $merged { fail 'Cannot replace #124: v1.0.0 is already tagged.' }
        $prior = (git log --first-parent -1 --format=%H $'($anchor)^1' -- $MANAGED)
    }
    let pair = if $prior == '' { $initial } else {
        let metadata = (git-text $prior $MANAGED | lines | first | parse --regex '^<!-- nina-release-candidate:v1 (?P<version>\d+\.\d+\.\d+) -->$')
        if ($metadata | length) != 1 { fail 'Invalid prior release notes on main.' }
        [$prior $metadata.0.version]
    }
    if $pair.0 == '' or $pair.1 == '' { fail 'Baseline and base version overrides must be provided together.' }
    let skipped = if $anchor == $QA_REJECTED {
        let reviewed = (reviewed-main $anchor)
        let original = (assemble $pair.0 $pair.1 $reviewed $repo [])
        if (render $original $reviewed $repo true).body != (git-text $anchor $MANAGED) {
            fail 'Release snapshots no longer reproduce the reviewed notes for #124.'
        }
        $superseded | append $anchor
    } else { $superseded }
    assemble $pair.0 $pair.1 $head $repo $skipped | insert prior $prior | insert anchor $anchor | insert superseded $superseded
}

# The main commit a candidate's notes record as reviewed on.
export def reviewed-main [sha: string] {
    let body = (git-text $sha $MANAGED | lines | first 10)
    if ($body | first) !~ '^<!-- nina-release-candidate:v1 \d+\.\d+\.\d+ -->$' { fail 'Invalid prior release notes on main.' }
    let main = ($body | parse --regex '^Main: `(?P<sha>[0-9a-f]{40})`$' | get -o 0.sha)
    if $main == null { fail 'Candidate notes do not name the reviewed main commit.' }
    $main
}

export def eligible [range: record] {
    (enabled) and (git rev-parse --is-shallow-repository) == 'false' and ($range.gaps | is-empty) and ($range.records | is-not-empty)
}

export def verify-prior-tag [range: record] {
    if $range.prior == '' { return }
    let tag = $'v($range.base_version)'
    let target = (^git rev-parse --verify $'refs/tags/($tag)^{commit}' | complete)
    if $target.exit_code != 0 or ($target.stdout | str trim) != $range.prior { fail 'Last managed version is not tagged at its release commit.' }
}

# Preserve Cargo's serialization: only checked version lines may change.
export def candidate-files [base: string, candidate: record] {
    let raw = (git-text $base Cargo.toml)
    let manifest = ($raw | from toml)
    let old = $manifest.workspace.package.version
    let names = ($manifest.workspace.members | each {|member|
        let package = (git-text $base $'($member)/Cargo.toml' | from toml | get package)
        if $package.version.workspace? != true { fail 'All workspace packages must inherit the workspace version.' }
        $package.name
    })
    if ($names | is-empty) or ($names | uniq | length) != ($names | length) {
        fail 'Cannot bump workspace package versions.'
    }
    let lock = (git-text $base Cargo.lock)
    let packages = ($lock | from toml | get package)
    for name in $names {
        let matches = ($packages | where name == $name)
        if ($matches | length) != 1 or $matches.0.version != $old or $matches.0.source? != null {
            fail $'Unexpected Cargo.lock entry for ($name).'
        }
    }
    # A superseded squash already set this version on main; the candidate only replaces its notes.
    if $old == $candidate.version { return {$MANAGED: $candidate.body} }
    let pattern = '(?m)^\[workspace\.package\]\n((?:[^\n]*\n)*?)version = "[^"\n]+"$'
    let workspace = ($raw | str replace --regex $pattern $'[workspace.package](char nl)${1}version = "($candidate.version)"')
    if $workspace == $raw or ($workspace | from toml) != ($manifest | update workspace.package.version $candidate.version) {
        fail 'Cannot update the workspace version without changing other manifest data.'
    }
    let separator = "\n[[package]]\n"
    let updated = ($lock | split row $separator | each {|block|
        let lines = ($block | lines)
        let name = ($lines | first | parse --regex '^name = "(?P<name>[^"]+)"$' | get -o 0.name | default '')
        if $name not-in $names { $block } else {
            let start = $'name = "($name)"(char nl)version = "($old)"(char nl)'
            if not ($block | str starts-with $start) { fail $'Unexpected Cargo.lock format for ($name).' }
            $block | str replace $start $'name = "($name)"(char nl)version = "($candidate.version)"(char nl)'
        }
    } | str join $separator)
    let expected = ($packages | each {|p| if $p.name in $names { $p | update version $candidate.version } else { $p } })
    if ($updated | from toml | get package) != $expected { fail 'Lockfile update did not match every workspace package.' }
    {
        'Cargo.toml': $workspace
        'Cargo.lock': $updated
        $MANAGED: $candidate.body
    }
}

export def description [body: string, file: string] {
    if (($body | encode utf-8 | bytes length) <= 60000) { return $body }
    if $file == $FILE {
        return $"($MARKER)\n\n**Draft preview only. Do not merge or publish.**\n\nPreview exceeds the PR body limit; see `($FILE)` for complete notes and gaps."
    }
    let heading = ($body | lines | take 5 | str join "\n")
    $"($heading)\n\nPreview exceeds the PR body limit; see `($file)` for complete notes and gaps."
}

export def verify-tree [base: string, head: string, files: record] {
    let changes = (git diff --name-only --no-renames -z $base $head | split row (char nul) | where {|p| $p != '' } | sort)
    if $changes != ($files | columns | sort) { fail 'Candidate changed unexpected paths or omitted required changes.' }
    for file in ($files | columns) {
        let blob = (checked ($files | get $file | ^git hash-object --stdin | complete))
        let actual = (git ls-tree $head -- $file)
        if $actual != $"100644 blob ($blob)(char tab)($file)" { fail $'Candidate ($file) differs from its reviewed inputs.' }
    }
}

# Validate the proposal against the trusted base and immutable notes, never the PR body.
export def verify-candidate [base: string, head: string, repo: string, merged?: string] {
    if not (enabled) { fail 'Release candidates require NINA_RELEASE_ENABLED=true.' }
    if $merged == $QA_REJECTED { fail 'Release QA rejected #124. Never publish this squash.' }
    exact-commit $base
    exact-commit $head
    let reviewed = (reviewed-main $head)
    if $reviewed != $base {
        if $merged == null { fail $'Candidate was reviewed on `($reviewed)` but main advanced to `($base)`; refresh it before merging.' }
        fail $'Candidate was reviewed on `($reviewed)` but main advanced to `($base)` before the squash; this squash is not a release and the next preview supersedes it.'
    }
    if (^git merge-base --is-ancestor $base $head | complete).exit_code != 0 { fail 'Candidate does not contain the supplied main base.' }
    let range = (release-range $base $repo (initial-pair) $merged)
    if not (eligible $range) { fail 'Candidate requires complete history and at least one reviewed change.' }
    verify-prior-tag $range
    let candidate = (render $range $base $repo true)
    verify-tree $base $head (candidate-files $base $candidate)
    if $merged != null {
        exact-commit $merged
        if (git rev-list --parents -n 1 $merged) != $'($merged) ($base)' or (git rev-parse $'($merged)^{tree}') != (git rev-parse $'($head)^{tree}') {
            fail 'Merge must be a squash of the reviewed tree directly on the candidate base.'
        }
    }
    let notes = (render-public $range.records $repo true)
    {
        version: $candidate.version
        public_notes: (if $notes == '' { "Maintenance release.\n" } else { $notes + "\n" })
        title: $candidate.title
        body: (description $candidate.body $candidate.file)
    }
}

export def managed-head [pr: record, repo: string] {
    $pr.head.ref? == $BRANCH and ((($pr | get -o head.repo.full_name) | default '' | str lowercase) == ($repo | str lowercase))
}

# PR provenance is separate from verifying the Git trees. Supply trusted GitHub metadata.
export def verify-pr-identity [pr: record, repo: string, head: string, merged?: string] {
    let number = ($pr.number? | default 0)
    let labels = ($pr.labels | get name)
    if not (managed-head $pr $repo) or ($pr | get -o base.repo.full_name) != $repo or $pr.base.ref? != 'main' or ($pr | get -o user.login) != 'github-actions[bot]' or $pr.head.sha? != $head or ($number | describe) != 'int' or $number <= 0 or 'automation:release' not-in $labels or ($labels | any {|label| $label | str starts-with 'release:' }) {
        fail 'Not the managed release PR for the reviewed head.'
    }
    if $merged == null {
        if $pr.state? != 'open' { fail 'Candidate PR is not open.' }
    } else if $pr.state? != 'closed' or $pr.draft? != false or $pr.merged? != true or $pr.merge_commit_sha? != $merged {
        fail 'PR does not identify the merged release candidate.'
    }
}

export def verify-pr [pr: record, proof: record] {
    if $pr.title? != $proof.title or $pr.body? != $proof.body { fail 'Managed PR title or body differs from its verified candidate.' }
}
