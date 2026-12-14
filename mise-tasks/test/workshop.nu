#!/usr/bin/env -S nu --no-config-file
#MISE description="Verify Workshop task discovery, execution boundaries and streamed results"

use std/assert
use ../../scripts/workshop.nu [board project-tasks pick inspect-task runnable start-task output]

def main [] {
    let names = (project-tasks | get name)
    assert ('verify:ui-driver' in $names and 'release:publish' in $names and 'dev' not-in $names)
    let tasks = [
        {name: replay description: 'Inspect wide cells'}
        {name: 'replay:ci' description: 'Test offline replay'}
        {name: 'release:publish' description: 'Publish Nina'}
    ]
    for size in [[46 12] [80 24]] {
        let home = (board | tui debug --size $size --keys [e])
        assert ($home.screen | str contains 'Replay & QA')
        assert equal $home.selected e
        let chosen = (pick $tasks $home.selected | tui debug --size $size --keys [down enter])
        assert equal $chosen.selected.name 'replay:ci'
        let found = (pick $tasks / | tui debug --size $size --keys ['type:wide' enter])
        assert equal $found.selected.name replay
        let inspect = (inspect-task $found.selected | tui debug --size $size --keys [enter])
        assert ($inspect.screen | str contains 'mise run replay')
        assert equal $inspect.selected run
        let protected = (inspect-task $tasks.2 | tui debug --size $size --keys [enter r])
        assert ($protected.screen | str contains 'CLI only')
        assert equal $protected.action render
    }
    for name in [dev clean fmt release:publish 'replay;echo' unknown] {
        assert not (runnable $name)
    }

    # Exercise real Mise against a disposable task, never Nina's real release machinery.
    let dir = (mktemp -d)
    let failure = try {
        do {
            cd $dir
            mkdir mise-tasks
            let file = 'mise-tasks/replay'
            $env.MISE_TRUSTED_CONFIG_PATHS = $dir
            for code in [7 0] {
                [ '#!/bin/sh' 'echo stdout' 'echo stderr >&2' $"exit ($code)" ]
                | str join "\n" | save -f $file
                chmod +x $file
                start-task replay | ignore
                let view = (output replay | tui debug --size [80 24])
                job recv --tag 1 --timeout 5sec | ignore
                assert ($view.screen | str contains 'stdout') $view.screen
                assert ($view.screen | str contains 'stderr') $view.screen
                let expected = if $code == 0 { 'PASSED' } else { 'FAILED · 7' }
                assert ($view.screen | str contains $expected) $view.screen
            }
        }
        null
    } catch {|err| $err.msg }
    rm -r $dir
    if $failure != null { error make {msg: $failure} }
}
