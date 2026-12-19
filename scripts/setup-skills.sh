#!/usr/bin/env bash
# ---
# name: setup-skills
# description: >
#   Installs skills.sh skills targeting the claude-code agent.
#   Skills extend agent capabilities with domain-specific knowledge and patterns.
#   Run during project onboarding or after adding new skill entries.
# usage: ./scripts/setup-skills.sh
# requires:
#   - node
#   - npx
# ---

set -exu -o pipefail

REPO_DIR="$(git rev-parse --show-toplevel)"
cd "${REPO_DIR}"

# Installs one or more skills from a single skills.sh marketplace repo.
# Usage: add_skills <repo> <skill> [<skill> ...]
# Each skill is installed separately via `npx skills add` with a shared repo and agent target.
add_skills() {
    local repo="$1"
    shift
    for skill in "$@"; do
        npx skills add "$repo" --agent kiro-cli --skill "$skill" --copy --yes
    done
}

# Backend architecture — applied implementation
# Implement proven backend architecture patterns including Clean Architecture, Hexagonal Architecture (ports and
# adapters), and Domain-Driven Design. Covers layered structure with clear dependency rules, aggregate boundaries,
# value objects, domain events, and bounded contexts. Use when designing a new microservice, refactoring a
# monolith to use bounded contexts, implementing hexagonal or onion patterns, or debugging dependency cycles
# between application layers. The hallmark of correct application: every use case runs in a plain unit test with
# no running database, no Docker, and no network.
#
# npx skills add https://github.com/wshobson/agents --skill architecture-patterns
add_skills wshobson/agents \
    architecture-patterns

add_skills llm-coding/semantic-anchors \
    arc42-documentation

add_skills github/awesome-copilot \
    gh-cli