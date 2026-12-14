#!/usr/bin/env -S nu --no-config-file
#MISE description="Verify a reviewed release candidate and optionally its squash; output JSON"

use ../../scripts/release-candidate.nu [verify-candidate verify-pr-identity verify-pr]

def main [base: string, head: string, --merged: string, --repo: string, --pr-json: path] {
    let repo = ($repo | default ($env.GITHUB_REPOSITORY? | default ''))
    let proof = (verify-candidate $base $head $repo $merged)
    if $pr_json != null {
        let pr = (open --raw $pr_json | from json)
        verify-pr-identity $pr $repo $head $merged
        verify-pr $pr $proof
    }
    $proof | select version public_notes | to json --raw | print
}
