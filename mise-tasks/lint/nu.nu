#!/usr/bin/env -S nu --no-config-file
#MISE description="Static-check all or scoped Nushell scripts with `nu --ide-check`"

use ../../scripts/tasks.nu [repo-root normalize-paths classify-paths]

def check-nu-file [file: string] {
    let out = (^nu --no-config-file --ide-check 100 $file | complete)
    let diagnostics = (
        $out.stdout
        | lines
        | where {|line| not ($line | is-empty) }
        | each {|line| try { $line | from json } catch { null } }
        | where {|item| $item != null and ($item.type? == 'diagnostic') }
    )
    if not ($diagnostics | is-empty) {
        let msgs = (
            $diagnostics
            | each {|d| $"  [($d.severity? | default 'Error')] ($d.message? | default 'diagnostic') \(span ($d.span?.start? | default 0)..($d.span?.end? | default 0)\)" }
            | str join "\n"
        )
        error make {msg: $"nu --ide-check failed for ($file):\n($msgs)"}
    }
    if $out.exit_code != 0 {
        error make {msg: $"nu --ide-check exited ($out.exit_code) for ($file): ($out.stderr | str trim)"}
    }
}

def main [
    ...paths: string       # Optional `.nu` files or directories (defaults to mise-tasks/ + scripts/)
] {
    let root = (repo-root $env.FILE_PWD)
    cd $root

    let targets = if ($paths | is-empty) {
        ['mise-tasks' 'scripts']
    } else {
        normalize-paths $root $paths
    }
    let info = (classify-paths $root $targets)
    if ($info.nu | is-empty) {
        print 'lint:nu: no Nushell files in scope.'
        return
    }

    for file in $info.nu {
        check-nu-file $file
    }
}
