#!/usr/bin/env -S nu --no-config-file
#MISE description="Run fast local verification gate (or full gate with --all), optionally scoped"

use ../scripts/tasks.nu [repo-root normalize-paths git-changed-paths classify-paths]

def main [
    --all (-a)             # Include dependency checks (audit, deny, machete) and rustdoc
    --staged               # Scope to files staged in Git
    --diff: string         # Scope to files changed since Git revision
    ...paths: string       # Optional files or directories to check
] {
    let root = (repo-root $env.FILE_PWD)
    cd $root

    let fmt_script = ($env.FILE_PWD | path join 'fmt.nu')
    let lint_script = ($env.FILE_PWD | path join 'lint.nu')
    let test_rust = ($env.FILE_PWD | path join 'test' 'rust.nu')
    let deps_script = ($env.FILE_PWD | path join 'deps.nu')
    let doc_script = ($env.FILE_PWD | path join 'lint' 'doc.nu')

    let scoped = (not ($paths | is-empty)) or $staged or ($diff != null)
    if not $scoped {
        ^nu --no-config-file $fmt_script --check
        ^nu --no-config-file $lint_script
        ^mise run test
        if $all {
            ^nu --no-config-file $deps_script
        }
        return
    }

    let targets = if not ($paths | is-empty) {
        normalize-paths $root $paths
    } else {
        git-changed-paths $root $staged $diff
    }

    if ($targets | is-empty) {
        print 'check: no matching files in scope.'
        return
    }

    ^nu --no-config-file $fmt_script --check ...$targets
    ^nu --no-config-file $lint_script ...$targets

    let info = (classify-paths $root $targets)
    if not ($info.rust | is-empty) {
        ^nu --no-config-file $test_rust ...$targets
    } else if ('Cargo.toml' in $info.toml) {
        ^nu --no-config-file $test_rust
    }

    if $all {
        ^nu --no-config-file $deps_script
        ^nu --no-config-file $doc_script
    }
}
