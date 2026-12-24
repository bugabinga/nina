# Read fresh runner evidence only. Never copy subprocess diagnostics into reports:
# a failing assertion may include editor content, a secret or a personal path.
use advisories.nu

const contracts = {
    correctness: ['Repository checks' 'Failed checks' checks]
    fast: ['Development checks' 'Development failures' checks]
    configured: ['Configured editor' 'Configured failures' tests]
    replay: ['Replay checks' 'Replay failures' cases]
    release: ['Release safeguards' 'Release fixture failures' tests]
}
const profile = 'nina::profiles$bugabinga_profile_opt_in_verifies_real_config_without_mutating_it'
const replay_cases = [
    frame_lab_requires_dev_mode_but_headless_replay_does_not
    cli_replay_verifies_canonical_fixture_with_rebatch_and_reports_first_divergence
]
const packages = [test_extractable_layout test_incomplete_manual_cannot_be_packaged]
const publication = [
    test_disabled_or_untrusted_event_cannot_reach_github
    test_candidate_requires_latest_replay_result
    test_linux_only_release_names_missing_platforms_and_binds_checksums
    test_no_package_without_native_evidence
    test_ordinary_pr_cannot_publish_with_label
    test_rejects_bad_live_pr_or_target_evidence
    test_real_candidate_verifier_binds_reviewed_pr_to_squash
    test_local_command_requires_owner_and_successful_protected_build_before_writing
    test_manual_refresh_updates_only_help_and_never_rolls_back_a_newer_release
    test_only_numbered_prereleases_can_create_tags
    test_refuses_another_publishers_draft
    test_artifacts_cannot_come_from_another_run_commit_or_repository
    test_rejects_missing_duplicate_or_tampered_packages_before_any_mutation
    test_retries_after_lost_upload_response_without_exposing_partial_draft
    test_starter_blocks_publication_until_maintainer_removes_the_empty_placeholder
    test_rejects_draft_edited_while_uploading
    test_conflicts_never_retag_replace_assets_or_publish
]

def progress [activity: string, current: int, total: int] {
    if ($env.PI_LOOP_GATE_PROGRESS? | is-not-empty) {
        {activity: $activity current: $current total: $total} | to json -r | save -fr $env.PI_LOOP_GATE_PROGRESS
    }
}

# Drain beyond the cap, preserving the original process exit status even on failure.
def run-task [args: list<string>] {
    let file = (mktemp)
    let code = try {
        ^mise run --force --output prefix ...$args out+err>| tee {
            bytes at 0..2097152 | save -fr $file
        } | save -fr /dev/null
        0
    } catch {|err| $err.exit_code? | default 1 }
    let raw = (open -r $file)
    # Full runner output stays local; reports keep the no-diagnostics rule above.
    let log = ($args | str join '-' | str replace -a -r '[^A-Za-z0-9._]+' '-' | str trim -c '-')
    mv -f $file ($env.NINA_GATE_DEBUG | path join $'($log).log')
    if ($raw | into binary | bytes length) > 2097152 { error make {msg: 'runner output exceeded 2 MiB'} }
    let output = ($raw | lines | ansi strip)
    let bad_tasks = ($output | parse -r '\[test:(?P<name>[a-z-]+)\] ERROR task failed$' | each {|row| $row.name })
    let lines = ($output | str replace -r '^(?:\[[a-z:-]*\] )+' '')
    {code: $code lines: $lines bad_tasks: $bad_tasks}
}

def group [name: string, count: int, complete: bool, failures: list<string>] {
    {name: $name count: $count complete: $complete failures: $failures}
}

def cases [name: string, expected: list<string>, observed: list, summarized: bool] {
    let names = ($observed | each {|row| $row.case })
    let full = ($summarized and ($expected | all {|id| $id in $names }) and (($names | uniq | length) == ($names | length)))
    let failed = ($observed | where status != 'ok' | each {|row| $row.case } | uniq)
    group $name ($names | length) $full $failed | insert cases ($observed | each {|row|
        let label = ($row.case | str replace -r '^(nina::profiles\$|test_)' '' | str replace -a '_' ' ')
        [$name $label $row.status]
    })
}

