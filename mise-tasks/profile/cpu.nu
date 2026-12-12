#!/usr/bin/env -S nu --no-config-file
#MISE description="Record a release CPU profile of nina or nina-gpui with perf"

use ../../scripts/tasks.nu [repo-root, require-tool, strip-separator]

def --wrapped main [
    --bin: string = 'nina' # Binary to profile: `nina` or `nina-gpui`
    --output (-o): path    # Output perf.data path (defaults to /tmp/nina-perf-<bin>.data)
    ...bin_args: string    # Arguments forwarded to the profiled binary
] {
    let root = (repo-root $env.FILE_PWD)
    cd $root
    let bin_args = (strip-separator $bin_args)
    require-tool 'perf'

    let out_path = ($output | default $"/tmp/nina-perf-($bin).data")
    ^cargo build -p $bin --profile profiling
    let target_bin = ($root | path join 'target' 'profiling' $bin)
    ^perf record -g --call-graph dwarf -o $out_path -- $target_bin ...$bin_args
    print $"Recorded CPU profile: ($out_path)"
    print $"Inspect with: perf report -i ($out_path)"
}
