#!/usr/bin/env -S nu --no-config-file
#MISE description="Run Rust tests (nextest + doctests) for all, crates, files, dirs, or filters"

use ../../scripts/tasks.nu [repo-root require-tool normalize-paths crate-for-path]

def is-existing-path [root: path, raw: string] {
    let base = ($env.MISE_ORIGINAL_CWD? | default $root | path expand)
    if ($raw | str starts-with '/') {
        $raw | path exists
    } else {
        (($base | path join $raw) | path exists) or (($root | path join $raw) | path exists)
    }
}

def main [
    --crate (-p): string   # Scope to one workspace crate (e.g. nina-core, nina)
    --test-file: string    # Run one integration test target (e.g. live_session)
    --log: string          # Enable tracing filter (sets NINA_LOG & RUST_LOG, implies --nocapture)
    --doc                  # Run doctests only
    --no-doc               # Skip doctests
    --ignored              # Run only #[ignore] tests (e.g. opt-in bugabinga profile)
    --all                  # Run both normal and #[ignore] tests
    --nocapture            # Stream test stdout/stderr live
    ...targets: string     # Optional file/dir paths OR test-name filters
] {
    let root = (repo-root $env.FILE_PWD)
    cd $root
    require-tool 'cargo-nextest'

    mut crates: list<string> = if $crate != null { [$crate] } else { [] }
    mut test_bins: list<string> = if $test_file != null { [$test_file] } else { [] }
    mut filters: list<string> = []

    for item in $targets {
        if (is-existing-path $root $item) {
            let rel = (normalize-paths $root [$item] | get 0)
            let abs = ($root | path join $rel)
            let owner = (crate-for-path $rel)
            if $owner != null {
                $crates = ($crates | append $owner | uniq)
            }
            if ($abs | path type) == 'file' and ($rel | str ends-with '.rs') {
                let parts = ($rel | path split)
                let stem = ($rel | path parse | get stem)
                if ('tests' in $parts) {
                    $test_bins = ($test_bins | append $stem | uniq)
                } else if $stem != 'lib' and $stem != 'main' and $stem != 'mod' {
                    $filters = ($filters | append $"($stem)::")
                }
            }
        } else {
            $filters = ($filters | append $item)
        }
    }

    if not $doc {
        mut nextest = ['nextest' 'run']
        if ($crates | is-empty) {
            $nextest = ($nextest | append '--workspace')
        } else {
            for c in $crates {
                $nextest = ($nextest | append ['-p' $c])
            }
        }
        for tb in $test_bins {
            $nextest = ($nextest | append ['--test' $tb])
        }
        if $ignored {
            $nextest = ($nextest | append ['--run-ignored' 'only'])
        } else if $all {
            $nextest = ($nextest | append ['--run-ignored' 'all'])
        }
        if $nocapture or ($log != null) {
            $nextest = ($nextest | append '--no-capture')
        }
        if not ($filters | is-empty) {
            $nextest = ($nextest | append $filters)
        }
        let nextest_args = $nextest
        if $log != null {
            with-env {NINA_LOG: $log, RUST_LOG: $log} {
                ^cargo ...$nextest_args
            }
        } else {
            ^cargo ...$nextest_args
        }
    }

    # Nextest does not run rustdoc tests; run them when requested or on unscoped/crate runs.
    let run_doctests = $doc or (
        (not $no_doc)
        and (not $ignored)
        and ($test_bins | is-empty)
        and ($filters | is-empty)
    )
    if $run_doctests {
        mut doc_args = ['test' '--doc']
        if ($crates | is-empty) {
            $doc_args = ($doc_args | append '--workspace')
        } else {
            for c in $crates {
                $doc_args = ($doc_args | append ['-p' $c])
            }
        }
        ^cargo ...$doc_args
    }
}
