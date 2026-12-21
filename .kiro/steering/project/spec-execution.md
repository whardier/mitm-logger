---
title: MITM Logger Spec Execution and Evolution
description: "Guides Kiro on the order the MITM Logger specs are executed in, which specs are expected to change as work completes, and how to sync a spec to the current state"
category: project
tags:
inclusion: fileMatch
fileMatchPattern: ".kiro/specs/**"
applicableTo:
version: 1.0.0
---

## Core Principle

**The MITM Logger specs are executed in dependency order, new specs are appended to that order, and a spec is changed only in its own files, requirements first.** Work on a later spec never silently changes what an earlier spec promised: it amends the earlier spec, visibly, and then builds on the amendment.

This file is loaded whenever a file under `.kiro/specs/` is read or written. It is a living document: the Current State section below MUST be kept true (see "This File Must Evolve").

## Current State

Last updated: 2026-12-21

- foundation: requirements drafted. design.md complete and synced to the code as built. tasks.md complete. All 87 tasks are checked and the CI commands pass; the spec is complete. Amendments A6, A7, and A8 are checked.
- wire-http1: requirements drafted. design.md complete. tasks.md complete. All 67 tasks are checked and the CI commands pass; the spec is complete.
- relay: requirements drafted. design.md complete. tasks.md not started.
- spool: requirements drafted. design.md complete and synced to the code as built. tasks.md complete. All 93 tasks are checked and the CI commands pass; the spec is complete. Foundation amendment A8 is checked.
- http-capture: requirements drafted. design.md not started. tasks.md not started.
- ws-sse: requirements drafted. design.md not started. tasks.md not started.
- http2: requirements drafted. design.md not started. tasks.md not started.

Open decisions that block a phase:

- Whether pushed-exchange records, the h2c upgrade, and WebSocket gzip/zlib decoding stay in scope. Blocks the design.md of http2 and ws-sse only.

Remove a decision from this list when it is made, and record the decision in the requirements.md it affects.

## Order of Execution

1. foundation
2. wire-http1 (builds on foundation)
3. relay (builds on foundation and wire-http1) and spool (builds on foundation), in either order or in parallel
4. http-capture (builds on wire-http1, relay, and spool)
5. ws-sse (builds on http-capture)
6. http2 (builds on http-capture and ws-sse)

A spec moves through three phases: requirements.md, then design.md, then tasks.md and its execution. The gates between phases are:

- **requirements.md** for every spec already exists. Refine it at any time, under the rules in "Changing a Spec".
- **design.md** of a spec MAY be written once every spec it builds on has a complete design.md. Design may therefore run ahead of implementation.
- **tasks.md** of a spec MUST NOT be generated until every spec it builds on has all of its non-optional tasks complete. Tasks are written against code that exists, not against code that is planned.
- **A spec is complete** when all of its non-optional tasks are checked, its Verification requirement passes, and the CI commands of Requirement 1 criterion 10 of the foundation spec pass.

If asked to work out of order, say which gate is not met and what would meet it, then stop and ask. Do not start the work.

## Adding a New Spec

The list of specs is append-only. New specs are expected, and they are added without disturbing what is already there:

- **Append.** A new spec is added as the next number at the end of Order of Execution, with a line naming every spec it builds on, and as a new last line in Current State. It is added to the Specs section of `overview.md` in the same commit.
- **Appended position is not a schedule.** A new spec sits at the end because that is where it was added, which may not be where it belongs. Kiro does not decide where it belongs.
- **Reordering is the user's edit.** Moving a spec to an earlier position, or changing what an existing spec builds on, happens only when the user edits this file by hand or asks for the reorder in a prompt. Kiro does not reorder the list on its own, and if a new spec looks misplaced (for example, an unfinished spec would need it first), Kiro says so and asks.
- **Completed specs keep their place.** When the list is reordered, every spec that is complete stays in its position and in its order relative to the other complete specs, and its number does not change. Only specs that are not complete may move, and none may move ahead of a complete spec. A new spec therefore never becomes a prerequisite of a complete spec; if a complete spec needs something a new spec provides, that is an amendment under "Changing a Spec".
- **Gates follow the dependencies, not the numbers.** After a reorder, the gates above apply to the "builds on" lines as edited. Check that no spec builds on one listed after it.

## Specs That Are Expected to Evolve

Some specs are written to be extended by later ones. These changes are expected, and each has one correct home:

