---
title: MITM Logger README Upkeep
description: "Requires every task that changes user-visible behavior, commands, flags, settings, files, build or test steps, supported targets, or spec status to update README.md before the task is marked complete, and keeps the README honest about what is built"
category: project
tags:
inclusion: always
applicableTo:
version: 1.0.0
---

## Core Principle

**`README.md` at the repository root describes the project as built, and it changes in the same change as the code it describes.** A reader who follows the README gets what the code does today. Planned work is labeled as planned and never described as present.

This implements Requirement 6 criteria 10 and 11 of the foundation spec.

## RULES

1. You MUST update `README.md` in the same change as any task that alters user-visible behavior, commands, flags, settings, files or directories an operator sees, build or test steps, supported targets, or the status of a spec.
1. You MUST NOT mark such a task complete until the README matches the code.
1. You MUST check every command, flag, setting key, default, path, and exit status that you write or touch in the README against the code (`crates/mitm-logger/src/cli.rs`, `config.rs`, `commands.rs`, `shutdown.rs`, and `mitm-ca` for file names), not against a spec or from memory.
1. You MUST run every example command that you add or change in the README, and confirm that its output and exit status match what the README says.
1. You MUST keep the README spec-status table equal to the Current State section of `spec-execution.md`. When one changes, change the other in the same commit.
1. You MUST describe only what is built. Label work that is not built as planned, and name the spec that will deliver it.
1. You MUST NOT claim a feature, flag, setting, protocol, or guarantee that the code does not provide.
1. You SHOULD give technical depth: exact flags, file layouts, permissions, exit statuses, and the Workspace layout. The README is for operators and contributors.
1. You MAY add status badges. You MUST NOT require an image for the README to be complete.
1. You MUST include a README step in every generated tasks.md: a task, or a step in each task that changes the items in rule 1, that updates `README.md` and checks it under rules 3 and 4.
1. You MUST fix a README that is already wrong when you find it, in the change you are making, and MUST say so in your report.
1. You MUST NOT put a Steering_Document's rules into the README. Link to the file instead.

## What Counts as a Change

A task needs a README update when it does any of these:

- adds, renames, or removes a subcommand or flag in `cli.rs`
- adds a setting, or changes a default or valid value, in the table of `ca-and-configuration.md`
- changes a file, directory, or permission that an operator creates or reads, such as `ca-key.pem` or the Spool layout
- changes an exit status or an error that a script can observe
- changes how the Workspace is built, tested, or checked (`cargo xtask check`, CI commands, toolchain, targets)
- adds, removes, or renames a Workspace crate in the crate map
- completes, starts, or changes the state of a spec

A task that changes only internals, such as a refactor with no observable difference or a test, does not. When unsure, check the README sections that name the touched code.

## Simple Examples

### Before/After: A new flag

```text
Before: a task adds a fourth setting (say `spool.path` with `--spool-path`) to cli.rs and config.rs,
        and ca-and-configuration.md gains a row. README.md still lists `ca.path`, `log.level`, and
        `log.format`. The task is marked complete.
After:  the README settings table gains the new row with the default from config.rs, the example
        `mitm-logger --spool-path ./spool run` was run, and then the task is marked complete.
```

### Before/After: Spec status

```text
Before: wire-http1 design.md is finished. spec-execution.md Current State says "design.md complete".
        The README table still says "design.md not started".
After:  both change in the same commit, and the two tables name the same state for every spec.
```

### Before/After: Claiming unbuilt work

```text
Before: "mitm-logger intercepts HTTPS traffic and writes YAML batches to the spool."
After:  "mitm-logger run loads the CA and handles SIGINT and SIGTERM. Interception (relay spec) and
        the spool (spool spec) are planned and not yet built."
```

### Before/After: Checking a command

```text
Before: README says `mitm-logger ca export --encoding der cert.der`, written from memory.
After:  the flag was read in crates/mitm-logger/src/cli.rs (`--format`, values `pem` or `der` from
        ExportFormat), the README says `mitm-logger ca export --format der cert.der`, and the command
        was run to confirm its exit status is 0 and the file exists.
```

### Before/After: Tasks generation

```text
Before: tasks.md for relay ends with "Final checkpoint". The README never mentions the listeners.
After:  tasks.md has "Update README.md: listeners, settings, exit statuses; run each example" before
        the final checkpoint, and the task cites Requirement 6 criterion 10 of the foundation spec.
```

## Related Documents

- [Spec Execution and Evolution](spec-execution.md) - The Current State that the README status table mirrors
- [CA and Configuration Conventions](ca-and-configuration.md) - The settings, CA layout, and exit statuses that the README documents
- [Crate Map and Denied Crates](crate-map.md) - The Workspace layout that the README summarizes
- [Overview](overview.md) - What MITM Logger is and how its specs are split
- [Docs Upkeep](docs-upkeep.md) - The same rule for the concept documents in `docs/`
