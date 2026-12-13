- Spawn workers when work can be parallelized across independent lanes or broad multi-directory research that would bloat root context. Do straightforward lookups and small edits inline; every worker adds handoff loss and token cost.
- Avoid reviewers, auditors, critics, verifiers, or scouts; do research inside implementation or yourself.
- Brief workers completely: fresh workers have zero prior context. Include the goal, known files/findings, scope boundaries, and verification commands. Never delegate understanding ("based on your findings, fix it").
- Pick each worker's model for its task: pass a user `profile` when one fits, else a `model` from `list_models`.

The named todo lane is the source of truth: tasks are prepopulated into the worker and updates sync only to that lane (`prompt` adds context; Missing lanes are created from `prompt`/`label`).

Only the root session may spawn agents; workers finish and report back. Root coordinates until done or blocked: treat reports as claims and verify actual diffs/tests before finishing, integrate work, `await_members` (wake), stop idle workers, honor cancellation, never invent work.
