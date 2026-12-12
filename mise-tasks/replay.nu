#!/usr/bin/env -S nu --no-config-file
#MISE description="Check the recorded Neovim split and wide-cell redraws"

# Text-only probe of the canonical research redraw fixture with its own grid model: an
# expectation for the same fixture that is independent of the `nina replay` engine.

def expect-cell [grids: record, frame: int, grid: string, row: int, column: int, expected: string] {
    let actual = ($grids | get -o $grid | default [] | get -o $row | default [] | get -o $column)
    if $actual != $expected {
        error make {msg: $"frame ($frame), grid ($grid), row ($row), cell ($column): expected ($expected | to nuon), got ($actual | to nuon)"}
    }
}

def check [fixture: path] {
    let blocks = (open --raw $fixture | from json)
    mut grids = {}
    mut frame = 0
    for block in $blocks {
        let name = ($block | get 0)
        for args in ($block | skip 1) {
            match $name {
                grid_resize => {
                    let id = ($args.0 | into string)
                    let width = $args.1
                    let height = $args.2
                    let old = ($grids | get -o $id | default [])
                    let rows = (0..<$height | each {|y|
                        0..<$width | each {|x| $old | get -o $y | default [] | get -o $x | default ' ' }
                    })
                    $grids = ($grids | upsert $id $rows)
                }
                grid_destroy => { $grids = ($grids | reject ($args.0 | into string)) }
                grid_clear => {
                    let id = ($args.0 | into string)
                    let rows = ($grids | get $id | each {|row| $row | each { ' ' } })
                    $grids = ($grids | upsert $id $rows)
                }
                grid_line => {
                    let id = ($args.0 | into string)
                    let y = $args.1
                    mut x = $args.2
                    mut row = ($grids | get $id | get $y)
                    for cell in $args.3 {
                        let repeat = ($cell | get -o 2 | default 1)
                        for _ in 0..<$repeat {
                            if $x >= ($row | length) { error make {msg: $"grid ($id), row ($y), cell ($x): line exceeds grid width"} }
                            $row = ($row | update $x $cell.0)
                            $x += 1
                        }
                    }
                    let rows = ($grids | get $id | update $y $row)
                    $grids = ($grids | upsert $id $rows)
                }
                flush => {
                    $frame += 1
                    if $frame == 2 and ($grids | columns | '3' in $in) {
                        error make {msg: 'frame 2, grid 3: expected destroyed grid'}
                    }
                    if $frame == 5 {
                        expect-cell $grids $frame '1' 0 40 '│'
                    }
                    if $frame == 6 {
                        for id in ['2' '4'] { expect-cell $grids $frame $id 0 0 ' ' }
                    }
                    if $frame in [7 8] {
                        for id in ['2' '4'] {
                            for cell in (['n' 'i' 'n' 'a' '界' '' 'Z'] | enumerate) {
                                expect-cell $grids $frame $id 0 $cell.index $cell.item
                            }
                        }
                    }
                }
                _ => { error make {msg: $"unsupported event: ($name)"} }
            }
        }
    }
    if $frame != 8 { error make {msg: $"frame count: expected 8, got ($frame)"} }
}

def main [fixture?: path] {
    let canonical = ($env.FILE_PWD | path join '..' '.system' 'research' 'NINA-RESEARCH-JAUAO_7S-deterministic-testing-and-agent-tooling' 'assets' 'split-wide-grid.json' | path expand)
    let path = ($fixture | default $canonical)
    let reproduction = if $fixture == null { 'mise run replay' } else { $"mise run replay -- ($path | to nuon)" }
    let failure = (try { check $path; null } catch {|err| $err.msg })
    let status = if $failure == null { 'PASS' } else { 'FAIL' }
    let detail = ($failure | default '8 flush frames; split and wide-cell expectations verified')
    let report = [
        $"Research fixture probe: ($status)"
        $"Fixture: ($path)"
        $detail
        $"Local reproduction from repository root: ($reproduction)"
        'Scope: text-only expectation for the research fixture with its own grid model, independent of `nina replay`; the replay engine is covered by `mise run test:rust`. Native rendering is not exercised here.'
    ] | str join "\n"
    print $report
    if ($env.GITHUB_STEP_SUMMARY? | is-not-empty) {
        $"### Research fixture probe\n\n```text\n($report)\n```\n" | save --append $env.GITHUB_STEP_SUMMARY
    }
    if $failure != null { exit 1 }
}
