---
title: Shell Command Compatibility
description: "Guides Kiro to write shell commands that behave identically in zsh and bash by sticking to the POSIX common denominator"
category: shell
tags:
inclusion: always
applicableTo:
version: 1.0.0
---

## Core Principle

**Kiro writes shell commands that behave identically in zsh and bash.** When a construct differs between the two shells, Kiro uses the POSIX-compatible form instead of the shell-specific one, even when the shell-specific form is shorter.

The default shell on macOS is zsh; CI and containers usually run bash or dash. A command that silently behaves differently across those is worse than one that fails loudly, because the difference shows up as a wrong result rather than an error.

## RULES

You MUST follow these rules when executing or writing shell commands:

1. You MUST NOT use `PIPESTATUS` — it is bash-only and silently expands to nothing in zsh
1. You MUST NOT use shell arrays — bash indexes from 0, zsh indexes from 1
1. You MUST quote every parameter expansion — zsh does not word-split unquoted expansions, bash does
1. You MUST use `printf` instead of `echo -e` or `echo -n`
1. You MUST use `[ ]` with `=` rather than `[[ ]]` with `==` for string tests
1. You MUST define functions as `name() { ... }`, never `function name { ... }`
1. You MUST NOT rely on brace expansion, process substitution, or `$'...'` quoting
1. You MUST prefer `awk`, Node, or Python over `sed` for anything beyond literal substitution
1. You MUST keep commands flat and sequential rather than nesting loops inside functions

## Verified Behavior

These differences were measured on this machine, not inferred. Each row is a real divergence, and every one of them fails silently rather than erroring — with one exception noted below.

| Construct | bash | zsh | /bin/sh (dash) |
|---|---|---|---|
| `${PIPESTATUS[0]}` after `true \| true` | `0` | empty string | error: `Bad substitution` |
| `for i in $items` where `items="a b c"` | 3 iterations | 1 iteration | 3 iterations |
| `arr=(x y z); ${arr[0]}` | `x` | empty | n/a |
| `arr=(x y z); ${arr[1]}` | `y` | `x` | n/a |
| `echo -e "A\tB"` | tab expanded | tab expanded | literal `-e` printed |
| `echo -n "X"` | no newline | no newline | literal `-n` printed |
| `status=$?` | assigns fine | error: `read-only variable: status` | assigns fine |
| `path=(/usr/bin)` | ordinary variable | **overwrites `PATH`** | ordinary variable |

The array and word-splitting rows are the dangerous ones: both shells succeed and produce different answers.

### Reserved variable names

zsh reserves names that bash treats as ordinary, so a variable name that reads
perfectly well in bash can break or cause damage under zsh.

`status` is read-only in zsh — it is zsh's own alias for `$?`. Assigning to it
aborts the command outright. Use `rc` or `exit_code` when capturing an exit status.

`path` is worse, because it fails silently in the damaging direction: zsh ties it
to `PATH` as an array, so assigning to `path` **replaces the shell's PATH**. Never
use it as a general-purpose variable name; prefer `file_path`, `dir`, or `target`.

Avoid single lowercase names that shadow shell specials generally. Prefixed,
descriptive names cost nothing and sidestep the whole category.

`PIPESTATUS` under dash is the one case that fails loudly rather than silently. Do not take comfort in that — the zsh path is the one Kiro actually runs in, and there it returns an empty string with no error at all.

On this machine `/bin/sh` is dash, which makes it a genuine POSIX check rather than a lenient one. That is stricter than macOS, where `/bin/sh` is bash in POSIX mode and will accept bashisms that dash rejects.

## How Kiro Will Write Shell Commands

### Capturing exit codes

`PIPESTATUS` is the single most common portability trap, because it fails silently rather than erroring.

```sh
# Kiro will write:
mycommand > tmp/my-task/out.txt 2>&1
rc=$?
printf 'exit=%s\n' "$rc"
rg 'error' tmp/my-task/out.txt

# Not:
mycommand 2>&1 | head -20
echo "exit=${PIPESTATUS[0]}"   # empty string in zsh
```

If output must be both inspected and counted, write it to a file first and read the file twice. Never put a pipeline between the command and the exit code you care about.

Write that intermediate file into the repository's `tmp/` directory rather than `/tmp` — see `prefer-tmp.md` in this directory.

