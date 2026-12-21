# MITM Logger documentation

These documents explain how the parts of MITM Logger work. The [README](../README.md) tells an operator how to build and run what exists. These documents go further: they describe each major concept, and they say which parts are built, which are designed and not built, and which are planned.

Every document opens with a status block. The three states mean:

- **Built**: the code does this today, and the document was checked against it.
- **Designed, not built**: a `design.md` under `.kiro/specs/` describes it and no code does. The design may change before it is built.
- **Planned**: a spec's requirements name it and no design exists yet.

The terms (Interceptor, Spool, Batch_File, and the rest) are defined in [glossary.md](../.kiro/steering/project/glossary.md). The rules for keeping these documents current are in [docs-upkeep.md](../.kiro/steering/project/docs-upkeep.md).

## Documents

| Document | Concept | State |
|---|---|---|
| [architecture.md](architecture.md) | System overview, layers, and how a connection flows from relay to capture to spool | Mixed |
| [interception.md](interception.md) | Listeners, Target identification, host filtering, TLS interception, the byte-exact relay and the tap | Designed, not built |
| [spooling.md](spooling.md) | The Spool layout, batching, atomic landing, Time_Buckets, the journal, how a Consumer knows a journal is final, a logrotate example, Payload_Files, durability, the Consumer contract | Built; no Record source yet |
| [record-format.md](record-format.md) | The YAML Batch_File and Element schema, for authors of a Consumer | Built; real captures planned |
| [configuration.md](configuration.md) | The Config_File, settings and their precedence, validation, exit statuses, logging | Built |
| [certificate-authority.md](certificate-authority.md) | Creating, loading, exporting, and trusting the root CA | Built, with leaf issuance planned |
| [wire-parsing.md](wire-parsing.md) | The Passive_Parser contract in plain language and the HTTP/1.x parser | Built |
| [development.md](development.md) | Workflow, testing layers, fuzzing, and CI | Built |

## Reading order

1. [architecture.md](architecture.md) for the whole picture.
2. [configuration.md](configuration.md) and [certificate-authority.md](certificate-authority.md) for what runs today.
3. [wire-parsing.md](wire-parsing.md) for the one protocol handler that exists.
4. [spooling.md](spooling.md) and [record-format.md](record-format.md) for the Spool that is built, and [interception.md](interception.md) for the designed relay.
5. [development.md](development.md) before contributing.

## Specs

The work is split into seven specs under `.kiro/specs/mitm-logger-<name>`. Their order and state are in [spec-execution.md](../.kiro/steering/project/spec-execution.md), and the purpose of each is in [overview.md](../.kiro/steering/project/overview.md).
