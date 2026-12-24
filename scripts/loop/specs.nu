# Read-only acceptance ledger. Nothing in this task approves a review or publishes a build.
use release-proof.nu [native-proof hosted-proof]
const baseline = '99a64bdf4b5959382f4d0632593564eb71474998'
const ids = [GXVKOCHL JUFOGQCC LJZHA2XM NCVDP_IC QBPHA3YR RUIBTQWT WNSVOUWH W_9__STT XA8JNXMP XDZTGSKY YFWXLKEE]
const topics = {
    GXVKOCHL: 'GUI compatibility', JUFOGQCC: 'Motion', LJZHA2XM: 'Inspector',
    NCVDP_IC: 'Session and replay', QBPHA3YR: 'Typography', RUIBTQWT: 'Workspace',
    WNSVOUWH: 'Manual', W_9__STT: 'Contributions and releases', XA8JNXMP: 'Accessibility',
    XDZTGSKY: 'Terminals', YFWXLKEE: 'Sidebar focus'
}
const views = {
    RUIBTQWT: ['Workspace fidelity' 'Interline inspection']
    JUFOGQCC: ['Split transition']
    YFWXLKEE: ['Sidebar focus']
    QBPHA3YR: ['Typography fallback']
    XDZTGSKY: ['Terminal activity']
}
const native = [NCVDP_IC WNSVOUWH W_9__STT]
const published = [WNSVOUWH W_9__STT]
const dimensions = [completeness fidelity usability visual-quality robustness maintainability performance]

# Line numbers refer to immutable source, not a mutable checklist or board.
# A line with multiple clauses needs evidence for every clause.
def cases [id: string] {
    let folder = (^git ls-tree --name-only $"($baseline):.system/specs" | lines | where {|name| $name starts-with $"NINA-SPEC-($id)-" })
    if ($folder | length) != 1 { error make {msg: 'Frozen spec missing'} }
    let lines = (^git show $"($baseline):.system/specs/($folder.0)/index.html" | lines | enumerate
        | where {|r| ($r.item | str replace -ar '<[^>]*>' '' | str trim) != '' and $r.item !~ '^<(h[1-6]|p>Origin:)' }
        | each {|r| $"L($r.index + 1)" })
    if $id != 'GXVKOCHL' { return $lines }
    let options = (^git show $"($baseline):docs/neovim-gui-options.adoc" | lines | enumerate
        | where {|r| $r.item starts-with '* ' } | each {|r| $"option:($r.index + 1)" })
    $lines | append $options
}

def blob [root: path, hash: string] {
    if $hash !~ '^[a-f0-9]{64}$' { error make {msg: 'Invalid proof digest'} }
    let file = ($root | path join 'objects' $hash)
    if ($file | path type) != 'file' or (ls $file | first | get size) == 0b or (open --raw $file | hash sha256) != $hash {
        error make {msg: 'Missing or changed primary evidence'}
    }
    $file
}

# Each receipt is independently authored. Citations link observations to content-addressed
# primary evidence. The orchestrator must inspect the originals before admitting receipts.
def verify [root: path, sha: string, id: string, role: string, keys: list<string>, build: string, packages: record] {
    let file = ($root | path join $id $"($role).json")
    if not ($file | path exists) { return {state: missing} }
    try {
        if (ls $file | first | get size) > 1mib { return {state: oversized} }
        let r = (open --raw $file | from json)
        if $r.revision != $sha or $r.spec != $id or $r.role != $role or $r.verdict != 'passed' { return {state: stale-or-failed} }
        if $r.build !~ '^[a-f0-9]{64}$' or ($role in [qa claude openai] and $build != '' and $r.build != $build) { return {state: wrong-build} }
        if $r.session !~ '^[a-zA-Z0-9_.:-]{8,128}$' or $r.session in $r.implementers or ($r.implementers | is-empty) { return {state: not-independent} }
        if $role in [claude openai] and ($r.family != $role or $r.model == '' or $r.fresh != true) { return {state: wrong-judge} }
        if $role in [linux macos windows] and ($r.platform != $role or $r.native != true or $r.run !~ '^https://github.com/[Bb]ugabinga/nina/actions/runs/[0-9]+$') { return {state: wrong-runner} }
        if $role in [linux macos windows] and not (native-proof $r) { return {state: unverified-ci} }
        if $role == 'hosted' and not (hosted-proof $r $packages) { return {state: unverified-release} }
        if $role == 'qa' and ($r.platform != 'linux' or $r.fresh != true or $r.blind != true) { return {state: wrong-qa} }
        if ($r.checks | columns | sort) != ($keys | sort) { return {state: incomplete} }
        let refs = ($r.checks | transpose key proof)
        for row in $refs {
            if $row.proof.verdict != 'passed' or ($row.proof.observation | str trim | is-empty) {
                return {state: $"unverified:($row.key)"}
            }
        }
        for digest in ($refs | get proof.digest | uniq) { blob $root $digest | ignore }
        {state: passed, build: $r.build, session: $r.session, run: $r.run?, implementers: $r.implementers}
    } catch { {state: invalid-proof} }
}

