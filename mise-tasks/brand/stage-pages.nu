#!/usr/bin/env -S nu --no-config-file
#MISE description="Stage the branded landing page in a clean gh-pages worktree; never commit or push"

def main [worktree: path] {
    let dest = ($worktree | path expand --strict)
    let root = ($env.FILE_PWD | path join '..' '..' | path expand)
    let gitdir = {|dir| ^git -C $dir rev-parse --path-format=absolute --git-common-dir | str trim }
    if (^git -C $dest rev-parse --show-toplevel | str trim | path expand) != $dest or (do $gitdir $dest) != (do $gitdir $root) or (^git -C $dest branch --show-current | str trim) != 'gh-pages' {
        error make {msg: 'Choose the root of a gh-pages worktree in this repository.'}
    }
    if not (^git -C $dest status --porcelain | str trim | is-empty) { error make {msg: 'The gh-pages worktree must be clean.'} }
    ^nu --no-config-file ($env.FILE_PWD | path join kit.nu)
    let site = ($root | path join assets brand generated site)
    mkdir ($dest | path join brand)
    for name in [index.html .nojekyll brand/imprint-light.svg brand/imprint-dark.svg brand/favicon.svg brand/social-card.png] {
        cp ($site | path join $name) ($dest | path join $name)
    }
    ^git -C $dest status --short
}
