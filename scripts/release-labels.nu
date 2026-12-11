^gh label create 'release:breaking' --color B60205 --description 'Incompatible change; include migration steps' --force
^gh label create 'release:feature' --color 1D76DB --description 'New user-visible capability' --force
^gh label create 'release:fix' --color 0E8A16 --description 'User-visible correction' --force
^gh label create 'release:internal' --color 666666 --description 'Traceable maintenance; omit from public notes' --force
^gh label create 'automation:release' --color 5319E7 --description 'Managed release candidate; not publication authority' --force
