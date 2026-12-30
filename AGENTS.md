# Personal Agent contributor guide

- CueMesh owns orchestration, event history, durable state, permissions,
  memory and execution. Product policy and projections must not duplicate
  those systems or mint grants, task IDs or receipts.
- Keep policy and surface-neutral contracts independent. Default optional
  features off. Validate external input once at its future boundary and use
  typed internal data. Do not introduce speculative abstractions.
- Treat account/model/host operations as explicit integration work. Never
  claim an unsupported route or readiness without exact acceptance evidence.
- Use the pinned toolchain and lowercase justfile as the single task
  runner. Keep build artifacts and local configuration out of tracked files.
- Run vx just check and the organization repository contract before review.
  Preserve focused feature tests and fail-closed behavior.
- Do not publish packages or releases until the integration and release
  acceptance gates are implemented and approved.
- Source, public documentation, and commit messages use English. Keep
  machine-local paths and private data out of the repository.
