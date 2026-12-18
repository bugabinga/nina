# Keep only scenario identities, failed checks and selected synthetic fixture frames.
def check-mode [mode: record, work: path] {
    let dir = ($work | path join $mode.id)
    mkdir $dir
    let ran = (with-env {NINA_UI_EVIDENCE: $dir} {
        try {
            ^mise run ...$mode.args --screenshots out+err> /dev/null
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
        ^python3 scripts/loop/native-frames.py $mode.id $dir $mode.frame $mode.size ...$mode.expected err> /dev/null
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
    {complete: $complete, rows: $rows, findings: $findings, artifact: $artifact, controls: ($visual.controls | length)}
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
    let controls = ($results | get controls | math sum)
    let summary = if ($findings | is-empty) {
        $"($rows | length) native scenarios passed AT-SPI and visual checks in four launch modes; ($controls) visual mismatch controls rejected"
    } else { $findings.0.message }
    let verdict = if not $complete { 'blocked' } else if ($findings | is-empty) { 'passed' } else { 'failed' }
    {
        version: 2, summary: $summary, verdict: $verdict, confidence: deterministic
        metrics: (if $complete { [{name: 'Native failures', unit: scenarios, value: $failed, target: 0, direction: lower}] } else { [] })
        findings: $findings
        tables: [{title: 'Native scenarios', columns: [Mode Scenario Steps Passed], rows: $rows}]
        artifacts: ($results | get artifact | compact)
    }
}

def main [] {
    let work = (mktemp -d)
    let report = (try { verify $work } catch {|e|
        rm -rf $work
        error make {msg: $e.msg}
    })
    rm -rf $work
    $report | to json -r | save -f $env.PI_LOOP_GATE_REPORT
    if $report.verdict != 'passed' { exit 1 }
}