def comparison [root: path, id: string, title: string, sha: string, build: string] {
    let stem = ($title | str lowercase | str replace -a ' ' '-')
    let file = ($root | path join $id $"($stem).json")
    try {
        let pair = (open --raw $file | from json)
        if $pair.revision != $sha or $pair.build != $build or $pair.title != $title or $pair.source != 'weston-gl' { return null }
        mut item = {kind: comparison, title: $title}
        for kind in [reference actual diff] {
            if $kind == 'diff' and $pair.diff? == null { continue }
            let image = (blob $root ($pair | get $kind))
            if (^identify -format '%m %wx%h' $image | str trim) != 'PNG 1200x760' { return null }
            let name = $"($stem)-($kind).png"
            cp $image ($env.PI_LOOP_ARTIFACTS | path join $name)
            $item = ($item | insert $kind $name)
        }
        $item
    } catch { null }
}

# Review the complete set of per-spec receipts, including their cited object
# hashes. Replacing a platform build or a review invalidates both final votes.
export def evidence-set [root: path] {
    $ids | each {|id|
        let files = (glob ($root | path join $id '*.json') | sort)
        $files | each {|file| $'($id)/($file | path basename): (open -r $file | hash sha256)' }
    } | flatten | str join "\n" | hash sha256
}

export def final-review [root: path sha: string reviewers: list implementers: list] {
    let keys = ($dimensions | append [bottleneck-resolution release-qa cross-spec-behavior])
    let build = (evidence-set $root)
    mut excluded = ($reviewers | append $implementers)
    mut states = {}
    for family in [claude openai] {
        let r = (verify $root $sha integration $family $keys $build {})
        let state = if $r.state != 'passed' { $r.state } else if $r.session in $excluded {
            'not-independent'
        } else {
            $excluded = ($excluded | append $r.session)
            'passed'
        }
        $states = ($states | insert $family $state)
    }
    $states
}

