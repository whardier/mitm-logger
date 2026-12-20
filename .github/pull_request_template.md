<!--
The pull request title becomes the squash commit on main, so write it in conventional
commit form, for example: feat(xtask): check crate layering against the crate map
See .kiro/steering/practices/workflows/trunk-based-development.md
-->

## Summary

<!-- What changes and why, in a few sentences. -->

## Related task / spec

<!-- For example: mitm-logger-foundation task A3.2 -->

## Checklist

Mark an item not applicable only when its trigger in the linked document does not occur.

- [ ] `README.md` matches the code, and each command added or changed was run ([readme-upkeep.md](../.kiro/steering/project/readme-upkeep.md)).
- [ ] The concept documents in `docs/` match the code, and each example added or changed was run ([docs-upkeep.md](../.kiro/steering/project/docs-upkeep.md)).
- [ ] Steering documents are updated for any rule, term, crate, or setting the change touches (`crate-map.md`, `glossary.md`, `ca-and-configuration.md`).
- [ ] The spec status in `README.md` equals Current State in `spec-execution.md`.
- [ ] Task checkboxes in `tasks.md` are updated, a checked task is not edited, and work on a completed spec sits under "Amendments" ([spec-execution.md](../.kiro/steering/project/spec-execution.md)).
- [ ] The version and `CHANGELOG.md` are bumped when the change is user-visible (`semantic-versioning-standards.md`).
- [ ] The `ci.yml` checks pass on all four runners: Linux x86_64, Linux aarch64, macOS x86_64, and macOS aarch64.
