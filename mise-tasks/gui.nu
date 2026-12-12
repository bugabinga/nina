#!/usr/bin/env -S nu --no-config-file
#MISE description="Launch the GPUI desktop prototype binary with forwarded arguments"

use ../scripts/tasks.nu [repo-root, strip-separator]

def --wrapped main [
    --release (-r)         # Run the release build
    ...gui_args: string    # Arguments forwarded to `nina-gpui`
] {
    let root = (repo-root $env.FILE_PWD)
    cd $root
    let gui_args = (strip-separator $gui_args)

    mut args = ['run' '-p' 'nina-gpui']
    if $release {
        $args = ($args | append '--release')
    }
    if not ($gui_args | is-empty) {
        $args = ($args | append '--' | append $gui_args)
    }

    ^cargo ...$args
}