def nextest [lines: list<string>, gate: string] {
    let configured = $gate == 'configured'
    let events = ($lines | where {|line| $line | str starts-with '{"type":' } | each {|line| $line | from json --strict })
    let tests = ($events | where type == 'test')
    let started = ($tests | where event == 'started' | each {|row| $row.name })
    # The historical correctness gate pins individual test names. Development
    # follows the live suite; only the separately exercised profile may skip.
    let expected = if $gate == 'fast' { [$profile] } else {
        open -r ($env.FILE_PWD | path join checks-nextest.txt) | lines
            | where {|name| not $configured or ($name | str starts-with 'nina::profiles$') }
    }
    let observed = ($tests | where event not-in ['ignored' 'started'] | each {|row| {case: $row.name status: $row.event} })
    let n = ($observed | length)
    let failed = ($observed | where status != 'ok' | length)
    let skipped = (($started | length) - $n)
    let summary = ($lines | parse -r '^\s*Summary \[.+\] (?P<n>\d+) tests? run: (?P<passed>\d+) passed(?:, (?P<failed>\d+) failed)?, (?P<skipped>\d+) skipped$')
    let full = (
        ($summary | length) == 1 and ($summary.0.n | into int) == $n
        and ($summary.0.passed | into int) == ($n - $failed)
        and ($summary.0.failed | default -e '0' | into int) == $failed
        and ($summary.0.skipped | into int) == $skipped
        and ($expected | all {|id| $id in $started })
        and ($started | uniq | length) == ($started | length)
        and ($observed | all {|row| $row.case in $started })
    )
    if $configured {
        # Neither profile may silently disappear or remain ignored.
        cases 'Clean and bugabinga journeys' $expected $observed ($full and $skipped == 0)
    } else {
        cases 'Nextest' ($started | where {|id| $id != $profile }) $observed ($full and $skipped == 1)
    }
}

def libtest [lines: list<string>, suite: string] {
    let rows = ($lines | parse -r '^test (?P<case>[\w:/ .<>-]+?) (?:\(line \d+\) )?\.\.\. (?P<status>ok|FAILED|ignored)$')
    let summaries = ($lines | parse -r '^test result: (?:ok|FAILED)\. (?P<passed>\d+) passed; (?P<failed>\d+) failed; 0 ignored; 0 measured; 0 filtered out; finished in ')
    let full = (
        ($summaries | is-not-empty)
        and ($summaries | get passed | into int | math sum) == ($rows | where status == 'ok' | length)
        and ($summaries | get failed | into int | math sum) == ($rows | where status == 'FAILED' | length)
    )
    if $suite == 'live' {
        cases 'Live edit → offline replay' [live_edit_capture_replays_offline_with_rebatch_and_first_divergence] $rows ($full and ($summaries | length) == 1)
    } else if $suite == 'offline' {
        cases 'split-wide-grid.json' $replay_cases $rows ($full and ($summaries | length) == 1)
    } else if $suite == 'development' {
        cases 'Doctests' ($rows | get case) $rows ($full and ($rows | is-not-empty))
    } else {
        let docs = ($lines | parse -r '^\s*Doc-tests (?P<crate>\w+)$' | each {|row| $row.crate })
        cases 'Doctests' [
            'crates/nina-core/src/config.rs - config::resolve_launch_config_from_parts'
            'crates/nina-core/src/font.rs - font::parse_guifont'
            'crates/nina-core/src/font.rs - font::pick_available_candidate'
        ] $rows ($full and ($docs | length) == ($summaries | length) and ([nina nina_core nina_gpui] | all {|id| $id in $docs }))
    }
}

