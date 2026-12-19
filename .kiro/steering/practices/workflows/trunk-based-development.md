---
title: Trunk-Based Development
description: Guides Kiro to send all spec work to main through a pull request, work on short-lived branches, open pull requests only with the user's agreement, and merge or enable auto-merge only when the user asks
category: workflows
tags: 
inclusion: always
applicableTo: 
version: 1.0.0
---

## Core Principle

**`main` is the trunk and it is always releasable. All spec work reaches it through a squash-merged pull request whose CI checks are green.** Spec work means the requirements, design, and tasks of a spec, and the code, tests, and documentation that its tasks produce. Other small changes may be pushed to `main` directly, but only when the maintainer chooses to. Work happens on short-lived branches that start from `main`, carry one task or a small group of tasks, and are deleted after the merge. An agent merges, or enables auto-merge, only when the user asks.

## RULES

You MUST follow these rules when you create branches, commits, and pull requests:

1. You MUST branch from an up-to-date `main` and name the branch `<type>/<slug>`, where `<type>` is `feat`, `fix`, `docs`, or `chore` and `<slug>` is lowercase and hyphenated.
1. You MAY put a Kiro task id in the slug, as in `feat/task-4-2-xtask-layering`.
1. You MUST send all spec work to `main` through a pull request, never by a direct push.
1. You MUST NOT push to `main` yourself, and MUST NOT force-push it, unless the user explicitly tells you to push that non-spec change. Only the maintainer decides that a change is small enough to skip a pull request.
1. You MUST keep a branch short-lived: one task or one small group of related tasks per branch and per pull request.
1. You MUST update the branch from `main` before opening the pull request and again when `main` moves, by rebasing it, and MUST NOT merge `main` into it.
1. You MUST write the pull request title in conventional commit form, as `git-commit-standards.md` describes, because the squash merge uses the title as the commit message on `main`.
1. You MUST open a pull request with `gh` only after the user agrees.
1. You MUST NOT merge a pull request, enable auto-merge on it, or approve it on your own initiative. You MAY do so only when the user asks (for example, "merge it if you can"), and then only after every CI check is green.
1. You MUST NOT ask for a merge until every CI check is green. A red check is fixed on the branch, not bypassed.
1. You MUST complete the pull request checklist below before you report a pull request as ready.
1. You MUST NOT change repository settings, including branch protection and the auto-merge setting. The user applies them by hand.
1. You MUST delete the branch after its pull request merges, locally and on the remote, unless the user asks you to keep it.
1. You MUST cut a release only from `main`, after the version bump has been merged, by pushing a `vMAJOR.MINOR.PATCH` tag, and only when the user asks.

## Branches

Use these prefixes. They match the commit types in `git-commit-standards.md`, so the branch name hints at the pull request title.

| Prefix | Use for | Example |
|---|---|---|
| `feat/` | New behavior | `feat/relay-listeners` |
| `fix/` | A bug fix | `fix/ca-key-mode-check` |
| `docs/` | Documentation and steering only | `docs/trunk-based-development` |
| `chore/` | Tooling, CI, dependencies | `chore/ci-pull-request-trigger` |

Rebase, then push with `--force-with-lease` on your own branch only. Never force-push `main`.

## Pull Request Checklist

Every pull request in this repository answers these items. Mark an item not applicable only when its trigger in the linked document does not occur.

- `README.md` matches the code, and each command added or changed was run (`readme-upkeep.md`).
- Steering documents are updated for any rule, term, crate, or setting the change touches (`crate-map.md`, `glossary.md`, `ca-and-configuration.md`).
- The spec status in `README.md` equals Current State in `spec-execution.md`.
- Task checkboxes in `tasks.md` are updated, a checked task is not edited, and work on a completed spec sits under "Amendments" (`spec-execution.md`).
- The version and `CHANGELOG.md` are bumped when the change is user-visible (`semantic-versioning-standards.md`).
- The `ci.yml` checks pass on all four runners: Linux x86_64, Linux aarch64, macOS x86_64, and macOS aarch64.

## Settings the User Applies by Hand

An agent MUST NOT change any repository setting, with `gh api`, the web interface, or any other means. It MAY report that a recommended one is missing.

Auto-merge is enabled in the repository. That allows a pull request to merge itself once its checks pass, but an agent enables it on a pull request only when the user asks.

Branch protection on `main` is optional. The maintainer may skip it, which is what allows a small non-spec change to be pushed directly. When the maintainer turns it on, these are the recommended settings for `main`:

- Require a pull request before merging.
- Require status checks to pass, naming the four `CI` jobs (`Linux x86_64`, `Linux aarch64`, `macOS x86_64`, `macOS aarch64`), and require the branch to be up to date.
- Require linear history.
- Allow squash merging only, with the pull request title as the commit message. Disable merge commits and rebase merging.
- Block force pushes and deletion of `main`.
- Do not allow bypass, so that the rules apply to administrators too. This conflicts with a direct push by the maintainer, so omit it when direct pushes are wanted.

Recommended for the repository:

- Automatically delete head branches after a pull request merges.

## Simple Examples

### Before/After: Starting work

```sh
# Before: spec work lands on main
git checkout main
git commit -am "update stuff"
git push origin main

# After: spec work goes on a short-lived branch from current main
git fetch origin
git switch -c feat/task-4-2-xtask-layering origin/main
```

### Before/After: Pull request title

```text
Before: "Task 4.2 done"
After:  "feat(xtask): check crate layering against the crate map"
```

The title becomes the squash commit on `main`, so it follows `git-commit-standards.md`.

### Before/After: Opening and merging

```text
Before: the agent runs `gh pr create`, then `gh pr merge --squash` when CI passes, unasked.
After:  the agent asks, "Open a pull request for feat/task-4-2-xtask-layering?" and runs
        `gh pr create` after the user agrees. It merges, or enables auto-merge, only when the
        user asks ("merge it if you can"), and only when the four runners are green. Otherwise
        the user merges.
```

### Before/After: Staying current

```sh
# Before: a merge commit from main pollutes the branch
git merge main

# After: a linear branch
git fetch origin
git rebase origin/main
git push --force-with-lease
```

### Before/After: A release

```text
Before: tag a feature branch, then bump the version.
After:  merge the version bump and CHANGELOG.md through a pull request, then, when the user asks,
        tag main as v0.2.0. release.yml requires the tag to equal the workspace version.
```

## Related Documents

- [Git Commit Standards](git-commit-standards.md) - The conventional commit form that pull request titles follow
- [Semantic Versioning Standards](semantic-versioning-standards.md) - The version bump that precedes a release tag
- [Tasks.md Structure](tasks-md-structure.md) - How tasks.md files are written
- [Development Guidelines](development-guidelines.md) - Gap analysis before a task is reported complete
- [README Upkeep](../../project/readme-upkeep.md) - The README item of the checklist
- [Spec Execution and Evolution](../../project/spec-execution.md) - Spec status, amendments, and task checkboxes
