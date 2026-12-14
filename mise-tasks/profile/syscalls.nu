#!/usr/bin/env -S nu --no-config-file
#MISE description="Summarize I/O syscalls (io_uring_enter, read, write, poll) with strace"

use ../../scripts/tasks.nu [repo-root, require-tool, strip-separator]

def --wrapped main [
    --bin: string = 'nina'  # Binary to trace: `nina`
    --profile: string = 'profiling' # Cargo profile to run (`dev` or `profiling`)
    ...bin_args: string     # Arguments forwarded to the binary
] {
    let root = (repo-root $env.FILE_PWD)
    cd $root
    let bin_args = (strip-separator $bin_args)
    require-tool 'strace'

    let profile_dir = if $profile == 'dev' { 'debug' } else { $profile }
    ^cargo build -p nina-gpui --bin $bin --profile $profile
    let target_bin = ($root | path join 'target' $profile_dir $bin)
    ^strace -f -c -e 'trace=io_uring_setup,io_uring_enter,write,read,poll,epoll_wait' -- $target_bin ...$bin_args
}