### Word splitting

This differs by default and is easy to miss, because the bash behavior is what most examples assume.

```sh
# Kiro will write:
for name in alpha beta gamma; do
  printf '%s\n' "$name"
done

# Not:
items="alpha beta gamma"
for name in $items; do        # bash splits into 3, zsh yields 1
  printf '%s\n' "$name"
done
```

When a list must be built dynamically, iterate over lines with `while read` rather than relying on splitting:

```sh
# Kiro will write:
rg --files -g '*.ts' > tmp/my-task/files.txt
while IFS= read -r file; do
  printf 'checking %s\n' "$file"
done < tmp/my-task/files.txt
```

### Tests and comparisons

```sh
# Kiro will write:
if [ "$count" -gt 0 ] && [ "$name" = "expected" ]; then
  printf 'match\n'
fi

# Not:
if [[ $count > 0 && $name == "expected" ]]; then   # > is redirection in [ ]
  echo "match"
fi
```

### Output

```sh
# Kiro will write:
printf 'name\tvalue\n'
printf 'no trailing newline'

# Not:
echo -e "name\tvalue"      # prints the literal -e on some shells
echo -n "no trailing newline"
```

### Loops and functions

Keep them separate. Nesting a loop inside a function, with commands that may return nonzero, produces different early-exit behavior across shells and is hard to debug.

```sh
# Kiro will write — flat, sequential, one concern per line:
pnpm add pkg@1.0.0 > /dev/null 2>&1
printf '1.0.0 -> %s errors\n' "$(count_errors)"
pnpm add pkg@2.0.0 > /dev/null 2>&1
printf '2.0.0 -> %s errors\n' "$(count_errors)"

# Not: a for loop wrapping a function wrapping a package install
```

When a command's failure is expected and acceptable, terminate the sequence with `true` so the overall exit code is predictable.

## macOS versus GNU Utility Differences

Shell syntax is only half the problem. macOS ships BSD userland; Linux ships GNU. These differ in ways that are not shell-dependent but break the same commands.

| Command | BSD (macOS) | GNU (Linux) | Portable approach |
|---|---|---|---|
| `sed -i` | requires an argument: `sed -i ''` | argument optional | write to a temp file and move it |
| `sed` labels, `t`, `b` | limited, errors on many scripts | full support | use `awk` instead |
| `grep -P` | unavailable | available | use `grep -E` |
| `wc -l` | pads output with spaces | no padding | pipe through `tr -d ' '` |
| `date` arithmetic | `-v` flags | `-d` flags | compute in Node or Python |
| `readlink -f` | missing on older macOS | available | use `cd ... && pwd` |
| `stat` | `-f` format | `-c` format | avoid, or branch on `uname` |

For anything involving multi-step text transformation, reach for `awk` or a real language rather than chaining `sed` expressions. `awk` is far more consistent across platforms than `sed`.

## What This Prevents

- **Silent wrong answers** from `PIPESTATUS` expanding to an empty string instead of an exit code
- **Off-by-one bugs** from array index base differing between bash and zsh
- **Loops that process one item instead of many** from word-splitting differences
- **Literal `-e` in output** from `echo` flag handling varying by shell and builtin
- **Scripts that work locally and fail in CI** from BSD-only or GNU-only utility flags
- **Unexplained early loop exits** from `set -e` and function return semantics differing

## Verification

When a command sequence matters, confirm it under both shells before relying on the result:

```sh
sh -c 'your command here'
bash -c 'your command here'
zsh -c 'your command here'
```

If all three agree, the command is safe. If `sh` fails but the others pass, the command depends on a bash/zsh extension and should be rewritten.

One caveat on macOS: `/bin/sh` is bash 3.2 running in POSIX mode, not dash. It is therefore a weaker portability check than the `/bin/sh` on a Debian-based CI image, and it will accept some bashisms that dash rejects. Treat a passing `sh -c` on macOS as necessary but not sufficient. When a command has to run in CI, verify it in the actual CI image or under a real dash.

This machine already has dash at `/bin/sh`, so `sh -c` here is the strict check rather than the lenient one.

## Customization

Adjust the utility table if the project targets a single platform. If every contributor and CI runner is on Linux with GNU coreutils, the BSD column can be dropped — but the zsh versus bash syntax rules still apply, since zsh remains the macOS default for local development.
