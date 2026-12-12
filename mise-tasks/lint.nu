#!/usr/bin/env -S nu --no-config-file
#MISE description="Run all or scoped linters (clippy, dictator, taplo, rustdoc)"

use ../scripts/tasks.nu [repo-root require-tool normalize-paths git-changed-paths classify-paths]

def main [
    --fix (-f)             # Apply auto-fixes where supported
    --staged               # Scope to files staged in Git
    --diff: string         # Scope to files changed since Git revision
    --crate: string        # Scope Clippy and rustdoc to a single crate
    ...paths: string       # Optional files or directories to lint
] {
    let root = (repo-root $env.FILE_PWD)
    cd $root

    require-tool 'dictator'
    require-tool 'taplo'

    let has_path_scope = (not ($paths | is-empty)) or $staged or ($diff != null)
    if (not $has_path_scope) and ($crate == null) {
        # Full workspace lint
        mut clippy_args = ['clippy' '--workspace' '--all-targets']
        if $fix {
            $clippy_args = ($clippy_args | append ['--fix' '--allow-dirty' '--allow-staged'])
        }
        $clippy_args = ($clippy_args | append ['--' '-D' 'warnings'])
        ^cargo ...$clippy_args

        if $fix {
            ^dictator lint --fix .
            ^taplo fmt
        } else {
            ^dictator lint .
            ^taplo fmt --check
        }
        ^taplo lint
        ^nu --no-config-file ($env.FILE_PWD | path join 'lint' 'nu.nu')
        with-env {RUSTDOCFLAGS: '-D warnings'} {
            ^cargo doc --workspace --no-deps
        }
        return
    }

    if $crate != null and (not $has_path_scope) {
        let crate_dir = ($root | path join 'crates' $crate)
        if not ($crate_dir | path exists) {
            error make {msg: $"unknown workspace crate `($crate)`"}
        }
        let rel_dir = ($crate_dir | path relative-to $root)
        mut clippy_args = ['clippy' '-p' $crate '--all-targets']
        if $fix {
            $clippy_args = ($clippy_args | append ['--fix' '--allow-dirty' '--allow-staged'])
        }
        $clippy_args = ($clippy_args | append ['--' '-D' 'warnings'])
        ^cargo ...$clippy_args

        if $fix {
            ^dictator lint --fix $rel_dir
            ^taplo fmt ($rel_dir | path join 'Cargo.toml')
        } else {
            ^dictator lint $rel_dir
            ^taplo fmt --check ($rel_dir | path join 'Cargo.toml')
        }
        ^taplo lint ($rel_dir | path join 'Cargo.toml')
        with-env {RUSTDOCFLAGS: '-D warnings'} {
            ^cargo doc -p $crate --no-deps
        }
        return
    }

    let targets = if not ($paths | is-empty) {
        normalize-paths $root $paths
    } else {
        git-changed-paths $root $staged $diff
    }

    if ($targets | is-empty) {
        print 'lint: no matching files in scope.'
        return
    }

    let info = (classify-paths $root $targets)

    # 1. Dictator structural lints scoped strictly to target paths / git hunk
    mut dict_args = ['lint']
    if $fix {
        $dict_args = ($dict_args | append '--fix')
    }
    if $staged and ($paths | is-empty) {
        $dict_args = ($dict_args | append '--staged')
    } else if ($diff != null) and ($paths | is-empty) {
        $dict_args = ($dict_args | append ['--diff' $diff])
    } else {
        $dict_args = ($dict_args | append $targets)
    }
    ^dictator ...$dict_args

    # 2. Taplo only when TOML files are in scope
    if not ($info.toml | is-empty) {
        if $fix {
            ^taplo fmt ...$info.toml
        } else {
            ^taplo fmt --check ...$info.toml
        }
        ^taplo lint ...$info.toml
    }

    # 2b. Nushell static check only when `.nu` files are in scope
    if not ($info.nu | is-empty) {
        ^nu --no-config-file ($env.FILE_PWD | path join 'lint' 'nu.nu') ...$info.nu
    }

    # 3. Clippy only on affected crates (or workspace if root Cargo.toml changed)
    let root_cargo_touched = ('Cargo.toml' in $info.toml)
    let crates_to_check = if $crate != null {
        [$crate]
    } else if $root_cargo_touched {
        []
    } else {
        $info.crates
    }

    if $root_cargo_touched {
        mut clippy_args = ['clippy' '--workspace' '--all-targets']
        if $fix {
            $clippy_args = ($clippy_args | append ['--fix' '--allow-dirty' '--allow-staged'])
        }
        $clippy_args = ($clippy_args | append ['--' '-D' 'warnings'])
        ^cargo ...$clippy_args
    } else if not ($crates_to_check | is-empty) {
        mut clippy_args = ['clippy']
        for c in $crates_to_check {
            $clippy_args = ($clippy_args | append ['-p' $c])
        }
        $clippy_args = ($clippy_args | append '--all-targets')
        if $fix {
            $clippy_args = ($clippy_args | append ['--fix' '--allow-dirty' '--allow-staged'])
        }
        $clippy_args = ($clippy_args | append ['--' '-D' 'warnings'])
        ^cargo ...$clippy_args
    }
}
