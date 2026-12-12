#!/usr/bin/env -S nu --no-config-file
#MISE description="Run release divan benchmarks with allocation profiling"

use ../scripts/tasks.nu [repo-root]

def main [
    --crate (-p): string   # Optional workspace crate (defaults to nina-core)
    ...filters: string     # Optional divan benchmark name filters
] {
    let root = (repo-root $env.FILE_PWD)
    cd $root

    mut args = ['bench']
    if $crate != null {
        $args = ($args | append ['-p' $crate])
    } else {
        $args = ($args | append ['-p' 'nina-core'])
    }
    if not ($filters | is-empty) {
        $args = ($args | append '--' | append $filters)
    }

    ^cargo ...$args
}