- **foundation** grows whenever a later spec adds a configuration setting or a command-line flag (Requirement 5), a direct dependency (the dependency purposes of Requirement 2), or a steering convention (Requirement 6). The later spec states the need; the change lands in foundation's files and code.
- **wire-http1** owns the Passive_Parser contract (Requirement 1) for every parser. If ws-sse or http2 finds the contract wrong or incomplete, the contract is amended in wire-http1 and the HTTP/1.x parser is brought into line in the same change. A parser never carries a private exception to the contract. Amended so far: while building `mitm-http1`, wire-http1 added rule 14 (every Wire_Crate has a `cargo-fuzz` target that derives the interleaving from its input) and the switch rule of rule 5 (a protocol switch moves both directions to `Switched`, except a direction that already reported an `Error`, which stays `Terminal`), and tightened rules 1, 4, 6, 7, 8, 9, 10, 11, and 13 to what the parser does. `passive-parser-contract.md` is at version 1.1.2. Version 1.1.1 corrected rule 7: a response framing error follows its `ResponseHead`, and only a request framing error replaces the `RequestHead`. Version 1.1.2 records that whitespace before the colon of a framing field is an anomaly, not an error (amendment A1 of the wire-http1 tasks).
- **spool** owns the Record model and the file schema (Requirement 5). Each capture spec adds the keys of its record kinds there, with a reference Element, and follows the schema version rule of Requirement 5 criterion 14. The reference Elements are kept in the spool format Steering_Document that Requirement 5 criterion 15 calls for.
- **relay** owns the tap that capture attaches to (Requirement 3). A capture spec that needs more from the tap amends relay.
- **http-capture** and **ws-sse** contain forward references to http2 (for example the HTTP/2 stream failure rule). Those criteria are satisfied for HTTP/1.x when their own spec completes, and are re-verified for HTTP/2 when http2 completes.
- **`.kiro/steering/project/glossary.md`** changes in the same commit as any spec that adds a term or changes a meaning.
- **`.kiro/steering/project/overview.md`** changes only when the set of specs or their dependencies change.

The specs that are NOT expected to change once complete are the behavioral requirements of a finished spec: what the relay does to bytes, what the spool guarantees a consumer, what a record contains. Changing one of those is a decision for the user, not a sync.

## Changing a Spec

1. **Requirements first.** A change in behavior starts in requirements.md, then design.md, then tasks.md, then code. Never edit design.md or tasks.md to describe behavior that requirements.md does not state.
2. **Change the owning spec.** A requirement lives in exactly one spec. If work on spec B needs spec A to behave differently, edit spec A's requirements.md and add the work to spec A's tasks.md. Do not implement the change inside spec B.
3. **Append, do not renumber.** Add a new criterion at the end of its requirement, and a new requirement at the end of its spec. Other specs and the glossary reference criteria by number, so inserting or deleting one silently breaks them. To retire a criterion, replace its text with "Withdrawn: " and the reason, and keep the number.
4. **Fix the references.** After any change to a criterion that other files cite, search `.kiro/specs/` and `.kiro/steering/project/` for "Requirement N criterion M of the X spec" and correct every citation in the same commit.
5. **Never rewrite history in tasks.md.** A checked task stays checked and unedited. Work that an amendment adds to a spec whose tasks are complete goes under a new "## Amendments" section at the end of that tasks.md, as new unchecked tasks that cite the amended criterion.
6. **Ask before changing a promise.** If a change would alter what a completed spec guarantees, rather than add to it, stop and ask the user.
7. **Spec work goes through a pull request.** Every change to a spec's requirements, design, or tasks, and to the code, tests, and documentation that its tasks produce, reaches `main` through a pull request, never by a direct push (Requirement 6 criterion 13 of the foundation spec; see [Trunk-Based Development](../practices/workflows/trunk-based-development.md)).

## Syncing a Spec to Current State

Kiro can update a spec's documents to match the code. Sync is for recording what was built, not for approving it.

- **Sync design.md and tasks.md freely** when the implementation chose a different structure, name, or technique than the design described and the requirements are still met.
- **Do not sync requirements.md to match the code.** If the code does not meet a criterion, that is a defect or a decision: fix the code, or ask the user whether the requirement should change. Only after the user agrees is requirements.md edited, under "Changing a Spec".
- **Sync only the spec being worked on.** If sync proposes edits to another spec's files, do not accept them; apply rule 2 of "Changing a Spec" instead.
- **Run sync at phase boundaries:** before generating tasks.md (so the design reflects what the specs it builds on actually delivered), and when the last task of a spec is checked (so the finished design.md describes the finished code).
- **After a sync,** re-read the Verification requirement of the spec and confirm that each criterion still names a test that exists.

