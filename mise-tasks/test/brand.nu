#!/usr/bin/env -S nu --no-config-file
#MISE description="Verify reproducible brand outputs and propagation of input edits"
use std/assert

def main [] {
    let root = ($env.FILE_PWD | path join '../..' | path expand)
    let build = ($root | path join 'mise-tasks/brand/build.nu')
    let temp = (mktemp -d | str trim)
    let failure = (try {
        let source = ($temp | path join 'brand inputs')
        let out = ($temp | path join 'brand outputs')
        mkdir $source
        for name in ['burning-tip.svg' 'burning-tip-medium.svg' 'burning-tip-small.svg' 'notch.svg' 'palette.toml' 'imprint.svg.in'] {
            cp ($root | path join assets brand $name) ($source | path join $name)
        }
        let run = {|| ^nu --no-config-file $build --source-dir $source --out-dir $out }
        do $run
        let files = (glob ($out | path join '*' '*') | sort)
        let hashes = {|| $files | each {|f| open --raw $f | hash sha256 } }
        let first = (do $hashes)
        do $run
        assert equal (do $hashes) $first 'Rebuilding unchanged inputs changed an output'

        let palette_file = ($source | path join 'palette.toml')
        let palette = (open $palette_file)
        $palette | upsert base.coil_gold '#774400' | upsert base.ray_shadow '#223344' | upsert light.ink '#112233' | upsert light.lettering '#445566' | to toml | save -f $palette_file
        for name in [burning-tip burning-tip-medium burning-tip-small notch] {
            let f = ($source | path join $'($name).svg')
            open --raw $f | str replace '</svg>' $'<circle id="edited-($name)" cx="3" cy="3" r="1"/></svg>' | save -f $f
        }
        do $run
        for mode in [light dark] {
            let dir = ($out | path join $mode)
            let tokens = (open ($dir | path join palette.json))
            let logo = (open --raw ($dir | path join burning-tip.svg))
            let text = (open --raw ($dir | path join notch.svg))
            let combined = (open --raw ($dir | path join imprint.svg))
            assert equal ($combined | from xml | get tag) svg
            assert ($logo | str contains 'edited-burning-tip')
            assert ($text | str contains 'edited-notch')
            assert ($combined | str contains $logo)
            assert ($combined | str contains $text)
            for cut in [[name size]; [medium 192] [small 48]] {
                let name = $'burning-tip-($cut.name)'
                let mark = (open --raw ($dir | path join $'($name).svg'))
                let attrs = ($mark | from xml | get attributes)
                assert equal [($attrs.width | into int) ($attrs.height | into int)] [$cut.size $cut.size]
                assert ($mark | str contains $'edited-($name)')
                let gold = if $cut.name == small { 'stop-color' } else { 'fill' }
                assert ($mark | str contains $'($gold)="#774400"')
            }
            assert equal $tokens.ray_shadow '#223344'
            assert ($logo | str contains 'fill="#223344"')
            let expected = if $mode == light { '#112233' } else { $palette.master.ink }
            assert equal $tokens.ink $expected
            assert ($logo | str contains $'fill="($expected)"')
            let expected_word = if $mode == light { '#445566' } else { $palette.dark.lettering }
            assert equal $tokens.lettering $expected_word
            assert ($text | str contains $'fill="($expected_word)"')
        }
        let f = ($source | path join burning-tip.svg)
        open --raw $f | str replace '</svg>' '<path fill="#012345"/></svg>' | save -f $f
        let bad = (^nu --no-config-file $build --source-dir $source --out-dir $out | complete)
        assert ($bad.exit_code != 0 and ($bad.stderr | str contains '#012345')) 'Unknown paint must fail with its value'
        null
    } catch {|err| $err.msg })
    rm -r $temp
    if $failure != null { error make {msg: $failure} }
    print 'Brand: deterministic outputs; geometry and palette edits propagate to standalone and combined SVGs.'
}
