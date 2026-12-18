# Keep only scenario identities, failed checks and selected synthetic fixture frames.
def check-mode [mode: record, work: path] {
    let dir = ($work | path join $mode.id)
    mkdir $dir
    let ran = (with-env {NINA_UI_EVIDENCE: $dir} {
        try {
            ^mise run ...$mode.args --screenshots out+err> ($dir | path join run.log)
            true
        } catch { false }
    })
    let cases = (try {
        open --raw ($dir | path join results.jsonl) | lines | each {
            let row = ($in | from json --strict)
            if ($row.case | describe) != 'string' or ($row.steps | describe) != 'int' or $row.steps < 1 or ($row.failed != null and ($row.failed | describe) != 'string') {
                error make {msg: 'Malformed native scenario evidence'}
            }
            $row
        }
    } catch { [] })
    let ids = ($cases | each { $in.case })
    let visual = (try {
        ^python3 scripts/loop/native-frames.py $mode.id $dir $mode.frame $mode.size ...$mode.expected err> ($dir | path join frames.log)
        | from json --strict
    } catch { {cases: {}, frame: 'Visual validator did not complete', controls: []} })
    mut findings = []
    mut rows = []
    for id in $mode.expected {
        let matches = ($cases | where {|c| $c.case == $id })
        let case = if ($matches | length) == 1 { $matches.0 } else { null }
        let defect = if $case == null {
            'Missing or duplicate scenario result'
        } else if $case.failed != null {
            $case.failed
        } else if $id not-in ($visual.cases | columns) {
            'Missing scenario visual contract'
        } else {
            let failed = ($visual.cases | get $id)
            if $failed != null { $"Visual: ($failed)" }
        }
        $rows = ($rows | append [[$mode.title $id $case.steps? ($defect == null)]])
        if $defect != null {
            let key = ($id | str replace --all --regex '[:/]' '.')
            $findings = ($findings | append {id: $"native.($mode.id).($key)", severity: error, message: $"($mode.title): ($id): ($defect)"})
        }
    }
    let complete = (($ids | sort) == ($mode.expected | sort))
    if not $complete or (not $ran and ($findings | is-empty)) {
        let issue = if $complete { 'runner exited unsuccessfully' } else { 'incomplete scenario inventory' }
        $findings = ($findings | append {id: $"native.($mode.id).runner", severity: error, message: $"($mode.title): ($issue)"})
    }
    let image = ($dir | path join $mode.frame)
    let filename = $"native-($mode.id).png"
    let artifact = (try {
        # Decode the entire frame; header dimensions alone cannot detect truncated captures.
        let image_info = (^magick -regard-warnings $image -format '%wx%h %k' info: err> /dev/null | split row ' ')
        if $image_info.0 == $mode.size and ($image_info.1 | into int) > 1 {
            cp $image ($env.PI_LOOP_ARTIFACTS | path join $filename)
            {kind: image, title: $mode.title, path: $filename}
        }
    } catch { null })
    if $artifact == null or $visual.frame != null {
        let reason = ($visual.frame | default $"expected nonblank ($mode.size) Weston frame; check capture and ImageMagick")
        $findings = ($findings | append {id: $"native.($mode.id).frame", severity: error, message: $"($mode.title): ($reason)"})
    }
    let controls = ($visual.controls | each {|row| [$mode.title] | append $row })
    {complete: $complete, rows: $rows, findings: $findings, artifact: $artifact, controls: $controls, steps: ($visual.steps? | default [])}
}

# Keep original settled frames, including on failures. Only these synthetic
# fixture files may enter the dashboard. Never include a desktop or trace dump.
def comparisons [work: path] {
    let lab = 'inspector/nina-frame-lab--run'
    let replay = 'inspector/nina-frame-lab-replay--split'
    let tabs = 'workspace/nina-accessibility--run'
    let external = 'external/nina-external-window--run'
    let pairs = [
        ['Same-name tabs: second to third' $'($tabs)--first-beta' $'($tabs)--beta']
        ['Styled cells: normal to high contrast' $'($tabs)--alpha' 'contrast/nina-accessibility--high_contrast--alpha']
        ['Inspector: baseline to override' $'($lab)--baseline' $'($lab)--override']
        ['Replay: received to published' $'($replay)--received' $'($replay)--flush']
        ['External window: visible to restored' $'($external)--visible' $'($external)--restored']
    ]
    $pairs | enumerate | each {|pair|
        let source = ($work | path join $'($pair.item.1).png')
        let target = ($work | path join $'($pair.item.2).png')
        if ($source | path type) == 'file' and ($target | path type) == 'file' {
            let before = $'native-($pair.index)-before.png'
            let after = $'native-($pair.index)-after.png'
            cp $source ($env.PI_LOOP_ARTIFACTS | path join $before)
            cp $target ($env.PI_LOOP_ARTIFACTS | path join $after)
            {kind: comparison title: $pair.item.0 reference: $before actual: $after}
        }
    }
}

