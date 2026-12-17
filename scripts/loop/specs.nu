# Read-only acceptance ledger. Nothing in this task approves a review or publishes a build.
const baseline = '99a64bdf4b5959382f4d0632593564eb71474998'
const ids = [GXVKOCHL JUFOGQCC LJZHA2XM NCVDP_IC QBPHA3YR RUIBTQWT WNSVOUWH W_9__STT XA8JNXMP XDZTGSKY YFWXLKEE]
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

# Reject metadata-only CI, cancelled jobs and checks from a different revision.
def native-proof [r: record] {
    let run = ($r.run | split row '/' | last)
    let jobs = (^gh api $"repos/bugabinga/nina/actions/runs/($run)/jobs?per_page=100" | from json | get jobs)
    let os = ({linux: Linux, macos: macOS, windows: Windows} | get $r.platform)
    let matching = ($jobs | where {|j|
        $j.head_sha == $r.revision and $j.conclusion == 'success' and ($j.name ends-with $"Native / ($os)")
        and ($j.steps | any {|s| $s.name == 'Build, extract and verify the native package' and $s.conclusion == 'success' })
    })
    ($matching | length) == 1
}

def hosted-proof [r: record] {
    let release = (^gh api repos/bugabinga/nina/releases/latest | from json)
    let tag = $release.tag_name
    if $tag !~ '^v[0-9]+\.[0-9]+\.[0-9]+$' or $tag != $r.tag or $release.draft or $release.prerelease { return false }
    let commit = (^gh api $"repos/bugabinga/nina/commits/($tag)" --jq '.sha' | str trim)
    if $commit != $r.revision { return false }
    let assets = ($release.assets | get name)
    for name in [nina-linux-x86_64.zip nina-macos-aarch64.zip nina-windows-x86_64.zip provenance.json SHA256SUMS] {
        if $name not-in $assets { return false }
    }
    if $r.spec == 'WNSVOUWH' {
        let files = ($r.bundled | transpose name digest)
        if 'index.html' not-in ($files | get name) or 'reference.html' not-in ($files | get name) or not ($files | any {|f| $f.name =~ '\.(svg|png|webp)$' }) { return false }
        for file in $files {
            if $file.name !~ '^[A-Za-z0-9_/-]+\.[A-Za-z0-9]+$' { return false }
            let hash = (^curl --fail --silent --max-time 20 --max-filesize 16777216 $"https://bugabinga.github.io/nina/help/($file.name)" | hash sha256)
            if $hash != $file.digest { return false }
        }
    }
    true
}

# Each receipt is independently authored. Citations link observations to content-addressed
# primary evidence. The orchestrator must inspect the originals before admitting receipts.
def verify [root: path, sha: string, id: string, role: string, keys: list<string>, build: string] {
    let file = ($root | path join $id $"($role).json")
    if not ($file | path exists) { return {state: missing} }
    try {
        if (ls $file | first | get size) > 1mib { return {state: oversized} }
        let r = (open --raw $file | from json)
        if $r.revision != $sha or $r.spec != $id or $r.role != $role or $r.verdict != 'passed' { return {state: stale-or-failed} }
        if $r.build !~ '^[a-f0-9]{64}$' or ($build != '' and $r.build != $build) { return {state: wrong-build} }
        if $r.session !~ '^[a-zA-Z0-9_.:-]{8,128}$' or $r.session in $r.implementers or ($r.implementers | is-empty) { return {state: not-independent} }
        if $role in [claude openai] and ($r.family != $role or $r.model == '' or $r.fresh != true) { return {state: wrong-judge} }
        if $role in [linux macos windows] and ($r.platform != $role or $r.native != true or $r.run !~ '^https://github.com/[Bb]ugabinga/nina/actions/runs/[0-9]+$') { return {state: wrong-runner} }
        if $role in [linux macos windows] and not (native-proof $r) { return {state: unverified-ci} }
        if $role == 'hosted' and not (hosted-proof $r) { return {state: unverified-release} }
        if $role == 'qa' and ($r.platform != 'linux' or $r.fresh != true or $r.blind != true) { return {state: wrong-qa} }
        if ($r.checks | columns | sort) != ($keys | sort) { return {state: incomplete} }
        let refs = ($r.checks | transpose key proof)
        for row in $refs {
            if $row.proof.verdict != 'passed' or ($row.proof.observation | str trim | is-empty) {
                return {state: $"unverified:($row.key)"}
            }
        }
        for digest in ($refs | get proof.digest | uniq) { blob $root $digest | ignore }
        {state: passed, build: $r.build, session: $r.session}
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
        for role in ($roles | columns) {
            let r = (verify $root $sha $id $role ($roles | get $role) $build)
            $states = ($states | insert $role $r.state)
            if $r.state != 'passed' {
                $gaps = ($gaps | append $"($role):($r.state)")
            } else {
                if $role == 'mechanical' { $build = $r.build }
                if $role in [mechanical qa claude openai] { $sessions = ($sessions | append $r.session) }
            }
        }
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
        $acceptance = ($acceptance | append [[$id ($requirements | length) $states.mechanical $states.qa $ok]])
        $judges = ($judges | append [[$id $states.claude $states.openai]])
        if $id in $native { $platforms = ($platforms | append [[$id $states.linux $states.macos $states.windows]]) }
        if $id in $published { $publication = ($publication | append [[$id $states.hosted]]) }
    }
    let count = ($acceptance | where {|row| $row.4 == true } | length)
    let ok = ($count == 11)
    let reason = if $ok { '' } else { $"; ($findings.0.id): ($findings.0.message)" }
    {
        version: 2, confidence: subjective, verdict: (if $ok { 'passed' } else { 'blocked' }),
        summary: $"($count)/11 verified at ($sha | str substring 0..7)($reason)",
        metrics: [{name: 'Verified specs', unit: specs, value: $count, target: 11, direction: higher}],
        findings: $findings, artifacts: $artifacts,
        tables: [
            {title: 'Spec acceptance', columns: [Spec SourceLines Mechanical QA Verified], rows: $acceptance}
            {title: 'Independent judges', columns: [Spec Claude OpenAI], rows: $judges}
            {title: 'Native platforms', columns: [Spec Linux macOS Windows], rows: $platforms}
            {title: 'Publication evidence', columns: [Spec Hosted], rows: $publication}
        ]
    } | to json -r | save -f $env.PI_LOOP_GATE_REPORT
    if not $ok { exit 1 }
}
