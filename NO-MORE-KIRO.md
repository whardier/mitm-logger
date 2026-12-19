# NO-MORE-KIRO: Options for leaving Kiro

> For review and later execution. Nothing has been migrated.

## Context
The user plans to leave Kiro. The replacement must:
1. be actively maintained, widely adopted, with open issues that show community involvement
2. give agents strong roles
3. take the existing specs with as little change as possible
4. work as an ongoing knowledge base, with homes for the glossary and the steering

What exists today:
- 7 specs under `.kiro/specs/mitm-logger-*/`. Foundation is complete. wire-http1 has a design and tasks. relay, spool, http-capture, http2 and ws-sse have requirements only.
- Requirements are written in EARS form: numbered criteria such as "IF …, THEN THE MITM_Logger SHALL …".
- Specs cross-reference each other, as in "Requirement 2 criterion 4 of the spool spec". The design maps each criterion to tests and correctness properties.
- Steering in `.kiro/steering/`, with `inclusion: always` or `fileMatch` front matter. The glossary (`project/glossary.md`) holds every Capitalized_Term for all specs.
- `project/spec-execution.md` sets the order specs are executed in, and the rule that foundation grows when a later spec adds a setting, a dependency or a convention.

## Maintenance check (gh api, 2026-12-19)
| Repo | Stars | Last commit | Issues/PRs updated, last 30 days | Latest release | Verdict |
|---|---|---|---|---|---|
| github/spec-kit | 156k | 2026-12-17 | 581 | v1.5.1, 12-15 | active |
| Fission-AI/OpenSpec | 77k | 2026-12-19 | 207 | v2.4.1, 12-12 | active |
| bmad-code-org/BMAD-METHOD | 57k | 2026-12-13 | 374 | v7.2.1, 12-07 | active |
| gotalab/cc-sdd | 3.8k | 2026-09-23 | 3 | v3.1.0, 09-23 | **ruled out (stale)** |

None of the three active tools imports Kiro specs. Spec Kit's own Kiro-migration request, issue #1242, was closed as stale with nothing built. Every option below means converting the specs, which can be done by Claude in one pass.

## Options at a glance
| | **A. OpenSpec** | **B. Spec Kit** | **C. BMAD Method** |
|---|---|---|---|
| Living knowledge base | **Strong.** `openspec/specs/` is the source of truth, and changes merge in on archive | Weak. Each spec is a per-feature change artifact | Weak to medium. A PRD and architecture document, plus stories |
| Agent roles | None built in. We define Claude Code subagents | Command steps (specify, clarify, plan, tasks, analyze, implement), plus community extensions and bundles | **Strong.** Analyst, PM, Architect, Scrum Master, Dev, QA personas |
| Format distance from Kiro | Medium: EARS criteria → Requirement and Scenario blocks | **Small:** requirements → `spec.md`, design → `plan.md`, tasks → `tasks.md` | Large: specs → PRD sections, epics and stories |
| Home for the glossary | A `glossary` capability spec, plus `config.yaml` `context:` | `constitution.md`, or a shared doc it references | `project-context.md`, or the PRD glossary |
| Home for the steering | `config.yaml` `context:`/`rules:`, plus `.claude/rules/` | `.specify/memory/constitution.md`, plus `.claude/rules/` | `project-context.md`, plus agent customization files |
| Ceremony per feature | Low: propose → apply → archive | Medium: 6 commands | High: a full agile cycle |

Format details for B and C below are from general knowledge of each tool and must be checked against the current docs (Spec Kit v1.5, BMAD v7.2) before the migration runs. OpenSpec's format was checked against its docs in this session.

---

## Translation scenarios

Every scenario uses the same real content:
- **S1**: foundation Requirement 3 criterion 5, a completed criterion: "IF the existing CA key file grants any permission to group or other users, THEN THE MITM_Logger SHALL write an error naming the file and its permissions, exit with a non-zero status without accepting any proxy connection, and leave the file and its permissions unchanged." In the design it maps to Property 5.
- **S2**: the glossary term `CA_Provider`.
- **S3**: the steering rule "foundation grows whenever a later spec adds a configuration setting or a command-line flag" (`spec-execution.md`).
- **S4**: the workflow of starting the next pending spec (spool), including adding the spool path setting to foundation.

