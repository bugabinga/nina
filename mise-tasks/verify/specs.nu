#!/usr/bin/env -S nu --no-config-file
#MISE description="Verify frozen Nina acceptance cases against independent evidence"

use ../../scripts/tasks.nu [repo-root]

def main [] {
    cd (repo-root $env.FILE_PWD)
    ^nu --no-config-file mise-tasks/verify/loop.nu specs
}
