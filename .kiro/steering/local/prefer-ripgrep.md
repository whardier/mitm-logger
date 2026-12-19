---
title: Prefer Ripgrep for Search
description: "Guides Kiro to use ripgrep instead of grep for content search, and to pass the flags needed to avoid silent false negatives"
category: shell
tags:
inclusion: always
applicableTo:
version: 1.0.0
---

## Core Principle

**Kiro uses ripgrep (`rg`) rather than `grep` for content search.** It is faster, its flags behave identically on macOS and Linux, and it will not be silently reshaped by a user's shell alias.

But ripgrep has one default that `grep` does not: **it obeys ignore files.** Used carelessly that turns a search into a false negative, which is worse than a slow search. Every rule below exists to prevent that.

## RULES

You MUST follow these rules when searching file contents:

1. You MUST prefer the dedicated search tool over shelling out, and use `rg` only when a shell invocation is genuinely needed
1. You MUST NOT use `grep` for recursive content search when `rg` is available
1. You MUST pass `-u` / `--no-ignore` when searching any path that is gitignored, including build output, `tmp/`, `dist/`, and `node_modules/`
1. You MUST pass `--hidden` when a dotfile or dot-directory could hold the match
1. You MUST pass `--sort path` when the output order matters, because ripgrep searches in parallel and its default order is nondeterministic
1. You MUST NOT assume a zero-match result is authoritative until you have run a control search that returns a known hit from the same path

## The Ignore-File Trap

This is the failure mode that matters, and it is not hypothetical. Recorded from a real project where it bit:

| Command | Files matched |
|---|---|
| `grep -rli tiptap tmp/reference` | **28** |
| `rg -li tiptap tmp/reference` | **26** |
| `rg -li --no-ignore tiptap tmp/reference` | **28** |

The two missing files were `tmp/reference/dist/assets/index-*.js` and `index-*.css`. Running with `--debug` names the culprit exactly:

```
ignoring tmp/reference/dist: Gitignore(Glob {
  from: "…/tmp/.gitignore", original: "dist", actual: "**/dist" })
```

A nested `.gitignore` several directories down silently removed a subtree from the result. Nothing in the output said so. This is why rule 3 is not optional, and why rule 6 asks for a control search before trusting a zero.

This repository is directly exposed to the same trap: `tmp/.gitignore` ignores everything in `tmp/`, so any search there returns zero matches unless the ignore rules are bypassed. See `prefer-tmp.md` in this directory.

Ripgrep also skips binary files by default, which `--debug` reports as `found binary data at offset N`. That is usually what you want, but it means a match inside a minified bundle or a compiled artifact will not appear.

## Why Not `grep`

Beyond speed, two correctness arguments.

**`grep` is often aliased.** In this very shell it resolves to:

```
grep='grep --color=auto --exclude-dir={.bzr,CVS,.git,.hg,.svn,.idea,.tox,.venv,venv}'
```

So "plain grep" already excludes directories you did not ask it to, and the exclusions differ per machine. `rg` is invoked directly and behaves the same everywhere.

**`grep` flags diverge across platforms.** macOS ships BSD grep, Linux ships GNU grep. `-P` exists only on GNU. This is the same portability tax described in the shell compatibility guidance — and ripgrep, being a single Rust binary, sidesteps it entirely.

## Flag Mapping

```sh
# Kiro will write:                    # Not:
 rg pattern                            grep -r pattern .
 rg -i pattern                         grep -ri pattern .
 rg -l pattern                         grep -rl pattern .
 rg -c pattern                         grep -rc pattern .
 rg -n pattern                         grep -rn pattern .
 rg -F 'literal.string'                grep -rF 'literal.string' .
 rg -w word                            grep -rw word .
 rg -C 3 pattern                       grep -rC 3 pattern .
 rg -g '*.ts' pattern                  grep -r --include='*.ts' pattern .
 rg -t ts pattern                      grep -r --include='*.ts' --include='*.tsx' pattern .
 rg -g '!dist' pattern                 grep -r --exclude-dir=dist pattern .
 rg -U 'a\n\s*b'                       (awkward in grep)
 rg -P '(?<=foo)bar'                   grep -rP '(?<=foo)bar' .   # GNU only
```

Line numbers are on by default when output is a terminal, so `-n` is usually redundant.

Escalating past the ignore rules:

```sh
 rg -u pattern      # ignore .gitignore
 rg -uu pattern     # also search hidden files
 rg -uuu pattern    # also search binary files
```

`-uu` is the right default when searching a gitignored working tree such as `tmp/`.

## Verifying a Zero Result

A zero-match result has two possible causes: the pattern is absent, or the search never looked. Distinguish them with a control.

```sh
 rg -li 'suspicious_term' path/          # returns nothing
 rg -li 'known_present_term' path/       # must return hits
```

If the control also returns nothing, the search scope is wrong — check for an ignore file, a hidden directory, or a bad path. If the control returns hits, the zero is real.

Add `--stats` to see how many files were actually searched:

```sh
 rg --stats -li pattern path/
```

## Related Tooling

- Neither `bat` nor `fd` is installed on this machine. Use `rg --files` to list files, which applies the same ignore semantics, or `find` when ignore rules should not apply. File reading should normally go through the dedicated read tool rather than a shell command.

## What This Prevents

- **False negatives** from a nested `.gitignore` silently excluding a subtree
- **Missed matches in dotfiles** such as `.github/`, `.kiro/`, or `.gitattributes`
- **Machine-dependent results** from per-user `grep` aliases with baked-in exclusions
- **Portability failures** from BSD versus GNU grep flag differences
- **Nondeterministic scripted output** from ripgrep's parallel, unsorted default ordering

## Customization

If a project needs ignore files honored during search — for example to skip vendored code by default — invert rule 3 and require an explicit `--no-ignore` only for deliberate build-output searches. State the choice here so it is not rediscovered per task.
