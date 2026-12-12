#!/usr/bin/env -S nu --no-config-file
#MISE description="Run the nina CLI binary with forwarded arguments"

use ../scripts/tasks.nu [repo-root, strip-separator]

def --wrapped main [
    --release (-r)         # Run the release build
    ...nina_args: string   # Arguments forwarded to `nina`
] {
    let root = (repo-root $env.FILE_PWD)
    cd $root
    let nina_args = (strip-separator $nina_args)

    mut args = ['run' '-p' 'nina']
    if $release {
        $args = ($args | append '--release')
    }
    if not ($nina_args | is-empty) {
        $args = ($args | append '--' | append $nina_args)
    }

    ^cargo ...$args
}
