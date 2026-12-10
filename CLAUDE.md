# Claude Code project notes

Read [`AGENTS.md`](AGENTS.md) first. Project skills live under `.claude/skills/` once
populated. The committed `.pre-commit-config.yaml` has no hooks (`repos: []`): run the gates in
`AGENTS.md` manually. `scripts/style-guard.sh` is a local, gitignored style check that a
machine-wide git hook runs on commit where it is installed; a fresh clone does not have it, and
CI does not need it.
