#!/usr/bin/env -S nu --no-config-file
#MISE description="Run all Cargo dependency hygiene checks (audit, deny, machete)"

use ../scripts/tasks.nu [repo-root require-tool]

def main [] {
    let root = (repo-root $env.FILE_PWD)
    cd $root
    require-tool 'cargo-audit'
    require-tool 'cargo-deny'
    require-tool 'cargo-machete'
    ^cargo audit
    ^cargo deny check
    ^cargo machete
}