### Option A: OpenSpec

**S1: completed criterion → capability spec** (`openspec/specs/ca-provider/spec.md`)
```markdown
### Requirement: Reject a CA key readable by group or other
IF the existing CA key file grants any permission to group or other users, THEN THE MITM_Logger SHALL
write an error naming the file and its permissions, exit with a non-zero status without accepting any
proxy connection, and leave the file and its permissions unchanged.

#### Scenario: Key file has mode 0644
- GIVEN a CA at the configured path whose key file has mode 0644
- WHEN the user runs `mitm-logger run`
- THEN stderr names the key file and mode 0644
- AND the exit status is 1
- AND the key file's mode is still 0644
```
- The EARS sentence is kept word for word, and each numbered criterion becomes one named requirement. The scenario comes from the existing integration test (task 9.1).
- `design.md` and `tasks.md` move into `openspec/changes/archive/2026-12-19-foundation/`. The traceability table in design.md ("3.5 → Property 5") is rewritten to requirement names.
- Foundation's 7 requirements become capabilities, such as `workspace`, `dependency-policy`, `ca-provider`, `ca-export`, `configuration`, `steering`, and `verification`.

**S2: glossary** (`openspec/specs/glossary/spec.md`)
```markdown
### Requirement: CA_Provider
THE term CA_Provider SHALL mean the subsystem that creates, loads, persists, and exports the root
certificate authority, serves its certificate, and issues Leaf_Certificates.
```
- Adding or changing a term then goes through the same ADDED/MODIFIED deltas as behavior, so new terms are reviewed. `config.yaml` `context:` says "Capitalized_Terms are defined in openspec/specs/glossary/spec.md".
- Alternative: keep the glossary as plain markdown referenced from `context:`. This is simpler, but terms are no longer versioned through deltas.

**S3: steering rule**
- Delta specs make the rule mechanical. A spool change carries `## MODIFIED Requirements` against `specs/configuration/spec.md` and `## ADDED` for the new setting. Archiving the change updates the configuration spec. "Foundation grows" becomes "the change modifies the shared capability".
- `spec-execution.md`'s order goes into `config.yaml` `context:` as a short list. The rules about keeping specs current are no longer needed, because archiving does that work.

**S4: starting spool**
1. `openspec/changes/spool/` already exists from the migration: `proposal.md` (the current Introduction and user stories), `specs/spool/spec.md` (ADDED: the 18+ criteria of Requirement 1 onward), and `specs/configuration/spec.md` (MODIFIED: the spool path setting).
2. design.md and tasks.md are generated next. OpenSpec's default `spec-driven` schema (proposal → specs → design → tasks) already matches Kiro's order, and a config rule makes properties required tasks. `/opsx:apply` then implements the tasks.
3. Roles are Claude Code subagents in `.claude/agents/`:
   - `spec-author`: drafts the delta specs
   - `designer`: design.md with properties
   - `planner`: tasks.md with the dependency waves
   - `implementer`
   - `reviewer`: the two gap-analysis passes and the steering check of task 12.3
4. `/opsx:archive` merges the spool spec and the modified configuration spec into `openspec/specs/`.

**Impact on feature development:** the spec base stays current automatically. The cost is defining and maintaining our own agent roles. Cross-spec references change from numbers ("Requirement 2 criterion 4") to names ("spool: Requirement: Failed batch write"), which survive renumbering.

### Option B: Spec Kit

**S1: completed criterion → `specs/001-foundation/spec.md`**
```markdown
### Functional Requirements
- **FR-021**: IF the existing CA key file grants any permission to group or other users, THEN the
  system MUST write an error naming the file and its permissions, exit with a non-zero status without
  accepting any proxy connection, and leave the file and its permissions unchanged.

### User Scenarios & Testing
**Acceptance Scenarios**:
1. **Given** a CA key with mode 0644, **When** the user runs `mitm-logger run`, **Then** it exits 1,
   names the key and its mode, and the mode is unchanged.
```
- Requirements map one to one. `design.md` → `plan.md`, with data-model and contracts split out if wanted. `tasks.md` is renumbered to `T001 [P] [US1]` style.
- The spec is frozen once the feature ships. Spec Kit does not merge it into a system-wide spec.

