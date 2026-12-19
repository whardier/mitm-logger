# Plan: Move from Kiro to cc-sdd

## Context
The user plans to leave Kiro. They want a spec-driven development suite with requirements, design and task tracking, and strong agent roles. Existing specs should move over as they are and keep working as an ongoing knowledge base. The glossary and the other steering documents need a new home.

The repo today has:
- 7 specs under `.kiro/specs/mitm-logger-*/` (`requirements.md`, `design.md`, `tasks.md`), plus Kiro-only `.config.kiro` and `tasks.meta.json` files
- Steering files under `.kiro/steering/{project,practices,local,code-formatting}/`. Their front matter tells Kiro when to load each file: `inclusion: always`, or `inclusion: fileMatch` with a `fileMatchPattern`. The glossary is `project/glossary.md` (always loaded).
- Skills under `.kiro/skills/`
- A living-spec convention in `project/spec-execution.md`: foundation keeps growing as later specs land

## Recommendation: cc-sdd (gotalab/cc-sdd), Claude Code subagent or skills mode
- Built to copy Kiro's workflow: requirements in EARS form ("WHEN … THE … SHALL"), then design, then tasks, with steering as project memory. It reads and writes `.kiro/specs/` and `.kiro/steering/` directly. The current specs need no rewrite, which is why I'm confident about the "as is" part.
- Agent roles: separate subagents or skills for steering, requirements, design, tasks, implementation and validation (gap analysis, design review).
- Knowledge base: the specs stay as files in the repo, and the rules in `spec-execution.md` for keeping specs current carry over unchanged.

Not chosen:
- **BMAD**: has the strongest persona roles, but uses a PRD/epic/story format that would mean rewriting every spec.
- **OpenSpec**: has the best living-spec model, but its Requirement/Scenario format would mean rewriting every spec.
- **Spec Kit**: treats each spec as a branch, a change artifact rather than a lasting record.

## Migration steps (when the user is ready)
1. Install: `npx cc-sdd@latest --claude-skills` (or `--claude-agent`). Check the current README first, because the flags changed in v3.
2. Specs: leave `.kiro/specs/*` where they are. Delete `.config.kiro`. Keep `tasks.meta.json` as a record of past property-test runs, or delete it, since nothing will read it anymore.
3. Steering: leave the files in `.kiro/steering/`. cc-sdd does not apply Kiro's `inclusion`/`fileMatch` rules, so recreate that loading:
   - Files marked `inclusion: always` (glossary, overview, formatting, local shell rules): link them from the root `CLAUDE.md`, so they load every session.
   - Files marked `fileMatch`, such as `spec-execution.md` for `.kiro/specs/**`: move them into `.claude/rules/` with a matching path pattern, or reference them from the cc-sdd skills that touch specs.
4. Skills: move `.kiro/skills/*` to `.claude/skills/`. They already use the SKILL.md format.
5. Rewrite the Kiro-specific wording in the steering files: "Guides Kiro", "Kiro's tools", `controlPwshProcess`, and the MANDATORY block at the top of `tasks.md`.

## Verification
- Run cc-sdd's status or validate command on `mitm-logger-wire-http1`, the next spec to execute. Check that it reads the existing requirements, design and tasks without regenerating them.
- In a fresh session, ask what Batch_File means. The answer should come from the glossary without the file being opened by hand.
- Before relying on it, check the cc-sdd README for v3 command names and whether it keeps Kiro's `- [x]` task format.
