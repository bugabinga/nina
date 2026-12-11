#!/usr/bin/env -S nu --no-config-file
#MISE description="Build README, Pages, social preview and desktop artwork (requires rsvg-convert)"

# A slot fits the intrinsic canvas. The enclosed drawing keeps its own coordinate system.
def canvas [svg: string] {
    let attrs = ($svg | from xml | get attributes)
    $'0 0 ($attrs.width) ($attrs.height)'
}

def png [source: path, dest: path, width: int] {
    ^rsvg-convert --width $width --output $dest $source
}

def main [--sync-docs # Refresh the two tracked GitHub-facing SVGs instead of checking them
] {
    if (which rsvg-convert | is-empty) { error make {msg: 'Install librsvg (rsvg-convert) to render the brand kit.'} }
    let root = ($env.FILE_PWD | path join '..' '..' | path expand)
    let art = ($root | path join assets brand)
    let out = ($art | path join generated)
    ^nu --no-config-file ($env.FILE_PWD | path join build.nu) --source-dir $art --out-dir $out
    let dark = ($out | path join dark)
    let light = ($out | path join light)
    let night = (open ($dark | path join palette.json))
    let day = (open ($light | path join palette.json))
    let site = ($out | path join site)
    let web = ($site | path join brand)
    mkdir $web

    let seal = (open --raw ($dark | path join burning-tip.svg))
    let word = (open --raw ($dark | path join notch.svg))
    let card = ($out | path join social-card.svg)
    open --raw ($art | path join social-card.svg.in) | str replace CARD_SURFACE $night.surface | str replace SEAL_VIEWPORT (canvas $seal) | str replace WORD_VIEWPORT (canvas $word) | str replace '<!-- seal -->' $seal | str replace '<!-- lettering -->' $word | save -f $card
    let banner = ($web | path join social-card.png)
    png $card $banner 1280
    # PNG IHDR width and height: the GitHub template is exactly 1280 by 640.
    if (open --raw $banner | bytes at 16..23) != 0x[00000500 00000280] {
        error make {msg: 'Social preview no longer matches the 1280 × 640 template.'}
    }

    for mode in [light dark] {
        let src = ($out | path join $mode)
        cp ($src | path join imprint.svg) ($web | path join $'imprint-($mode).svg')
        let desktop = ($out | path join desktop $mode)
        mkdir $desktop
        for size in [16 32 48 64 128 192 256 512 1024] {
            let drawing = if $size <= 64 { 'burning-tip-small.svg' } else if $size <= 256 { 'burning-tip-medium.svg' } else { 'burning-tip.svg' }
            png ($src | path join $drawing) ($desktop | path join $'nina-($size).png') $size
        }
    }
    # Browser tabs have little room: retain the small drawing but trim its outer padding.
    let small = (open --raw ($dark | path join burning-tip-small.svg))
    $small | str replace 'viewBox="-100 -100 200 200"' 'viewBox="-77 -77 154 154"' | save -f ($web | path join favicon.svg)
    open --raw ($root | path join site index.html.in) | str replace --all LIGHT_SURFACE $day.surface | str replace --all DARK_SURFACE $night.surface | str replace --all LIGHT_INK $day.lettering | str replace --all DARK_INK $night.lettering | save -f ($site | path join index.html)
    '' | save -f ($site | path join .nojekyll)

    # GitHub must display these without running a build or guessing a reader's theme.
    let imprint = (open --raw ($dark | path join imprint.svg))
    let tile = $'<svg xmlns="http://www.w3.org/2000/svg" width="300" height="254" viewBox="0 0 300 254"><rect width="300" height="254" rx="12" fill="($night.surface)"/>($imprint)</svg>'
    let docs = ($root | path join assets brand docs)
    if $sync_docs { mkdir $docs }
    for item in [{name: imprint.svg, svg: $tile} {name: seal.svg, svg: $small}] {
        let path = ($docs | path join $item.name)
        if $sync_docs { $item.svg | save -f $path } else if (not ($path | path exists)) or (open --raw $path | str replace --all "\r\n" "\n") != $item.svg {
            error make {msg: 'Tracked documentation artwork is stale. Run mise run brand:kit --sync-docs.'}
        }
    }
    print $banner
}