def repository [lines: list<string>] {
    # These are observed runner milestones, not pass counts inferred from `check`'s exit.
    let markers = {
        Format: 'taplo:format_files:collect_files:'
        Lint: 'taplo:lint_files:collect_files:'
        Rustdoc: 'Generated .+/doc/nina/index.html'
        Brand: '^Brand: deterministic outputs;'
        Scope: '^Only project metadata or prose changed\.'
        Manual: '^Manual: links and examples verified; Pages replaces only help/'
        Preview: '^release preview integration tests passed$'
        Record: '^release-record tests passed$'
        Replay: '^Replay checker tests passed:'
        Workshop: '/mise-tasks/test/workshop.nu$'
        Audit: 'Scanning Cargo.lock|Scanning .+ for vulnerabilities'
        Deny: '^advisories ok, bans ok, licenses ok, sources ok$'
        Machete: '^cargo-machete didn.t find any unused dependencies'
    }
    let milestones = ($markers | transpose name pattern | each {|item|
        let found = ($lines | any {|line| $line =~ $item.pattern })
        group $item.name (if $found { 1 } else { 0 }) $found []
    })
    let warnings = ($lines | where {|line| $line =~ '^\s*warning(?:\[.+?\])?:' and $line !~ 'tests were not run due to test failure' })
    let audit = (advisories $lines)
    let notices = ($audit.accepted | each {|key| group $'Upstream: ($key)' 1 true [] })
    let diagnostics = ($warnings | where {|line| $line !~ '^warning: \d+ allowed warnings found$' }
        | each {|line| $'compiler or tooling warning #($line | hash sha256 | str substring 0..15)' }
        | append $audit.rejected | uniq)
    $milestones | append (nextest $lines correctness) | append (libtest $lines docs) | append $notices
        | append (group 'Unexpected warnings' ($diagnostics | length) $audit.complete $diagnostics)
}

def release [suite: string, expected: list<string>] {
    let result = (run-task [--skip-tools $'./tests/test_($suite).py' -- -v])
    let rows = ($result.lines | parse -r '^(?P<case>test_\w+) \(__main__\.\w+\.\w+\) \.\.\. (?P<status>ok|FAIL|ERROR)$')
    let n = ($rows | length)
    let failed = ($rows | any {|row| $row.status != 'ok' })
    let complete = (($result.lines | any {|line| $line =~ $'^Ran ($n) tests in ' }) and (if $failed { $result.lines | any {|line| $line =~ '^FAILED \(' } } else { 'OK' in $result.lines }))
    {code: $result.code group: (cases $suite $expected $rows $complete)}
}

def collect-results [gate: string] {
    if $gate == 'release' {
        progress 'Checking native package fixtures' 0 2
        let package = (release package $packages)
        progress 'Checking local publisher safeguards' 1 2
        let publish = (release release_publish $publication)
        return {code: ([$package.code $publish.code] | math max) groups: [$package.group $publish.group]}
    }
    let args = match $gate {
        fast => [check]
        correctness => [check --all]
        configured => [test:rust --crate nina --test-file profiles --all --no-doc]
        replay => [replay:ci]
    }
    progress ($args | str join ' ') 0 (if $gate == 'replay' { 2 } else { 1 })
    let result = (run-task $args)
    mut code = $result.code
    let groups = match $gate {
        fast => {
            let failed = if $code == 0 { [] } else { [$'mise run check exited ($code)'] }
            [(nextest $result.lines fast) (libtest $result.lines development) (group 'Development check' 1 true $failed)]
        }
        correctness => {
            let groups = (repository $result.lines)
            let failures = ($result.bad_tasks | where {|task| $task != 'rust' })
            $groups | append (group 'Task failures' ($failures | length) true $failures)
        }
        configured => [(nextest $result.lines configured)]
        replay => {
            let fixture = 'tests/fixtures/split-wide-grid.json'
            let valid = (($result.lines | any {|line| $line == $'Replay fixture: ($fixture)' }) and (open -r $fixture | hash sha256) == '386c162c87034e89d49c8f212ff9cf5782fd7412c8f0c2154ce08df9da132572')
            let divergence = ($result.lines | parse -r 'first divergence at flush (?P<flush>\d+)' | each {|row| $row.flush })
            let first = if ($divergence | is-empty) { [] } else { [$'flush ($divergence.0)'] }
            progress 'Capturing a live edit for offline replay' 1 2
            let live = (run-task [replay:live])
            $code = ([$code $live.code] | math max)
            [(group 'Fixture identity' 1 $valid $first) (libtest $result.lines offline) (libtest $live.lines live)]
        }
    }
    {code: $code groups: $groups}
}

