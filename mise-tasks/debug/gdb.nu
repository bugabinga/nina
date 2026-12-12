#!/usr/bin/env -S nu --no-config-file
#MISE description="Launch rust-gdb on nina or nina-gpui with symbols"

use ../../scripts/tasks.nu [repo-root, require-tool, strip-separator]

def --wrapped main [
    --bin: string = 'nina'  # Binary to debug: `nina` or `nina-gpui`
    --profile: string = 'dev' # Cargo profile (`dev` or `profiling`)
    ...bin_args: string     # Arguments forwarded to the binary under gdb
] {
    let root = (repo-root $env.FILE_PWD)
    cd $root
    let bin_args = (strip-separator $bin_args)
    require-tool 'rust-gdb'

    let profile_dir = if $profile == 'dev' { 'debug' } else { $profile }
    ^cargo build -p $bin --profile $profile
    let target_bin = ($root | path join 'target' $profile_dir $bin)
    ^rust-gdb --args $target_bin ...$bin_args
}
