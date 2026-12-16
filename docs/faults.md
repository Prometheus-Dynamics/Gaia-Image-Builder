# Fault notes

Faults seen in real runs whose exact failure no test reproduces: what was
seen, what is known of the cause, what was fixed, and what stays open.

## `gaia.source.git-objects`: a vanished `maintenance.lock` (2026-11-29)

- **Seen:** the PV 2027 recipe lock, Gaia at 64daaca8 (binary sha256
  `cd42f1dd…95cc`), at `photonvision.lemnos.objects`:
  `gaia.source.git-objects: store: stat …/repo/objects/maintenance.lock: No
  such file or directory (os error 2)`.
- **Cause, by trace:** after `git fetch`, git runs `git maintenance run
  --auto --quiet --detach` (seen with `GIT_TRACE`, git 2.56). The detached
  process outlives the fetch and takes `objects/maintenance.lock` in the
  repository the node then stores. The store's walk listed the lock, and
  the lock was gone by its `stat`.
- **Fixed in 1e77a080:** every git the source nodes run has automatic
  maintenance and gc off (`maintenance.auto=false`,
  `maintenance.autoDetach=false`, `gc.auto=0`, `gc.autoDetach=false`, as
  `-c`). No git outlives a step. The test
  `git_objects::the_nodes_git_runs_no_maintenance_in_the_repository_it_stores`
  forces maintenance through git's environment and fails on 64daaca8
  (commit-graphs written into the stored repository). It passes after the
  fix.
- **Unreproduced:** the exact `stat` race. On 64daaca8's node, 30 runs of
  `git_objects::the_repository_holds_the_locked_commit_its_history_and_one_ref`
  with default git all passed on the small fixture. The race needs the
  detached process's lock to appear and vanish during the walk, and no test
  makes that happen. If the error is seen again on 1e77a080 or later, the
  cause above is not the whole story.
