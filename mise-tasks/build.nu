#!/usr/bin/env -S nu --no-config-file
#MISE description="Build the workspace or a single crate (dev, release, or profiling profile)"

use ../scripts/tasks.nu [repo-root]

def main [
    crate?: string         # Build nina (desktop and CLI) or a workspace crate
    --release (-r)         # Build with the release profile
    --profile: string      # Explicit Cargo profile (e.g. dev, release, profiling)
    --features: string     # Optional comma-separated Cargo features (e.g. profiling-tracy)
    --all-targets          # Build libs, bins, examples, tests, and benches
] {
    let root = (repo-root $env.FILE_PWD)
    cd $root

    mut args = ['build']
    if $crate == 'nina' {
        $args = ($args | append ['-p' 'nina-gpui'])
    } else if $crate != null {
        $args = ($args | append ['-p' $crate])
    } else {
        $args = ($args | append '--workspace')
    }
    if $profile != null {
        $args = ($args | append ['--profile' $profile])
    } else if $release {
        $args = ($args | append '--release')
    }
    if $features != null {
        $args = ($args | append ['--features' $features])
    }
    if $all_targets {
        $args = ($args | append '--all-targets')
    }

    ^cargo ...$args
}
