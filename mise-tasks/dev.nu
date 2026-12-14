#!/usr/bin/env -S nu --no-config-file
#MISE description="Open Nina Workshop to inspect tasks and follow live output"
#MISE raw=true

use ../scripts/workshop.nu [board pick inspect-task start-task output interrupt]

def main [] {
    if not (is-terminal --stdin) or not (is-terminal --stdout) {
        error make {msg: 'Nina Workshop needs an interactive terminal. Use mise tasks to list tasks.'}
    }
    let root = ($env.FILE_PWD | path dirname)
    cd $root
    $env.config.tui.title_bar = {fg: black bg: light_cyan attr: b}
    loop {
        let size = (term size)
        if $size.columns < 46 or $size.rows < 12 { error make {msg: 'Nina Workshop needs 46 columns × 12 rows.'} }
        let home = (board | tui run)
        if $home.action != 'submit' { break }
        let tasks = (^mise tasks ls --json --no-global | from json | where dir == $root and name != dev | collect)
        let direct = {v: 'verify:ui-driver' c: check b: build} | get -o $home.selected
        let task = if $direct != null {
            $tasks | where name == $direct | first
        } else {
            let choice = (pick $tasks $home.selected | tui run)
            if $choice.action != 'submit' or $choice.selected.name? == null { continue }
            $choice.selected
        }
        let action = (inspect-task $task | tui run)
        if $action.action == 'quit' { break }
        if $action.selected != 'run' { continue }
        loop {
            let job = (start-task $task.name)
            let view = (output $task.name | tui run)
            if $view.live { interrupt $job; return }
            job recv --tag 1 | ignore
            if $view.action == 'quit' { return }
            if $view.selected != 'rerun' { break }
        }
    }
}
