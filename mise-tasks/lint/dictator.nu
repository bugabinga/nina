#!/usr/bin/env -S nu --no-config-file
#MISE description="Run dictator structural lints on all files, changed files, or scoped paths"

use ../../scripts/tasks.nu [repo-root require-tool normalize-paths]

def main [
    --fix (-f)             # Auto-fix structural violations
    --staged               # Only report lines staged for commit
    --diff: string         # Only report lines changed since Git revision
    --format: string       # Output format: human, json, or github
    ...paths: string       # Optional files or directories (defaults to '.')
] {
    let root = (repo-root $env.FILE_PWD)
    cd $root
    require-tool 'dictator'

    mut args = ['lint']
    if $fix {
        $args = ($args | append '--fix')
    }
    if $staged {
        $args = ($args | append '--staged')
    }
    if $diff != null {
        $args = ($args | append ['--diff' $diff])
    }
    if $format != null {
        $args = ($args | append ['--format' $format])
    }

    if not ($paths | is-empty) {
        let targets = (normalize-paths $root $paths)
        $args = ($args | append $targets)
    } else if (not $staged) and ($diff == null) {
        $args = ($args | append '.')
    }

    ^dictator ...$args
}
