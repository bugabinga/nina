#!/usr/bin/env -S nu --no-config-file
#MISE description="Build themed Nina artwork and the Imprint lockups from SVG sources"

# Preserve namespaces, geometry and <use> references verbatim; change only paint literals.
def paint-seal [seal: string, roles: record, palette: record] {
    $seal | str replace --all --regex '(fill|stroke|stop-color)="(#[[:xdigit:]]{6})"' {|attribute, literal|
        let role = ($roles | get -o ($literal | str lowercase))
        if $role == null { error make {msg: $'Unmapped Burning Tip paint ($literal); give it a role in palette.toml [master]'} }
        $'($attribute)="($palette | get $role)"'
    }
}

# Nested SVGs retain their intrinsic size; scale that viewport into the lockup slot.
def viewport [svg: string] {
    let attrs = ($svg | from xml | get attributes)
    $'0 0 ($attrs.width | into float) ($attrs.height | into float)'
}

def main [--source-dir: path, --out-dir: path] {
    let source = ($source_dir | default ($env.FILE_PWD | path join '..' '..' 'assets' 'brand') | path expand)
    let out = ($out_dir | default ($source | path join 'generated'))
    let colors = (open ($source | path join 'palette.toml'))
    let base = ($colors.master | merge $colors.base)
    let roles = ($colors.master | transpose role paint | reduce -f {} {|row, index|
        let paint = ($row.paint | str lowercase)
        if $paint in $index { error make {msg: $'Ambiguous master paint: ($paint)'} }
        $index | insert $paint $row.role
    })
    let seal = (open --raw ($source | path join 'burning-tip.svg') | str replace --all "\r\n" "\n" | str trim)
    let word = (open --raw ($source | path join 'notch.svg') | str replace --all "\r\n" "\n" | str trim)
    let template = (open --raw ($source | path join 'imprint.svg.in')
        | str replace --all "\r\n" "\n"
        | str replace SEAL_VIEWPORT (viewport $seal)
        | str replace WORD_VIEWPORT (viewport $word))
    # Alpha is a composition decision, not a paint: retain more of the rose on paper.
    let stops = [[offset light dark];
        [0 1 1] [.24 1 1] [.32 .91 .85] [.40 .61 .47] [.47 .35 .23]
        [.62 .36 .24] [.69 .59 .46] [.77 .90 .85] [.86 1 1] [1 1 1]
    ]
    for mode in [light dark] {
        let palette = ($base | merge ($colors | get $mode))
        let logo = (paint-seal $seal $roles $palette)
        let lettering = ($word | str replace --all 'fill="currentColor"' $'fill="($palette.lettering)"')
        let fade = ($stops | each {|s|
            $'<stop offset="($s.offset)" stop-color="white" stop-opacity="($s | get $mode)"/>'
        } | str join "\n      ")
        let dest = ($out | path join $mode)
        mkdir $dest
        $palette | to json --indent 2 | save -f ($dest | path join 'palette.json')
        $logo | save -f ($dest | path join 'burning-tip.svg')
        for name in ['burning-tip-medium.svg' 'burning-tip-small.svg'] {
            let cut = (open --raw ($source | path join $name) | str replace --all "\r\n" "\n" | str trim)
            paint-seal $cut $roles $palette | save -f ($dest | path join $name)
        }
        $lettering | save -f ($dest | path join 'notch.svg')
        $template | str replace '<!-- fade-stops -->' $fade | str replace '<!-- burning-tip -->' $logo | str replace '<!-- notch -->' $lettering | save -f ($dest | path join 'imprint.svg')
    }
}
