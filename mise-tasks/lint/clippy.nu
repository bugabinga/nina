#!/usr/bin/env -S nu --no-config-file
#MISE description="Run strict Clippy lints for the workspace or a single crate"

use ../../scripts/tasks.nu [repo-root]

def main [
    crate?: string         # Optional workspace crate (e.g. nina-core, nina)
    --fix                  # Apply automatic Clippy suggestions
] {
    let root = (repo-root $env.FILE_PWD)
    cd $root

    mut args = ['clippy']
    if $crate != null {
        $args = ($args | append ['-p' $crate])
    } else {
        $args = ($args | append '--workspace')
    }
    $args = ($args | append '--all-targets')
    if $fix {
        $args = ($args | append ['--fix' '--allow-dirty' '--allow-staged'])
    }
    $args = ($args | append ['--' '-D' 'warnings'])

    ^cargo ...$args
}
