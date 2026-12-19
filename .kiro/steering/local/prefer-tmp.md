---
title: Prefer the Repository tmp Directory
description: "Guides Kiro to use the repository's tmp/ directory for scratch work rather than the system temp directory"
category: shell
tags:
inclusion: always
applicableTo:
version: 1.0.0
---

## Core Principle

**Kiro writes scratch files to a namespaced subdirectory of the repository's
`tmp/` directory, not to the system temp directory.** Work stays next to the
project it belongs to, survives in a predictable location, and remains visible to
the user without them hunting through `/tmp`.

The repository ships a `tmp/` directory whose contents are fully gitignored, so
nothing written there can be committed by accident.

Scratch material **accumulates on purpose**. Nothing here is auto-deleted; the
user clears it out manually when they choose to. Namespacing is what keeps that
accumulation navigable instead of turning into an undifferentiated pile.

## RULES

You MUST follow these rules when creating scratch files:

1. You MUST use the repository's `tmp/` directory for intermediate output,
   downloaded reference material, probe scripts, and captured command output
1. You MUST NOT use `/tmp`, `/var/folders`, `mktemp` defaults, or any other
   system temp location for project-related scratch work
1. You MUST write into a namespaced subdirectory such as `tmp/<task-slug>/`, not
   loose at the top level of `tmp/`
1. You MUST NOT commit anything from `tmp/` — its contents are ignored by design,
   and you must not force-add past that
1. You MUST NOT delete scratch material, including your own — cleanup is manual
   and the user's call
1. You MUST NOT write into or modify a namespace you did not create
1. You MUST pass ignore-bypassing flags when searching inside `tmp/`, because its
   contents are gitignored and search tools will otherwise skip it silently

## Namespacing

Every unit of work gets its own subdirectory. Write to `tmp/<task-slug>/` and put
everything for that task inside it, rather than dropping files at the top level.

Choose a short, descriptive, lowercase-hyphenated slug that names the work, not
the file type — `tmp/nuxt-scaffold/`, `tmp/mcp-probe/`, `tmp/icon-audit/`. A
reader scanning `tmp/` should be able to tell what each directory was for without
opening it.

Prefix with a date when ordering matters or when the same kind of work recurs and
you need to tell runs apart, as in `tmp/2026-09-21-dep-audit/`. Do not use random
or generated names: they defeat the entire point, which is that a human can later
look at `tmp/` and understand what is there.

If a namespace already exists and belongs to the current task, reuse it. If it
exists and belongs to something else, pick a different slug rather than mixing
unrelated material or overwriting someone else's work.

Keep transient captures namespaced too. A one-off command capture still belongs in
the current task's directory rather than at `tmp/out.txt`, because a top-level
file gives no indication of what produced it or whether it is still relevant.

## Cleanup Is Manual

Do **not** delete anything in `tmp/`. This includes files you created yourself
moments earlier, and it includes directories that look obviously stale.

The user clears this space manually and occasionally, on their own schedule. That
is a deliberate choice, and it has a real benefit: when something went wrong three
tasks ago, the evidence is still there. An agent that tidies up helpfully destroys
exactly the material that makes a problem diagnosable after the fact.

Two consequences follow. First, `tmp/` will grow, and that is expected rather than
a problem to solve — do not propose cleanup sweeps or offer to prune it. Second,
because nothing is reclaimed automatically, namespacing is not a stylistic
preference but the only thing keeping the directory usable.

If scratch output is genuinely enormous — multi-gigabyte downloads, for instance —
mention the size to the user and let them decide. Do not act on it.

## Why Not the System Temp Directory

**Visibility.** A file in `tmp/` is one click away in the editor's file tree. A
file in `/tmp` is invisible in the project and easy for the user to forget exists.

**Predictability.** System temp paths differ by platform — `/tmp` on Linux, a
per-session `/var/folders/...` path on macOS — and `mktemp` generates a random
name each run. A fixed, relative `tmp/` path behaves identically everywhere and
can be referenced across commands without capturing a variable.

**Lifetime.** System temp directories are cleared on reboot and may be swept by
the OS mid-session. Scratch state that took real work to produce should not be
subject to that.

**Reviewability.** When a task goes wrong, the user can inspect exactly what was
written. That is much harder when the artifacts were scattered into a system
directory under generated names.

## The Search Caveat

`tmp/.gitignore` ignores everything in the directory. That is deliberate, but it
has a consequence worth stating plainly: any tool that honors ignore files will
skip `tmp/` entirely and report **zero matches** rather than an error.

This is the single most likely way to get a confidently wrong answer while
working in scratch space. When searching there, bypass the ignore rules
explicitly and verify a non-empty result with a control search. See
`prefer-ripgrep.md` in this directory for the exact flags and the verification
procedure.

## Scope

This applies to project-related scratch work. It is not a rule about where other
tools put their own caches — build tooling, package managers, and the language
toolchains are free to use whatever locations they default to.

If a task genuinely requires a system temp path — for example testing behavior
that depends on being outside the repository — say so explicitly rather than
doing it silently.

## What This Prevents

- **Invisible work** that the user cannot inspect or review after the fact
- **Lost artifacts** from OS temp sweeps or reboots clearing scratch state
- **Destroyed evidence** from an agent tidying up material still needed to
  diagnose an earlier failure
- **An unnavigable scratch pile**, since nothing is auto-reclaimed and unnamespaced
  files give no clue what produced them
- **Collisions between unrelated tasks** writing to the same generic filenames
- **Platform-dependent paths** that behave differently on macOS and Linux
- **Accidental commits** of scratch material into the repository
- **Silent zero-match searches** from the directory's ignore rules going unnoticed

## Customization

If the project later needs scratch material to persist across branches or be
shared between worktrees, reconsider the location — but keep it inside the
repository and keep it ignored rather than reverting to the system temp directory.

If the accumulation ever becomes genuinely unmanageable, the fix is a deliberate
retention policy the user opts into — for example dated namespaces plus a manual
prune command they run themselves. It is not agent-initiated deletion.
