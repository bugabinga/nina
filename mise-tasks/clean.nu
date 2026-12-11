#!/usr/bin/env -S nu --no-config-file
#MISE description="Clean Cargo build artifacts"

use ../scripts/tasks.nu [repo-root]

def main [
    crate?: string         # Optional crate to clean
] {
    let root = (repo-root $env.FILE_PWD)
    cd $root
    if $crate != null {
        ^cargo clean -p $crate
    } else {
        ^cargo clean
    }
}
