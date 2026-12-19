---
title: Shell History Suppression
description: "Guides Kiro to keep agent-executed shell commands out of the user's shell history file"
category: shell
tags:
inclusion: always
applicableTo:
version: 1.0.0
---

## Core Principle

**Kiro keeps its own shell commands out of the user's history file.** Agent-executed commands are tooling, not something the user typed and may want to recall. Because Kiro runs many commands per task, and often multi-line ones, they crowd out the user's real history and make interactive history search far less useful.

The single portable mechanism is a **leading space** on every command.

## RULES

You MUST follow these rules when executing shell commands:

1. You MUST begin every command with a single leading space
1. You MUST NOT rely on `unset HISTFILE` inside the command as the primary mechanism — it is too late to suppress that same command
1. You MUST prefer one compact command over several separate invocations, since each invocation is a separate history entry
1. You MUST NOT edit or truncate the user's history file without explicit permission

## Verified Behavior

Measured on this machine, not inferred.

| Behavior | Result |
|---|---|
| Shell is interactive with history active (`$-` contains `i`) | **Yes** |
| `HISTFILE` | set to `~/.zsh_history` |
| `HIST_IGNORE_SPACE` | **on** — set by oh-my-zsh |
| `SHARE_HISTORY` | **on** — set by oh-my-zsh |
| Multi-line command handling | one history line **per line**, joined with trailing `\` |
| `unset HISTFILE` at the start of a command | **does not suppress that command** |
| Single leading space | **suppresses completely** — 0 occurrences, line count unchanged |

The shell Kiro runs in is interactive with `HISTFILE` set and history recording active. This is why the usual "non-interactive shells skip history" assumption does not hold here.

Because `HIST_IGNORE_SPACE` is confirmed active on this machine, the leading space is doing real work rather than being a no-op precaution.

## Why `unset HISTFILE` Is Not Enough

It depends entirely on when the shell flushes history.

- With flush-at-exit (the default when `APPEND_HISTORY` and `INC_APPEND_HISTORY` are off), `unset HISTFILE` **does** prevent the write.
- With `SHARE_HISTORY` or `INC_APPEND_HISTORY` active, the entry is appended **when the command line is accepted** — before any of its own statements execute. Nothing inside the command can retract it.

This was confirmed directly: a command whose first statement was `unset HISTFILE` still appeared in the history file, `unset` and all. `SHARE_HISTORY` is on, set by oh-my-zsh, so this is the operative case here.

So `unset HISTFILE` is a useful belt-and-braces addition for long-running shells, but it is never the mechanism to rely on.

## How Kiro Will Suppress History

Prefix with one space. POSIX shells discard leading whitespace before a command word, so this is inert everywhere and costs nothing.

```sh
# Kiro will write (note the leading space):
 pnpm install && pnpm build

# Not:
pnpm install && pnpm build
```

The space is honored by:

- **zsh** when `HIST_IGNORE_SPACE` is set. oh-my-zsh enables this by default via `lib/history.zsh`.
- **bash** when `HISTCONTROL` includes `ignorespace` or `ignoreboth`.

When neither option is set the space is harmless — it simply has no effect, and no command breaks because of it. That is what makes it the correct lowest-common-denominator choice: it never costs anything and it works wherever the option happens to be enabled.

For a long-lived shell where Kiro will run many commands, the space may additionally be paired with clearing the history target at the start of the session:

```sh
 unset HISTFILE
```

## One-Time Shell Setup

If history suppression is not taking effect, the option is not enabled. Enabling it is a one-line change the user makes once.

For zsh, in `~/.zshrc`:

```sh
setopt hist_ignore_space
```

For bash, in `~/.bashrc`:

```sh
HISTCONTROL=ignoreboth
```

To verify it works, run a marker with a leading space, then search for it:

```sh
 printf 'marker-check\n'
grep -c 'marker-check' "$HISTFILE"
```

A count of zero means suppression is active.

## What This Prevents

- **History bloat** from many tool-driven commands per task displacing the user's own entries
- **Multi-line entries** consuming one history line each, so a single heredoc can add dozens
- **Degraded history search**, where reverse-search and fuzzy pickers surface agent commands instead of the user's
- **Duplicate-detection churn**, since near-identical agent commands defeat `HIST_IGNORE_DUPS`
- **Accidental replay** of an agent's internal command by a user recalling it later out of context

## Customization

If the project's contributors deliberately want agent commands recorded for audit purposes, drop the leading-space rule and instead set a `HISTORY_IGNORE` pattern in zsh to filter specific noisy commands rather than all of them.
