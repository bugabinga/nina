#!/usr/bin/env -S nu --no-config-file
#MISE description="Run the repeatable presentation layout performance baseline"

use ../scripts/tasks.nu [repo-root]

def main [
    --release (-r)         # Measure using release optimization (recommended for baselines)
] {
    let root = (repo-root $env.FILE_PWD)
    cd $root

    mut args = ['run' '-p' 'nina-gpui']
    if $release {
        $args = ($args | append '--release')
    }
    $args = ($args | append ['--' '--bench'])
    ^cargo ...$args
}
