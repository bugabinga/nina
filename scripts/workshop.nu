# Only reviewed, noninteractive tasks may run or repeat from Workshop.
# Other tasks remain discoverable, including tasks added after this list.
const RUNNABLE = [
    build check bench doc replay replay:ci verify:ui-driver qa:ui
    lint lint:nu lint:toml lint:clippy lint:dictator lint:doc
    deps deps:audit deps:deny deps:machete
    test test:brand test:manual test:preview test:record test:replay test:rust test:workshop
]

export def runnable [name: string] { $name in $RUNNABLE }

export def project-tasks [] {
    ^mise tasks ls --json --local | from json | where dir == $env.PWD and name != dev | collect
}

export def board [] {
    let k = (ansi cyan_bold)
    let n = (ansi reset)
    let board = (tui label --titlebar '  NINA WORKSHOP'
        | tui label ''
        | tui label '  VERIFY                EXPLORE'
        | tui label $"  ($k)v($n)  UI driver          ($k)b($n)  Build"
        | tui label $"  ($k)c($n)  Check              ($k)d($n)  Docs"
        | tui label $"  ($k)t($n)  Tests              ($k)p($n)  Performance"
        | tui label $"  ($k)l($n)  Lint & deps        ($k)s($n)  Release"
        | tui label $"  ($k)e($n)  Replay & QA        ($k)a($n)  All tasks"
        | tui label ''
        | tui label $"  ($k)/($n)  Find by name or purpose"
        | tui label '  Pick a key to inspect          q  Quit'
        | tui bind enter {|| null })
    [v c t l e b d p s a /] | reduce --fold $board {|key, ui|
        $ui | tui bind $key {|| {action: submit selected: $key} }
    }
}

export def pick [tasks key] {
    let pattern = match $key {
        t => '^test(:|$)'
        l => '^(lint|deps)(:|$)'
        e => '^(replay|qa)(:|$)'
        d => '^(doc$|manual$|brand:)'
        p => '^(bench$|profile:)'
        s => '^(package$|release:)'
        _ => '.'
    }
    let list = ($tasks | where name =~ $pattern | collect | tui label --titlebar '  NINA WORKSHOP     Enter inspect')
    let ui = if $key == '/' {
        $list | tui search --focus --columns [name description] --title 'Name or purpose'
    } else { $list }
    $ui | tui select --display name --title 'Tasks'
        | tui label {|row| if $row.name? == null { '  No matches' } else { $"  mise run ($row.name)" } }
        | tui label '  Esc back'
}

export def inspect-task [task] {
    let last = $task.history?
    let history = if $last == null { 'No recorded runs' } else { $"Last: ($last.last_status) · ($last.last_ms) ms" }
    let page = (tui label --titlebar '  NINA WORKSHOP'
        | tui label $"  (ansi cyan_bold)mise run ($task.name)(ansi reset)"
        | tui label $"  ($history)"
        | tui log --title Task --data [$task.description]
        | tui bind esc {|| {action: submit selected: back} })
    if (runnable $task.name) {
        $page | tui label '  Enter run     Esc board     q quit'
            | tui bind enter {|| {action: submit selected: run} }
    } else {
        $page | tui label '  CLI only      Esc board     q quit'
            | tui bind enter {|| null }
    }
}

# Keep the completion message separate from task output, including empty output.
export def start-task [name: string] {
    if not (runnable $name) { error make {msg: 'CLI only'} }
    job spawn {
        let start = (date now)
        let result = try {
            ^mise run --raw $name out+err>| lines
            | each {|line| {out: $line next: true} | job send 0 --tag 0 }
            | ignore
            $"(ansi green_bold)PASSED"
        } catch {|err|
            $"(ansi yellow_bold)FAILED · ($err.exit_code? | default $err.msg)"
        }
        let ms = (((date now) - $start) / 1ms | math round)
        {out: $"($result) · ($ms) ms(ansi reset)"} | job send 0 --tag 0
        true | job send 0 --tag 1
    }
}

# Ctrl+C bypasses TUI bindings. With --raw, Mise and its task share the
# Nu job's process group. Never signal a group shared with the caller.
export def interrupt [job_id: int] {
    for pid in (job list | where id == $job_id | get pids | flatten) {
        try {
            if $nu.os-info.name == windows {
                ^taskkill /T /F /PID $pid | ignore
            } else if (^ps -o pgid= -p $pid | str trim) == ($pid | into string) {
                ^kill -TERM -- $"-($pid)"
            } else {
                kill --quiet $pid
            }
        }
    }
    try {
        job recv --tag 1 --timeout 3sec | ignore
    } catch {
        try { job kill $job_id }
        print -e 'Mise did not confirm exit. Check for remaining tasks.'
    }
}

export def output [name: string] {
    # A blocking recv also locks the mailbox for the completion waiter.
    generate {|_| try { job recv --tag 0 --timeout 250ms } catch { {next: true} } } true
    | tui label --titlebar $"  mise run ($name)"
    | tui log --focus --title Output --max-lines 5000
    | tui label '  Ctrl+C stop & quit   r rerun   Esc board'
    | tui bind enter {|| null }
    | tui bind r {|s| if not $s.live { {action: submit selected: rerun} } }
    | tui bind esc {|s| if not $s.live { {action: submit selected: back} } }
    | tui bind q {|s| if not $s.live { {action: quit} } }
}