def main [] {
    let sha = (^git rev-parse HEAD | str trim)
    let root = ('.pi/loop/proof' | path join $sha)
    let clean = (^git status --porcelain --untracked-files=normal | is-empty)
    if not ($root | path exists) { mkdir $root }
    # Distinguish an empty ledger from an unreadable one.
    ls -a $root | ignore
    mut findings = []
    mut acceptance = []
    mut judges = []
    mut platforms = []
    mut publication = []
    mut artifacts = []
    let initial = (evidence-set $root)
    mut reviewers = []
    mut judge_sessions = []
    mut implementers = []
    for id in $ids {
        if $env.PI_LOOP_GATE_PROGRESS? != null {
            {activity: $"Checking ($id)", current: ($acceptance | length), total: 11} | to json -r | save -f $env.PI_LOOP_GATE_PROGRESS
        }
        let requirements = (cases $id)
        if ($requirements | is-empty) { error make {msg: 'Empty acceptance population'} }
        let rubric = if $id == 'W_9__STT' { $dimensions | where {|d| $d not-in [visual-quality performance] } } else { $dimensions }
        let qa = if $id == 'W_9__STT' { [release-campaign retry safety] } else if $id == 'WNSVOUWH' { [offline attached hosted] } else { [clean bugabinga at-spi frames exploratory] }
        mut roles = {mechanical: $requirements, qa: $qa, claude: $rubric, openai: $rubric}
        if $id in $native {
            let tasks = match $id {
                NCVDP_IC => [install version launch update preserve-config]
                WNSVOUWH => [offline-help navigation illustration client-local]
                _ => [candidate-check squash-build provenance checksum]
            }
            for os in [linux macos windows] { $roles = ($roles | insert $os $tasks) }
        }
        if $id in $published {
            let tasks = if $id == 'WNSVOUWH' { [pages readme topic examples illustrations prior-version] } else { [protected-tags authorized-squash read-only-build release-qa retry assets notes landing] }
            $roles = ($roles | insert hosted $tasks)
        }
        mut states = {}
        mut sessions = []
        mut gaps = []
        mut build = ''
        mut packages = {}
        for role in ($roles | columns) {
            let r = (verify $root $sha $id $role ($roles | get $role) $build $packages)
            $states = ($states | insert $role $r.state)
            # Hosted proof requires an exact match between native receipts and published ZIPs.
            if $role in [macos windows] and $r.state == 'missing' and $id in $published { continue }
            if $r.state != 'passed' {
                $gaps = ($gaps | append $"($role):($r.state)")
            } else {
                $implementers = ($implementers | append $r.implementers | uniq)
                if $role in [linux macos windows] { $packages = ($packages | insert $role $r) }
                if $role == 'mechanical' { $build = $r.build }
                if $role in [claude openai] { $judge_sessions = ($judge_sessions | append $r.session) }
                if $role in [mechanical qa claude openai] { $sessions = ($sessions | append $r.session) }
            }
        }
        $reviewers = ($reviewers | append $sessions)
        if ($sessions | uniq | length) != ($sessions | length) { $gaps = ($gaps | append 'shared reviewer') }
        for title in ($views | get -o $id | default []) {
            let pair = (comparison $root $id $title $sha $build)
            if $pair == null { $gaps = ($gaps | append $"missing ($title)") } else { $artifacts = ($artifacts | append $pair) }
        }
        if not $clean { $gaps = ($gaps | append 'uncommitted source') }
        let ok = ($gaps | is-empty)
        if not $ok {
            $findings = ($findings | append {id: $"spec.($id)", severity: error, message: ($gaps | str join '; ')})
        }
        $acceptance = ($acceptance | append [[$id ($requirements | length) $states.mechanical $states.qa $ok ($topics | get $id) ($build | str substring 0..<12)]])
        $judges = ($judges | append [[$id $states.claude $states.openai]])
        if $id in $native { $platforms = ($platforms | append [[$id $states.linux $states.macos $states.windows]]) }
        if $id in $published { $publication = ($publication | append [[$id $states.hosted]]) }
    }
    let count = ($acceptance | where {|row| $row.4 == true } | length)
    let integration = (final-review $root $sha $reviewers $implementers)
    $judges = ($judges | append [['Integration' $integration.claude $integration.openai]])
    if $integration.claude != 'passed' or $integration.openai != 'passed' {
        $findings = ($findings | append {id: 'integration' severity: error message: $'claude:($integration.claude); openai:($integration.openai)'})
    }
    if ($judge_sessions | any {|s| $s in $implementers or ($reviewers | where {|other| $other == $s } | length) != 1 }) {
        $findings = ($findings | append {id: 'independence' severity: error message: 'Reused or implementing judge session'})
    }
    if $initial != (evidence-set $root) or $sha != (^git rev-parse HEAD | str trim) or ($clean and (^git status --porcelain --untracked-files=normal | is-not-empty)) {
        error make {msg: 'Candidate or evidence changed during verification'}
    }
    let ok = ($count == 11 and ($findings | is-empty))
    let reason = if $ok { '' } else { $"; ($findings.0.id): ($findings.0.message)" }
    {
        version: 2, confidence: subjective, verdict: (if $ok { 'passed' } else { 'blocked' }),
        summary: $"($count)/11 verified at ($sha | str substring 0..7)($reason)",
        metrics: [{name: 'Verified specs', unit: specs, value: $count, target: 11, direction: higher}],
        findings: $findings, artifacts: $artifacts,
        markdown: ([
            $'Candidate `($sha)` · receipt set `($initial)`'
            'Source lines locate obligations, not passed tests. Build identifies the first 12 SHA-256 digits of the executable verified by mechanical review. Missing evidence is not a negative vote.'
            'Compare reference → candidate: workspace layout and clipping, split continuity, interline spacing, visible sidebar focus, fallback glyphs and terminal status. Frames alone cannot establish motion, accessibility or edit safety.'
            'Both integration votes must cover this receipt set, release QA, bottleneck resolution and cross-spec behavior. Inspect the original receipts under `.pi/loop/proof/<candidate>/`.'
        ] | str join "\n\n"),
        tables: [
            {title: 'Spec acceptance', columns: [Spec SourceLines Mechanical QA Verified Topic Build], rows: $acceptance}
            {title: 'Independent judges', columns: [Spec Claude OpenAI], rows: $judges}
            {title: 'Native platforms', columns: [Spec Linux macOS Windows], rows: $platforms}
            {title: 'Publication evidence', columns: [Spec Hosted], rows: $publication}
        ]
    } | to json -r | save -f $env.PI_LOOP_GATE_REPORT
    if not $ok { exit 1 }
}
