#!/usr/bin/env -S nu --no-config-file
#MISE description="Install or refresh release labels on GitHub"

^gh label create 'release:breaking' --color 'FF748B' --description 'Incompatible change; include migration steps' --force
^gh label create 'release:feature' --color '65C8FF' --description 'New user-visible capability' --force
^gh label create 'release:fix' --color '67DEAD' --description 'User-visible correction' --force
^gh label create 'release:internal' --color 'ABB6C8' --description 'Traceable maintenance; omit from public notes' --force
^gh label create 'automation:release' --color 'C59AFF' --description 'Managed release candidate; not publication authority' --force