def report [gate: string, result: record] {
    let spec = ($contracts | get $gate)
    let rows = ($result.groups | each {|g| [$g.name $g.count $g.complete ($g.failures | length)] })
    let missing = ($result.groups | where complete == false | get name)
    let errors = ($result.groups | each {|g| $g.failures | each {|id|
        let key = ($'($g.name)/($id)' | hash sha256 | str substring 0..15)
        {id: $'($gate).($key)' severity: error message: $'($g.name): ($id)'}
    }} | flatten)
    let count = ($errors | length)
    let passed = ($result.code == 0 and ($missing | is-empty) and $count == 0)
    let complete = (($missing | is-empty) and ($result.code == 0 or $count > 0) and $count <= 32)
    let summary = if $count > 32 { $'($count) failures exceed report capacity; full inventory required' } else if ($missing | is-not-empty) {
        $'Incomplete evidence: ($missing | str join ", "); runner exit ($result.code)'
    } else if $result.code != 0 and $count == 0 { $'Runner failed with exit ($result.code) before complete evidence' } else {
        $'($spec.0): ($count) failures'
    }
    let approach = match $gate {
        release => 'Local fixture outcomes only. No package is published. Check refusal, partial upload recovery and protection against replacing existing releases.'
        replay => 'Independent expectations: frozen split fixture plus a freshly saved UTF-8 edit. Replay must preserve wide-cell boundaries across rebatching and identify the first deliberately incorrect expectation.'
        configured => 'Verify the loaded init and read-only sandbox independently of personal preferences. Compare completion, split placement and tab visibility with live Nvim state. Check both saved UTF-8 files and the untouched third file.'
        fast => 'Run the ordinary development check. Reconcile Rust test results with runner summaries. Dependency audits and performance campaigns run separately.'
        correctness => 'Upstream rows identify accepted unmaintained crate versions, not ignored vulnerabilities. Unexpected warnings, failed commands and missing checks block verification. The opt-in profile runs in Configured editor.'
    }
    mut tables = [{title: $spec.0 columns: ['Check' 'Observed' 'Complete' 'Failures'] rows: $rows}]
    if $gate not-in [correctness fast] {
        let outcomes = ($result.groups | reduce -f [] {|g, acc| $acc | append ($g.cases? | default []) })
        $tables = ($tables | append {title: 'Case outcomes' columns: [Suite Case Result] rows: $outcomes})
    }
    let data = {
        version: 2 summary: $summary confidence: deterministic approach: $approach
        verdict: (if $passed { 'passed' } else if $complete { 'failed' } else { 'blocked' })
        metrics: (if $complete { [{name: $spec.1 unit: $spec.2 value: $count target: 0 direction: lower}] } else { [] })
        tables: $tables
    }
    if $complete or ($count > 0 and $count <= 32) { $data | insert findings $errors } else { $data }
}

def main [gate: string] {
    $env.NO_COLOR = '1'
    $env.CARGO_TERM_COLOR = 'never'
    $env.MISE_JOBS = '1'
    # Prefix only the outer process; nested release verification consumes JSON stdout.
    hide-env --ignore-errors MISE_TASK_OUTPUT
    $env.NEXTEST_EXPERIMENTAL_LIBTEST_JSON = '1'
    $env.NEXTEST_MESSAGE_FORMAT = 'libtest-json-plus'
    $env.NEXTEST_MESSAGE_FORMAT_VERSION = '0.1'
    let data = try {
        report $gate (collect-results $gate)
    } catch {
        let title = ($contracts | get $gate | first)
        {version: 2 verdict: blocked confidence: deterministic metrics: [] summary: $'($title): malformed, oversized or unavailable runner evidence' tables: [{title: $title columns: ['Check' 'Complete'] rows: [[$gate false]]}]}
    }
    let data = if $data.verdict == 'passed' { $data } else {
        $data | upsert next ([($data.next? | default '') $'Local runner logs: .pi/loop/debug/($gate)/'] | str join ' ' | str trim)
    }
    $data | to json -r | save -fr $env.PI_LOOP_GATE_REPORT
    if $data.verdict != 'passed' { exit 1 }
}
