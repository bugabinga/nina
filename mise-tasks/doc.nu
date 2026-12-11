#!/usr/bin/env -S nu --no-config-file
#MISE description="Build rustdoc with warnings denied for the workspace or one crate"

use ../scripts/tasks.nu [repo-root]

def main [
    crate?: string         # Optional workspace crate
    --open                 # Open generated documentation in browser
] {
    let root = (repo-root $env.FILE_PWD)
    cd $root

    mut args = ['doc' '--no-deps']
    if $crate != null {
        $args = ($args | append ['-p' $crate])
    } else {
        $args = ($args | append '--workspace')
    }
    if $open {
        $args = ($args | append '--open')
    }

    with-env {RUSTDOCFLAGS: '-D warnings'} {
        ^cargo ...$args
    }
}
