#!/usr/bin/env -S nu --no-config-file
#MISE description="Scan Cargo.lock for RustSec security advisories"

use ../../scripts/tasks.nu [repo-root require-tool]

def main [] {
    let root = (repo-root $env.FILE_PWD)
    cd $root
    require-tool 'cargo-audit'
    ^cargo audit
}
