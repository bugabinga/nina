#!/usr/bin/env -S nu --no-config-file
#MISE description="Build the workspace or a single crate"

use ../scripts/tasks.nu [repo-root]

def main [
    crate?: string         # Optional workspace crate (e.g. nina-core, nina)
    --release (-r)         # Build with the release profile
    --all-targets          # Build libs, bins, examples, tests, and benches
] {
    let root = (repo-root $env.FILE_PWD)
    cd $root

    mut args = ['build']
    if $crate != null {
        $args = ($args | append ['-p' $crate])
    } else {
        $args = ($args | append '--workspace')
    }
    if $release {
        $args = ($args | append '--release')
    }
    if $all_targets {
        $args = ($args | append '--all-targets')
    }

    ^cargo ...$args
}
