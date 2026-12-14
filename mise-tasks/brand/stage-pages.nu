#!/usr/bin/env -S nu --no-config-file
#MISE description="Stage the landing page and user manual in a clean gh-pages worktree; never commit or push"

def main [worktree: path] {
    let dest = ($worktree | path expand --strict)
    let root = ($env.FILE_PWD | path join '..' '..' | path expand)
    let gitdir = {|dir| ^git -C $dir rev-parse --path-format=absolute --git-common-dir | str trim }
    if (^git -C $dest rev-parse --show-toplevel | str trim | path expand) != $dest or (do $gitdir $dest) != (do $gitdir $root) or (^git -C $dest branch --show-current | str trim) != 'gh-pages' {
        error make {msg: 'Choose the root of a gh-pages worktree in this repository.'}
    }
    if not (^git -C $dest status --porcelain --untracked-files=all | str trim | is-empty) { error make {msg: 'The gh-pages worktree must be clean.'} }
    if not (^git -C $dest ls-files --others --ignored --exclude-standard -- help | str trim | is-empty) {
        error make {msg: 'Move ignored files out of help/ before replacing the generated manual.'}
    }
    ^nu --no-config-file ($env.FILE_PWD | path join kit.nu)
    let site = ($root | path join assets brand generated site)
    let temp = (mktemp -d | str trim | path expand --strict)
    let failure = (try {
        ^mise -C $root run --skip-tools manual $temp
        mkdir ($dest | path join brand)
        for name in [index.html .nojekyll brand/imprint-light.svg brand/imprint-dark.svg brand/favicon.svg brand/social-card.png] {
            cp ($site | path join $name) ($dest | path join $name)
        }
        let help = ($dest | path join help)
        # Replace the generated subtree so renamed topics do not linger.
        rm -rf $help
        cp -r ($temp | path join share nina help) $dest
        null
    } catch {|err| $err.msg })
    rm -r $temp
    if $failure != null { error make {msg: $failure} }
    ^git -C $dest status --short
}
