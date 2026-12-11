#!/usr/bin/env -S nu --no-config-file
#MISE description="Run Nina Rust core, CLI, replay, and live Nvim session tests"

def main [] {
    let root = ($env.FILE_PWD | path join '../..' | path expand)
    cd $root
    ^cargo test --workspace
}
