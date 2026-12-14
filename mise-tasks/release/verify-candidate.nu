#!/usr/bin/env -S nu --no-config-file
#MISE description="Verify a reviewed release candidate and optionally its squash; output JSON"

use ../../scripts/release-candidate.nu verify-candidate

def main [base: string, head: string, --merged: string, --repo: string] {
    let repo = ($repo | default ($env.GITHUB_REPOSITORY? | default ''))
    verify-candidate $base $head $repo $merged | select version public_notes | to json --raw | print
}
