#!/usr/bin/env -S nu --no-config-file
#MISE description="Verify rustdoc builds with zero warnings for the workspace or one crate"

use ../../scripts/tasks.nu [repo-root]

def main [
    crate?: string         # Optional workspace crate
] {
    let root = (repo-root $env.FILE_PWD)
    cd $root

    mut args = ['doc' '--no-deps']
    if $crate != null {
        $args = ($args | append ['-p' $crate])
    } else {
        $args = ($args | append '--workspace')
    }

    with-env {RUSTDOCFLAGS: '-D warnings'} {
        ^cargo ...$args
    }
}