**S2: glossary** → a section of `.specify/memory/constitution.md`, or `docs/glossary.md` referenced by the constitution. It is not versioned per change.

**S3: steering rule** → a constitution article: "A feature that adds a setting MUST update `specs/001-foundation/spec.md`". This is enforced only by `/speckit.analyze` and by review, the same as today.

**S4: starting spool**
1. `/speckit.specify` creates branch `005-spool` and `specs/005-spool/spec.md`, seeded from the existing requirements.
2. `/speckit.clarify` → `/speckit.plan` → `/speckit.tasks` → `/speckit.analyze` → `/speckit.implement`.
3. The foundation spec is edited by hand to add the spool path setting.

**Impact on feature development:** the easiest migration, and its per-feature workflow is closest to Kiro. Over time the "what does the system do" answer is spread across `specs/00N-*` folders. The living-spec discipline stays manual, as in `spec-execution.md` today. Roles are steps in a pipeline, not personas.

### Option C: BMAD Method

**S1: completed criterion** → the PRD (`prd.md`) gets "FR-3.5: Reject a group- or other-readable CA key", worded as today. The architecture document (`architecture.md`) takes the design's CA_Provider section and Property 5. Completed tasks become a done story, "Story 2.5: CA load refuses unsafe key permissions", with the criterion as its acceptance criteria.

**S2: glossary** → a glossary section in the PRD, or `project-context.md`, which BMAD agents load as standing context.

**S3: steering rule** → `project-context.md`, plus a rule in the PM or Architect persona's customization: "a new setting updates the configuration section of the PRD".

**S4: starting spool**
1. The PM agent adds a spool epic to the PRD from the existing requirements.
2. The Architect extends `architecture.md` with the spool design.
3. The Scrum Master breaks the epic into stories. Dev implements each story, and QA reviews it.

**Impact on feature development:** the strongest built-in roles, with separate personas that challenge each other. The heaviest migration and ceremony: 7 specs become one PRD with epics, and a single EARS criterion is buried in a story. Spec-level traceability to tests (criterion → property) needs a custom convention. Overkill for one maintainer unless the role separation is what matters most.

---

## Recommendation
**Option A, OpenSpec**, with Claude Code subagents providing the roles. It is the only option where the specs stay an accurate, current knowledge base without manual effort, which was the deciding requirement. The EARS wording survives word for word, and only the structure around it changes.

If the roles matter more than the knowledge base, choose C. If the smallest migration matters most, choose B.

## Migration steps (Option A)
1. `npx @fission-ai/openspec init`, choosing Claude Code. Keep the default `spec-driven` schema.
2. Glossary → `openspec/specs/glossary/spec.md` (scenario S2).
3. Steering:
   - Project facts → `openspec/config.yaml` `context:`.
   - Rules for each artifact: gap analysis, required properties, and the Development Principles → `rules:`.
   - Practices and formatting → `.claude/rules/`, using path globs where Kiro used `fileMatch`.
   - Files Kiro marks `inclusion: always` → linked from `CLAUDE.md`.
4. Foundation: one capability spec per requirement (S1), with design and tasks archived. Withdrawn criteria (Requirement 2 criteria 2, 4 and 7) are dropped from the capability spec and kept in the archived change.
5. wire-http1: an open change with its design and tasks carried over unchanged, finished under OpenSpec.
6. relay, spool, http-capture, http2, ws-sse: one open change each (S4), with cross-references rewritten to requirement names.
7. `.claude/agents/`: spec-author, designer, planner, implementer, reviewer.
8. `.kiro/skills/*` → `.claude/skills/`.
9. Delete `.kiro/` once the checks below pass.

## Verification
- `openspec validate --all --strict` passes.
- The number of requirements in the foundation capability specs equals the foundation criteria that were not withdrawn.
- `rg 'Requirement [0-9]+ criterion'` finds no numbered cross-references left in `openspec/`.
- In a fresh session, `/opsx:propose` for a small spool change uses the glossary terms and the crate map without them being opened by hand.
- `cargo xtask check` and `cargo test --workspace` still pass. The migration touches documentation only.

Sources: github.com/Fission-AI/OpenSpec docs (concepts, customization, writing-specs, existing-projects), github.com/github/spec-kit/issues/1242, gh api repository stats as of 2026-12-19.
