# 0023 Engine Declarations Changed to Version Plus Labels and Annotations

Status: Accepted.

## Context

The capability declaration of the engine protocol is a set of fields on `GetCapabilitiesResponse`: an integer `protocol_version`, a capability enum, three boolean flags (`speech_level`, `supports_vocabulary`, `supports_candidate_depth`), and `engine_exclusive`. Every new capability requires a new field number, and changes to the Gateway, all backends, and the contract tests at the same time; a single integer version cannot express "the protocol has not changed, but there is one more optional capability"; and if the capability enum contains a value the Gateway does not recognize, the Gateway rejects that backend outright.

In addition, there was no way to confirm that a backend has the basic capabilities we need to probe and use without starting the Gateway. Contract tests were scattered across each backend's own `tests/contract.rs`, and commercial backends (which exist only on the local machine) had no common yardstick.

The product has not been formally released and there are no old backends or old Gateways that need compatibility, so the specification can be redefined directly this time.

## Decision

1. **The declaration becomes** `protocol{major, minor}`, `engine_id`, `engine_version`, `labels`, and `annotations`, copying the style of Kubernetes labels and annotations:
   keys are `prefix/name` (the prefix is required); values are strings; `pinshuo.dev` and `*.pinshuo.dev` are reserved for the project, and others use their own domains.
2. **Versions have two levels.** A different `major` means incompatible, and the Gateway does not route to it; `minor` is only recorded and does not take part in the decision. What can be used is determined by features, not by `minor`.
3. **Capabilities are all features.** Pinyin, voice, mutual exclusion, input level, vocabulary, and deeper reading are all annotations `feature.pinshuo.dev/<name>`, whose values are revision numbers (positive integers). The old `Capability` enum and the four boolean fields are deleted (their field numbers are not reserved, because the protocol is unpublished).
4. **Rules for reading a declaration:** unknown keys and unrecognized revision numbers are always ignored. To add a new feature, only one key needs to be registered, and old Gateways keep working.
5. **Rules for writing a declaration:** a declared feature must implement the corresponding RPC; an optional RPC that is not declared returns `UNIMPLEMENTED`; features can have dependencies (for example, `exclusive` requires both pinyin and voice to be declared).
   The normative text is in `protocol/engine/features.md`, and the feature registry is there too.
6. **The construction, reading, and checking of declarations live in `pinshuo-proto`** (`GetCapabilitiesResponse::new/with_*/feature_enabled/validate`), shared by backends, the Gateway, and the probe tool, so that no one assembles keys by hand.
7. **A new probe tool, `tools/pinshuo-probe`** (Rust, library plus command line): connects to any backend and checks the declaration itself, health, and behavior (pinyin, the voice state machine, mutual exclusion) according to the declaration. It supports `--require` to assert expected features, `--expect-candidate` for content checks, JSON output, and exit codes, and by default prints no text content.
   Commercial backends run locally and are not part of CI.

## Consequences

- Given up:
  - Declaring features one by one with strongly typed messages. String keys and values lose compile-time checking, which `validate()` and the probe tool make up for.
  - Any transitional code for compatibility with old declarations. Nothing has been released, so there is no need.
- Costs:
  - Feature values are strings; the meaning of each feature's revision number must be written into `features.md` by hand, and does not change automatically with `.proto`.
  - The frozen manifest of `GetCapabilitiesResponse` in `FROZEN_FIELDS` was rewritten once (a one-time reset while unpublished); from now on it remains "only add, never change."
- Later:
  - To restrict a backend to having certain features (for example, a privacy mode that allows only local backends), backends can be selected in the Gateway configuration by label. The label specification is already in place, but this was not implemented.
  - The parts of each backend's `tests/contract.rs` that duplicate the declaration and the state machine can gradually be replaced with calls to the `pinshuo-probe` library.