def verify [work: path] {
    let root = ('.agents/skills/ui-driver/scripts/scenarios' | path expand)
    let special = [nina/frame-lab nina/frame-lab-replay nina/external-window]
    let live = (glob ($root | path join '**/*.py')
        | where {|f| not (($f | path basename) | str starts-with '_') }
        | each {|f| $f | path relative-to $root | str replace -r '[.]py$' '' }
        | where {|name| $name not-in $special }
        | append [generic/actionable-controls nina/accessibility]
        | uniq | sort | each {|name| $"($name):run" })
    let high = ($live | each {|id| if $id == 'nina/accessibility:run' { 'nina/accessibility:high_contrast' } else { $id } })
    let lab = [
        'generic/actionable-controls:run' 'nina/accessibility:dev' 'nina/frame-lab:run'
        'nina/frame-lab:end_session' 'nina/frame-lab-replay:run'
        'nina/frame-lab-replay:split' 'nina/frame-lab-replay:retained'
    ]
    let modes = [
        {id: workspace, title: Workspace, args: ['qa:ui'], expected: $live, frame: workspace.png, size: 1200x760}
        {id: contrast, title: 'High contrast', args: ['qa:ui' '--high-contrast'], expected: $high, frame: workspace.png, size: 1200x760}
        {id: inspector, title: Inspector, args: ['verify:ui-driver' '--inspector'], expected: $lab, frame: 03-frame-lab.png, size: 1920x1080}
        {id: external, title: 'External window', args: ['qa:ui' '--scenario' nina/external-window], expected: ['nina/external-window:run'], frame: external.png, size: 1200x760}
    ]
    let results = ($modes | enumerate | each {|item|
        {activity: $"Checking ($item.item.title)", current: $item.index, total: ($modes | length)} | to json -r | save -f $env.PI_LOOP_GATE_PROGRESS
        check-mode $item.item $work
    })
    let rows = ($results | get rows | reduce -f [] {|r, acc| $acc | append $r })
    let findings = ($results | get findings | flatten)
    let complete = ($results | all {|r| $r.complete })
    let failed = ($rows | where {|r| not $r.3 } | length)
    let rejected = ($results | get controls | reduce -f [] {|r, acc| $acc | append $r })
    let controls = ($rejected | length)
    let steps = ($results | get steps | reduce -f [] {|r, acc| $acc | append $r })
    let summary = if ($findings | is-empty) {
        $"($rows | length) native scenarios passed AT-SPI and visual checks in four launch modes; ($controls) visual mismatch controls rejected"
    } else { $findings.0.message }
    let verdict = if not $complete { 'blocked' } else if ($findings | is-empty) { 'passed' } else { 'failed' }
    {
        version: 2, summary: $summary, verdict: $verdict, confidence: deterministic
        metrics: (if $complete { [{name: 'Native failures', unit: scenarios, value: $failed, target: 0, direction: lower}] } else { [] })
        findings: $findings
        markdown: 'Compare **before → after**, not expected → actual. Both sides are original Weston frames from this run. Check the highlighted tab while the selected buffer stays fixed, the wide character and adjacent Z, the editor edge under the override, the replay counter at flush, and focus after closing the external window. Settled frames do not prove motion quality.'
        tables: [
            {title: 'Native scenarios', columns: [Mode Scenario Steps Passed], rows: $rows}
            {title: 'Replay step agreement', columns: [Variant Checkpoint 'AT-SPI step' 'Visible step (OCR)'], rows: $steps}
            {title: 'Rejected substitutions', columns: [Mode Scenario Substitution Reason], rows: $rejected}
        ]
        artifacts: ($results | get artifact | compact | append (comparisons $work))
    }
}

# Keep each mode's runner log, AT-SPI results and original frames locally.
def keep [work: path] {
    let debug = $env.NINA_GATE_DEBUG
    ls $work | each {|entry| cp -r $entry.name $debug } | ignore
    rm -rf $work
}

def main [] {
    let work = (mktemp -d)
    let report = (try { verify $work } catch {|e|
        keep $work
        error make {msg: $e.msg}
    })
    keep $work
    let report = if $report.verdict == 'passed' { $report } else {
        $report | upsert next ([($report.next? | default '') 'Local runner logs and frames: .pi/loop/debug/workspace/'] | str join ' ' | str trim)
    }
    $report | to json -r | save -f $env.PI_LOOP_GATE_REPORT
    if $report.verdict != 'passed' { exit 1 }
}
