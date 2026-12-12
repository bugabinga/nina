#!/usr/bin/env -S nu --no-config-file
#MISE description="Build and run nina or nina-gpui with Tracy frame/GPU/tracing profiling"

use ../../scripts/tasks.nu [repo-root, require-tool, strip-separator]

def --wrapped main [
    --bin: string = 'nina-gpui' # Binary to profile: `nina` or `nina-gpui`
    --capture: path             # Optional path to record headless via `tracy-capture`
    ...bin_args: string         # Arguments forwarded to the binary
] {
    let root = (repo-root $env.FILE_PWD)
    cd $root
    let bin_args = (strip-separator $bin_args)

    ^cargo build -p $bin --profile profiling --features profiling-tracy
    let target_bin = ($root | path join 'target' 'profiling' $bin)

    if $capture != null {
        require-tool 'tracy-capture'
        print $"Start `tracy-capture -f -o ($capture)` in another terminal before/during the run, or connect Tracy GUI."
    }
    ^$target_bin ...$bin_args
}
