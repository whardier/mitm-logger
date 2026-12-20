---
title: MITM Logger Docs Upkeep
description: "Keeps the docs/ directory at the repository root, one concept document per major concept, honest about what is built, what is designed and not built, and what is planned, and requires a task that changes behavior a document describes to update that document before it is marked complete"
category: project
tags:
inclusion: always
applicableTo:
version: 1.0.0
---

## Core Principle

**`docs/` holds one document per major concept of MITM Logger, and each document says exactly which of its parts are built, which are designed and not built, and which are planned.** A reader learns how the system works, and also how much of it exists. A concept document changes in the same change as the behavior it describes.

The README is for operators and contributors: commands, flags, build steps. A concept document explains how one part of the system works and why. It may be more technical than the README and may use Mermaid diagrams, which GitHub renders.

This implements Requirement 6 criterion 14 of the foundation spec. It is written like `readme-upkeep.md`, and the two work together: a change that alters what an operator sees updates the README, and a change that alters what a concept document describes updates that document.

## RULES

1. You MUST keep the concept documents in `docs/` at the repository root, and MUST NOT put them under `.kiro/`.
1. You MUST keep `docs/README.md` as the index. It lists every document with one line each and gives a reading order. A new document is added to the index in the same change that creates it.
1. You MUST write one document per major concept. The set is at least: architecture overview, interception, spooling, configuration, certificate authority, and wire parsing. A concept may have more than one document when it has more than one audience, as the record format does.
1. You MUST open every document with a status block that names, per section or per group of sections, one of three states: **Built** (the code does this today), **Designed, not built** (a `design.md` describes it and no code does), or **Planned** (a spec's requirements name it and no design exists). Each state names the spec that delivers it.
1. You MUST describe built behavior from the code, not from a spec or from memory. A flag, setting key, default, path, file mode, exit status, and event name that you write or touch is read from the code first.
1. You MUST run every command and example that you add or change in a document, and confirm that its output and exit status match the text. Use a scratch directory under `tmp/<slug>/`.
1. You MUST mark each designed-not-built section with its state and point to the section of the spec's `design.md` that defines it. A design may change before it is built, so the document says so.
1. You MUST NOT copy Steering_Document rules or requirements into a document. Link to the file or the criterion instead, as `readme-upkeep.md` rule 12 does for the README.
1. You MUST use the terms of `glossary.md` exactly, with their capitals and underscores, wherever their meaning is intended, and MUST NOT define a term that the glossary defines.
1. You MUST update a document in the same change as any task that changes behavior the document describes, and MUST NOT mark such a task complete until the document matches the code. When a task builds something that a document marks as designed, the task moves that section's state to Built and rewrites it from the code.
1. You MUST keep each document equal to the README and to `spec-execution.md` where they overlap: the spec status in a status block never contradicts the Current State section.
1. You MUST include a docs step in every generated tasks.md, as `spec-execution.md` states under "Task Generation Overrides": a task, or a step in each task that changes the items below, that updates the affected documents and checks them under rules 5 and 6.
1. You MUST fix a document that is already wrong when you find it, in the change you are making, and MUST say so in your report.
1. You MAY use Mermaid diagrams, and MUST NOT require an image for a document to be complete.

## What Counts as a Change

A task needs a docs update when it does any of these:

- changes what the Interceptor does with a connection, or adds, removes, or changes a listener, a routing outcome, a fixed response, or a log entry: `interception.md`, and `architecture.md` when a stage changes status
- changes the Spool layout, an identifier, a batching or finalization rule, the journal, a Payload_File rule, or a durability guarantee: `spooling.md`
- adds, renames, or removes a Record kind or a key, or changes the schema version rule: `record-format.md`
- adds a setting, a flag, a default, a valid value, a validation rule, a log field, or an exit status: `configuration.md`
- changes the CA files, their modes, a CA command, leaf issuance, or the certificate endpoint: `certificate-authority.md`
- adds a Wire_Crate, an event, an anomaly, an error, or a tolerance decision, or amends the Passive_Parser contract: `wire-parsing.md`
- changes the build, test, fuzz, or CI steps, or the branch workflow: `development.md`
- adds, removes, or renames a crate, or moves a stage from designed to built: `architecture.md`
- completes, starts, or changes the state of a spec: every status block that names that spec

A task that changes only internals with no observable difference, such as a refactor or a test, does not. When unsure, search `docs/` for the names the task touches.

## Simple Examples

### Before/After: A designed section that is now built

```text
Before: the relay spec builds `mitm-policy`'s Host_Filter. docs/interception.md still says
        "Designed, not built: the allow list is matched by suffix".
After:  the relay task rewrites that section from `crates/mitm-policy/src/host_filter.rs`,
        runs `mitm-logger --allow-host example.com run`, changes the section's state to Built,
        updates the status block, and only then is marked complete.
```

### Before/After: A new setting

```text
Before: spool task 13.1 adds `--spool-path` and the `[spool]` section. README.md gains the
        setting rows. docs/configuration.md still lists the setting under "Planned".
After:  docs/configuration.md moves the rows to the built table, with the default read from
        config.rs, and the README and the document agree.
```

### Before/After: Describing from the code

```text
Before: docs/certificate-authority.md says "ca export --encoding der", written from memory.
After:  the flag was read in `mitm-logger ca export --help` (`--format`, values `pem` or `der`),
        the document says `mitm-logger ca export --format der ca-cert.der`, and the command was
        run to confirm that the exit status is 0 and the file exists.
```

### Before/After: Copying a rule

```text
Before: docs/wire-parsing.md pastes the fourteen rules of the Passive_Parser contract.
After:  docs/wire-parsing.md explains in plain language that a parser only appends events and
        never produces bytes for a peer, and links passive-parser-contract.md for the rules.
```

### Before/After: A status block

```text
Before: "The relay intercepts TLS."   (no code exists)
After:  "Status: Designed, not built (relay spec, design.md). `mitm-logger run` opens no
        sockets today."
```

### Before/After: Tasks generation

```text
Before: tasks.md for relay ends with "Update README.md" and a final checkpoint. The concept
        documents never change when the relay is built.
After:  tasks.md has "Update docs/interception.md, docs/certificate-authority.md and
        docs/architecture.md: move built sections to Built, run each example" before the
        final checkpoint, citing Requirement 6 criterion 14 of the foundation spec.
```

## Related Documents

- [README Upkeep](readme-upkeep.md) - The README counterpart of this document
- [Spec Execution and Evolution](spec-execution.md) - The Current State that the status blocks mirror, and the docs step of generated tasks.md
- [Glossary](glossary.md) - The terms that every document uses
- [Overview](overview.md) - What MITM Logger is and how its specs are split
- [Crate Map and Denied Crates](crate-map.md) - The layers that `docs/architecture.md` summarizes
