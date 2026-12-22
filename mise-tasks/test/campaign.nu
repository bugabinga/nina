#!/usr/bin/env -S nu --no-config-file
#MISE description="Exercise presentation analysis with synthetic captures, without timing the host"

use ../../scripts/tasks.nu [repo-root]

def main [] {
    cd (repo-root $env.FILE_PWD)
    ^nu --no-config-file scripts/loop/latency-test.nu
}
