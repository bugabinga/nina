#!/usr/bin/env -S nu --no-config-file
#MISE description="Build rustdoc with warnings denied for the workspace or one crate"

use ../scripts/tasks.nu [repo-root]

def main [
    crate?: string         # Optional workspace crate
    --open                 # Open generated documentation in browser
] {
    let root = (repo-root $env.FILE_PWD)
    cd $root

    let scope = if $crate != null { ['-p' $crate] } else { ['--workspace'] }
    let open_flag = if $open { ['--open'] } else { [] }
    let args = (['doc' '--no-deps'] | append $scope | append $open_flag)

    with-env {RUSTDOCFLAGS: '-D warnings'} {
        ^cargo ...$args
    }
}
