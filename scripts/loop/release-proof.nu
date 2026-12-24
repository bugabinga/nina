const packages = {linux: nina-linux-x86_64.zip macos: nina-macos-aarch64.zip windows: nina-windows-x86_64.zip}

# Reject metadata-only CI, cancelled jobs and checks from a different revision.
export def native-proof [r: record] {
    let run = ($r.run | split row '/' | last)
    let jobs = (^gh api $"repos/bugabinga/nina/actions/runs/($run)/jobs?per_page=100" | from json | get jobs)
    let os = ({linux: Linux, macos: macOS, windows: Windows} | get $r.platform)
    let legacy = $run == '51482123026' and $r.revision == '548d46e2fd4097373c3f08b42b2abb8ab7ed7c73'
    let package_job = if $legacy { $"build / Package / ($os)" } else { $"build / Native / ($os)" }
    let passed = ($jobs | where head_sha == $r.revision and conclusion == 'success')
    let matching = ($passed | where {|j|
        ($j.name in [$package_job $"Native / ($os)"] and
            ($j.steps | any {|s| $s.name == 'Build, extract and verify the native package' and $s.conclusion == 'success' }))
    })
    if ($matching | length) != 1 { return false }
    if $legacy and $os == 'Windows' and ($passed | where name == 'build / Session / Windows' | is-empty) { return false }
    let files = (^gh api $"repos/bugabinga/nina/actions/runs/($run)/artifacts?per_page=100" | from json | get artifacts)
    let name = ($packages | get $r.platform)
    let artifacts = ($files | where name == $name)
    ($artifacts | length) == 1 and $artifacts.0.workflow_run.head_sha == $r.revision and $artifacts.0.digest == $'sha256:($r.build)'
}

def asset [row: record] {
    # Preserve the final newline: the digest covers exact published bytes.
    let result = (^gh api -H 'Accept: application/octet-stream' $'repos/bugabinga/nina/releases/assets/($row.id)' | complete)
    if $result.exit_code != 0 or $'sha256:($result.stdout | hash sha256)' != $row.digest { error make {msg: 'Changed release asset'} }
    $result.stdout
}

export def hosted-proof [r: record native: record] {
    let releases = (^gh api --paginate --slurp 'repos/bugabinga/nina/releases?per_page=100' | from json | flatten
        | where {|it| $it.prerelease and not $it.draft and $it.tag_name =~ '^v0\.0\.0-rc[1-9][0-9]*$' }
        | sort-by --natural tag_name)
    if ($releases | is-empty) { return false }
    let release = ($releases | last)
    let tag = $release.tag_name
    if $tag != $r.tag { return false }
    let commit = (^gh api $"repos/bugabinga/nina/commits/($tag)" --jq '.sha' | str trim)
    if $commit != $r.revision { return false }
    let assets = ($release.assets | get name)
    if 'linux' not-in $native { return false }
    let zips = ($native | columns | each {|os| $packages | get $os })
    if ($assets | sort) != ($zips | append [provenance.json SHA256SUMS] | sort) { return false }
    let provenance = ($release.assets | where name == 'provenance.json' | first)
    if $provenance.digest != $'sha256:($r.build)' { return false }
    let proof = (asset $provenance | from json)
    if $proof.source_commit != $commit or $proof.build.revision != $commit { return false }
    let sums = (asset ($release.assets | where name == 'SHA256SUMS' | first) | lines)
    if ($sums | length) != ($zips | length) or ($proof.packages | columns | sort) != ($zips | sort) { return false }
    for os in ($native | columns) {
        let name = ($packages | get $os)
        let tested = ($native | get $os)
        let digest = $'sha256:($tested.build)'
        if $tested.run != $proof.build.run_url or ($proof.packages | get $name).digest != $digest { return false }
        let shipped = ($release.assets | where name == $name | first)
        if $shipped.digest != $digest or $'($tested.build)  ($name)' not-in $sums { return false }
    }
    if $r.spec == 'WNSVOUWH' {
        let files = ($r.bundled | transpose name digest)
        if 'index.html' not-in ($files | get name) or 'reference.html' not-in ($files | get name) or not ($files | any {|f| $f.name =~ '\.(svg|png|webp)$' }) { return false }
        for file in $files {
            if $file.name !~ '^[A-Za-z0-9_/-]+\.[A-Za-z0-9]+$' { return false }
            let hash = (^curl --fail --silent --max-time 20 --max-filesize 16777216 $"https://bugabinga.github.io/nina/help/($file.name)" | hash sha256)
            if $hash != $file.digest { return false }
        }
    }
    true
}
