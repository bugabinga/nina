#!/usr/bin/env -S nu --no-config-file
#MISE description="Format or verify formatting for all files or scoped files/folders"

use ../scripts/tasks.nu [repo-root require-tool normalize-paths git-changed-paths classify-paths]

def main [
    --check (-c)           # Verify formatting without modifying files
    --staged               # Scope to files staged in Git
    --diff: string         # Scope to files changed since Git revision
    ...paths: string       # Optional files or directories to format/check
] {
    let root = (repo-root $env.FILE_PWD)
    cd $root

    require-tool 'rustfmt'
    require-tool 'taplo'
    require-tool 'dictator'

    let scoped = (not ($paths | is-empty)) or $staged or ($diff != null)
    if not $scoped {
        if $check {
            ^cargo fmt --all -- --check
            ^taplo fmt --check
            ^dictator lint .
        } else {
            ^cargo fmt --all
            ^taplo fmt
            ^dictator dictate .
        }
        return
    }

    let targets = if not ($paths | is-empty) {
        normalize-paths $root $paths
    } else {
        git-changed-paths $root $staged $diff
    }

    if ($targets | is-empty) {
        print 'fmt: no matching files in scope.'
        return
    }

    let info = (classify-paths $root $targets)

    if not ($info.rust | is-empty) {
        mut fmt_args = ['--edition' '2024']
        if $check {
            $fmt_args = ($fmt_args | append '--check')
        }
        ^rustfmt ...$fmt_args ...$info.rust
    }

    if not ($info.toml | is-empty) {
        if $check {
            ^taplo fmt --check ...$info.toml
        } else {
            ^taplo fmt ...$info.toml
        }
    }

    if $check {
        ^dictator lint ...$targets
    } else {
        ^dictator dictate ...$targets
    }
}
