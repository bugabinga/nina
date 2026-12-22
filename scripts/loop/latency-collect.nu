#!/usr/bin/env -S nu --no-config-file
# Publish the manifest only after every native population is complete.
def main [dir: path nonce: string] {
    let collector = ($env.FILE_PWD | path join latency collect.py)
    ^python3 -IB $collector $dir $nonce
}
