# telepatch

**telepatch**: configuration management that traces imperative Rust roles into a per-host graph and streams it into persistent shells over SSH.

- `docs/execution-model.html`: the design note. Read it before changing
  anything; it is the contract for the engine, the primitives and the
  shell transport.
- `docs/user-experience.html`: the end state a person and an agent see.
  It is not a build queue.
- `crates/`: `telepatch` (engine: trace, resolver, optimizer, executor,
  shell pool, transports, primitives), `telepatch-macros` (`sh!`,
  `#[role]`), `telepatch-openbao`, `tp` (CLI and the conversion tool).
- `.claude/skills/ansible-port/`: the `ansible-port` skill.
- This repo holds the engine and `tp`. It holds no real playbook and no
  inventory with real addresses. A committed example uses placeholders.
  Test playbooks live under the crates' tests.
- Everyday tooling: `cargo test --workspace`; `just` recipes as they
  appear.

## Roles

The default role of a session is **XO**: a request in chat becomes a
`ROADMAP.md` step, not an edit. XO drafts a spawn prompt, shows it, and
spawns **ARCHITECT** (plans into `ROADMAP.md`) at once, or waits for
approval and then spawns **FOREMAN** (builds from it); either runs with
a clean context, and XO reviews the report. When the user asks to run
a request unattended (`/orch run`), the roadmap is accepted in advance
and XO chains the two without stopping. Answer directly only when no
code change is needed and the context is in hand, or when the user
says to just do it. A small change the user asked for (one layer,
under about 50 lines, no contract, secret, deploy setting or roadmap
work touched) XO makes itself, in the session, after a one-line notice:
the small-change lane in the orch plugin's `docs/ROLES.md`.

## Hard rules

1. **FOREMAN builds only from `ROADMAP.md`.** No scope from chat.
   The roadmap holds planned work only: ARCHITECT writes it, FOREMAN
   strikes finished steps, XO removes finished tranches.
2. **`docs/LOG.md` is append-only and local.** It is gitignored, like
   `ROADMAP.md` and `docs/reports/`: a record kept on the workstation,
   never committed.
3. **The gate stays green** for packages you touch before a commit.
   Default gate: `just test` (`.orch.json`).
4. **Every built step leaves a report** in `docs/reports/`, with its
   assumptions: context, question, decision, alternatives, confidence.
5. **Notes go in reports.** Reasons, findings, the user's words and
   loose ends go in `docs/reports/` (step, finding or XO report), not
   the roadmap or the LOG. Every role reads the reports before it
   works.
6. **Secrets** never go in the repo, the roadmap, the reports or the
   log.
7. **Project rules.**
   - The gate is `just test`: `cargo test --workspace` with `.env`
     loaded, so the private-word check in
     `crates/tp/tests/public_tree.rs` runs.
   - `just lint` is green before every commit.
   - `just check-sandbox` when a change touches a path the engine
     writes on a host.
   - `just harness-selftest` when `scripts/harness/` changes.
   - `just skill-check` when the `ansible-port` skill or
     `tp check-understanding` changes.
   - `just test-live [name]` starts cases of the `live` runner
     (`crates/telepatch-live`) on the daemon of the Docker provider at
     `tests/docker-provider`, and `just os-fixtures` is one such start.
     Neither is a gate.
   - A new primitive gets its row and its decided-API entry in
     `docs/execution-model.html` first. `crates/telepatch/tests/note.rs`
     checks the note.
   - Local tests go through `telepatch::testing::sandbox()`.
     `.cargo/config.toml` makes every test process refuse a real path.
   - A test that writes a program it will run writes it with
     `telepatch::testing::write_exe`, never from the test process. A file
     that is open for writing anywhere cannot be run.
   - `docs/LOG.md`, `ROADMAP.md`, and `docs/reports/` stay on this
     workstation and are never committed.
   - A secret value does not go in the repo, the roadmap, a report, or
     the log.
   - Rules about other repositories, machines, or the lab do not go in
     this repo.

## Where to look

| Need | Where |
|---|---|
| The queue | `ROADMAP.md` (local, gitignored; `/orch init` makes one) |
| What shipped | `docs/LOG.md` (local, gitignored, append-only) |
| What was done, learned and decided | `docs/reports/` (local, gitignored): step reports (recap plus assumptions), finding reports, XO reports |
| Roles and process | the orch plugin (`/orch`), or `.grok/agents/` for Grok |
| Agent definitions | `architect`, `foreman`, `implementer`, `recon` (plugin); `.grok/agents/` (Grok) |
