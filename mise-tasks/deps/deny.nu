#!/usr/bin/env -S nu --no-config-file
#MISE description="Verify dependency advisories, licenses, bans, and sources with cargo-deny"

use ../../scripts/tasks.nu [repo-root require-tool]

def main [
    ...checks: string      # Optional subset: advisories, bans, licenses, sources
] {
    let root = (repo-root $env.FILE_PWD)
    cd $root
    require-tool 'cargo-deny'
    if ($checks | is-empty) {
        ^cargo deny check
    } else {
        ^cargo deny check ...$checks
    }
}
