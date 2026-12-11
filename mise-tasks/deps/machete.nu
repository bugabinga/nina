#!/usr/bin/env -S nu --no-config-file
#MISE description="Detect unused Cargo dependencies with cargo-machete"

use ../../scripts/tasks.nu [repo-root require-tool]

def main [
    --with-metadata        # Also consult cargo metadata for higher accuracy
] {
    let root = (repo-root $env.FILE_PWD)
    cd $root
    require-tool 'cargo-machete'
    if $with_metadata {
        ^cargo machete --with-metadata
    } else {
        ^cargo machete
    }
}
