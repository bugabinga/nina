def literal [value: string] {
    let normalized = ($value | split row --regex '\s+' | where {|x| $x != '' } | str join ' ')
    $normalized | str replace --all '&' '&amp;' | str replace --all '<' '&lt;' | str replace --all '>' '&gt;' | str replace --all --regex '([\\`*_{}\[\]()#+.!|~\-])' '\$1'
}

export def public-entry [record: record, repo: string] {
    if $record.kind == 'internal' { return 'Internal: omitted from public release notes.' }
    let number = $record.number
    mut entry = (['- ' (literal $record.title) ' ([#' ($number | into string) '](https://github.com/' $repo '/pull/' ($number | into string) '))'] | str join)
    if $record.migration != '' { $entry = $"($entry)\n  - Migration: (literal $record.migration)" }
    $entry
}
