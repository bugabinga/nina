#!/usr/bin/env -S nu --no-config-file
#MISE description="Lint and verify formatting of all or scoped TOML files with taplo"

use ../../scripts/tasks.nu [repo-root require-tool normalize-paths classify-paths]

def main [
    --fix (-f)             # Format TOML files in place before linting
    ...paths: string       # Optional TOML files or directories
] {
    let root = (repo-root $env.FILE_PWD)
    cd $root
    require-tool 'taplo'

    if ($paths | is-empty) {
        if $fix {
            ^taplo fmt
        } else {
            ^taplo fmt --check
        }
        ^taplo lint
        return
    }

    let targets = (normalize-paths $root $paths)
    let info = (classify-paths $root $targets)
    if ($info.toml | is-empty) {
        print 'lint:toml: no TOML files in scope.'
        return
    }

    if $fix {
        ^taplo fmt ...$info.toml
    } else {
        ^taplo fmt --check ...$info.toml
    }
    ^taplo lint ...$info.toml
}
