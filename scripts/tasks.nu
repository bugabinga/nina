# Shared helpers for scoped Nina mise tasks.

# Return the absolute repository root from any script inside `mise-tasks/`.
export def repo-root [file_pwd: path] {
    mut cur = ($file_pwd | path expand)
    loop {
        if (($cur | path join 'Cargo.toml') | path exists) and (($cur | path join 'mise.toml') | path exists) {
            return $cur
        }
        let parent = ($cur | path dirname)
        if $parent == $cur {
            error make {msg: $"could not locate repository root from ($file_pwd)"}
        }
        $cur = $parent
    }
}

# Verify an external executable is on PATH before running it.
export def require-tool [name: string, install_hint?: string] {
    if (which $name | is-empty) {
        let hint = if $install_hint != null { $" (($install_hint))" } else { '' }
        error make {msg: $"required tool `($name)` not found on PATH($hint)"}
    }
}

# Resolve caller-supplied paths relative to MISE_ORIGINAL_CWD (falling back to repo root),
# returning paths relative to `root`.
export def normalize-paths [root: path, raw_paths: list<string>] {
    let base = ($env.MISE_ORIGINAL_CWD? | default $root | path expand)
    $raw_paths | each {|p|
        let expanded = if ($p | path type) == 'symlink' {
            $p
        } else if ($p | str starts-with '/') {
            $p | path expand
        } else {
            let from_base = ($base | path join $p | path expand)
            if ($from_base | path exists) {
                $from_base
            } else {
                $root | path join $p | path expand
            }
        }
        if not ($expanded | path exists) {
            error make {msg: $"path does not exist: ($p)"}
        }
        let rel = (try { $expanded | path relative-to $root } catch { $expanded })
        if ($rel | is-empty) { '.' } else { $rel }
    }
}

# Return existing files changed in the Git index (`--staged`) or since `diff_rev`.
export def git-changed-paths [root: path, staged: bool, diff_rev?: string] {
    cd $root
    let out = if $staged {
        ^git diff --cached --name-only --diff-filter=ACMR | complete
    } else if $diff_rev != null {
        ^git diff --name-only --diff-filter=ACMR $diff_rev | complete
    } else {
        return []
    }
    if $out.exit_code != 0 {
        error make {msg: $"git diff failed: ($out.stderr | str trim)"}
    }
    $out.stdout
    | lines
    | where {|l| not ($l | is-empty) }
    | where {|rel| ($root | path join $rel | path exists) }
}

# Expand directories into concrete files (excluding target/, .git/, reference/, .dictator/).
def collect-files-under [root: path, rel: string] {
    let abs = ($root | path join $rel)
    if ($abs | path type) == 'file' {
        return [$rel]
    }
    if ($abs | path type) != 'dir' {
        return []
    }
    cd $root
    let pattern = if $rel == '.' { '**/*' } else { $"($rel)/**/*" }
    glob $pattern --exclude [
        '**/target/**'
        '**/.git/**'
        '**/.dictator/**'
        '**/reference/**'
        '**/assets/brand/generated/**'
    ]
    | where {|p| ($p | path type) == 'file' }
    | each {|p| $p | path relative-to $root }
}

# Map a repo-relative path to its owning workspace crate name if inside `crates/<name>/`.
export def crate-for-path [rel: string] {
    let parts = ($rel | path split)
    if ($parts | length) >= 2 and ($parts | get 0) == 'crates' {
        $parts | get 1
    } else {
        null
    }
}

# Classify a list of repo-relative files/directories by language and affected crates.
export def classify-paths [root: path, rel_paths: list<string>] {
    let files = (
        $rel_paths
        | each {|p| collect-files-under $root $p }
        | flatten
        | uniq
    )
    let rust = ($files | where {|f| $f | str ends-with '.rs' })
    let toml = ($files | where {|f| $f | str ends-with '.toml' })
    let nushell = ($files | where {|f| $f | str ends-with '.nu' })
    let crates = (
        $files
        | each {|f| crate-for-path $f }
        | where {|c| $c != null }
        | uniq
    )
    {
        raw: $rel_paths
        files: $files
        rust: $rust
        toml: $toml
        nu: $nushell
        crates: $crates
    }
}

# Drop a leading `--` separator from forwarded arguments so `mise run <task> -- --flag`
# and MCP `run_task` (which keeps the literal `--`) behave identically.
export def strip-separator [args: list<string>] {
    if ($args | first) == '--' { $args | skip 1 } else { $args }
}
