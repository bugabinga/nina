#!/usr/bin/env -S nu --no-config-file
#MISE description="Profile whole-app heap allocations with dhat or jemalloc"

use ../../scripts/tasks.nu [repo-root, strip-separator]

def --wrapped main [
    --mode: string = 'dhat' # Heap profiler: `dhat` or `jemalloc`
    --bin: string = 'nina'  # Binary to profile: `nina`
    --out-dir: path         # Directory for heap profile files (defaults to /tmp/nina-heap)
    ...bin_args: string     # Arguments forwarded to the binary
] {
    let root = (repo-root $env.FILE_PWD)
    cd $root
    let bin_args = (strip-separator $bin_args)

    let dir = ($out_dir | default '/tmp/nina-heap')
    mkdir $dir
    let target_bin = ($root | path join 'target' 'profiling' $bin)

    match $mode {
        'dhat' => {
            ^cargo build -p nina-gpui --bin $bin --profile profiling --features dhat-heap
            let args = $bin_args
            cd $dir
            ^$target_bin ...$args
            print $"DHAT heap profile written under ($dir)/dhat-heap.json"
        }
        'jemalloc' => {
            ^cargo build -p nina-gpui --bin $bin --profile profiling --features jemalloc-prof
            let prefix = ($dir | path join $"jeprof-($bin)")
            let conf = $"prof:true,prof_final:true,lg_prof_sample:19,prof_prefix:($prefix)"
            let args = $bin_args
            with-env {MALLOC_CONF: $conf} {
                ^$target_bin ...$args
            }
            print $"jemalloc heap profiles written with prefix ($prefix).*.heap"
        }
        _ => {
            error make {msg: $"invalid --mode `($mode)`: expected `dhat` or `jemalloc`"}
        }
    }
}
