# Claude Code project notes

Read [`AGENTS.md`](AGENTS.md) first. The skills shared with every repository of the project,
`write-documentation` and `write-a-gate`, are in [`.agents/skills/`](.agents/skills/README.md);
this repository's own live under `.claude/skills/` once populated. The committed
`.pre-commit-config.yaml` has no hooks (`repos: []`): run the gate, `./scripts/gates.sh`, by
hand. `scripts/style-guard.sh` is a local, gitignored style check that a
machine-wide git hook runs on commit where it is installed; a fresh clone does not have it, and
CI does not need it.