## This File Must Evolve

This Steering_Document describes a moving state, so keeping it current is part of the work:

- When a spec's design.md or tasks.md is created or completed, or the last non-optional task of a spec is checked, update that spec's line in Current State and the "Last updated" date in the same commit.
- When an open decision is made, remove it from Current State.
- When a spec is added, append it under "Adding a New Spec". When the user reorders, splits, or merges specs, update Order of Execution, Current State, and the Specs section of `overview.md` in the same commit, leaving complete specs in place.
- When work shows that a rule here is wrong or missing, correct the rule before the task that showed it is marked complete, as Requirement 6 of the foundation spec requires.
- **README upkeep.** When Current State changes, change the spec-status table of `README.md` to match in the same commit, as `readme-upkeep.md` requires.
- **Docs upkeep.** When Current State changes, change every status block in `docs/` that names the spec in the same commit, as `docs-upkeep.md` requires.
- When every spec is complete, keep Order of Execution as the record of what was built and in what order; new specs continue to be appended to it.

## Task Generation Overrides

The generic `tasks-md-structure.md` template is a managed file and is not edited here. For MITM Logger specs, these project rules override it where they differ:

- **Property and verification tests are required.** A property test that a design.md lists as a correctness property, and any test that a spec's Verification requirement names, is a required task with no `*`. Only tests beyond those may be optional. The template's "property tests are optional for MVP" principle does not apply.
- **A README step is required.** Every generated tasks.md includes a task, or a step in each task, that updates `README.md` for any change to user-visible behavior, commands, flags, settings, files, build or test steps, supported targets, or spec status, and checks it against the code as `readme-upkeep.md` states. A task of that kind is not marked complete until the README matches the code.
- **A docs step is required.** Every generated tasks.md includes a task, or a step in each task, that updates the concept documents under `docs/` for any change to behavior that a document describes, moves a section from designed to built when a task builds it, and checks the document against the code as `docs-upkeep.md` states. A task of that kind is not marked complete until the documents match the code.
- **Shell commands use the session's shell tools.** The project runs on Linux with zsh. Ignore the template's `controlPwshProcess` and `executePwsh` wording, and follow `local/shell-command-compatibility.md`.

## Examples

Working out of order:

```text
Before: "Generate tasks.md for http-capture."  ->  tasks are generated against a relay that does not exist yet.
After:  "tasks.md for http-capture needs relay and spool complete; relay has 6 tasks open. Finish relay, or tell me to proceed anyway."
```

A later spec needs an earlier one to change:

```text
Before: ws-sse adds a `--ws-inflate-limit` flag by editing the config code inside its own tasks.
After:  ws-sse's requirement names the setting; the flag is added under foundation Requirement 5,
        and foundation tasks.md gains "## Amendments: add ws-inflate-limit (ws-sse Requirement 5)".
```

Adding a criterion:

```text
Before: a new criterion is inserted as spool Requirement 2 criterion 5; old 5 to 18 shift, and
        "Requirement 2 criterion 14 of the spool spec" in the glossary now points at the wrong rule.
After:  the new criterion is appended as spool Requirement 2 criterion 19; no citation moves.
```

A new spec arrives:

```text
Before: a new "replay" spec is inserted as number 3 and relay, spool, and the rest are renumbered,
        although foundation and wire-http1 are complete and relay is half built.
After:  "replay" is appended as number 8, builds on http-capture. Kiro notes that nothing unfinished
        needs it earlier. If the user wants it sooner, the user moves it, and 1 and 2 stay where they are.
```

Sync finds a mismatch:

```text
Before: sync rewrites "at most 3 rename attempts" to "at most 5" because the code retries 5 times.
After:  the mismatch is reported; the code is fixed to 3, or the user is asked to change the requirement.
```

## Related Documents

- [Overview](overview.md) - What MITM Logger is and how its specs are split
- [Glossary](glossary.md) - Every MITM Logger term
- [README Upkeep](readme-upkeep.md) - When a task must update `README.md`, and how the README mirrors Current State
- [Docs Upkeep](docs-upkeep.md) - When a task must update the concept documents in `docs/`, and how their status blocks mirror Current State
- [Trunk-Based Development](../practices/workflows/trunk-based-development.md) - Branches, pull requests, squash merge, and the checklist that includes spec status
