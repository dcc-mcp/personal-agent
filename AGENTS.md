# Personal Agent contributor guide

- CueMesh owns orchestration, event history, durable state, permissions,
  memory and execution. Product policy and projections must not duplicate
  those systems or mint grants, task IDs or receipts.
- Keep policy and surface-neutral contracts independent. Default optional
  features off. Validate external input at its boundary and use typed internal
  data. Do not introduce speculative abstractions or a second scheduler,
  task store, daemon, or executable.
- Treat account/model/host operations as explicit integration work. Never
  claim live CueMesh 0.19.0 compatibility or release readiness without exact
  acceptance evidence from the released upstream authority.
- Use the pinned toolchain and lowercase justfile as the single task
  runner. Keep build artifacts and local configuration out of tracked files.
- Run `vx just check` and the organization repository contract before review.
  Preserve focused feature tests and fail-closed behavior.
- Do not publish packages or releases until the integration, review, CI,
  artifact integrity and release acceptance gates are implemented and
  approved. Candidate source artifacts must stay marked unpublished.
- Source, public documentation, and commit messages use English. Keep
  machine-local paths and private data out of the repository.
