# 0052 Backend login state: a backend reports "login required" through the health check; logging in itself stays outside the protocol

Status: Proposed (2026-12-18). Extends ADR 0001 (the engine protocol) and ADR 0026 (health and resource reporting). Does not overturn them.

## Context

Some upstream engines (the commercial input methods that are integrated as private backends) behave differently depending on whether the user has logged in to the vendor's account: cloud candidates, cloud lexicon sync, and possibly speech recognition. Today Pinshuo has no notion of this:

- The login state lives only inside the engine's own data (for a Wine-based engine, inside its Wine prefix). A person logs in by hand, once, in that prefix.
- Gateway, the settings panel and the tray panel cannot tell "not logged in" from "broken". The only reasons a backend can report are `STARTING`, `RESTARTING`, `FAILED`, `DEPENDENCY_MISSING`, `SLOW_RESPONSE` and `OTHER`.
- A failure caused by a missing login looks like a failure of the engine, and the user does not know what to do.

What we do **not** want: Pinshuo storing, forwarding or filling in vendor credentials; a Pinshuo account system; remote control of a login window through the Gateway.

## Decision

1. **Login is the backend's own observed state, not a Pinshuo concept.** A backend that has a login notion reads its own state (how is decided by each backend, in the private repository) and reports it through `GetHealth`. Gateway never sees an account name, an account id, a token or a password. Backends must not put any of them in `detail`, in logs, or in any response.
2. **Two new health reasons (appended, no renumbering).** In `protocol/engine/engine.proto`:
   - `HEALTH_REASON_LOGIN_REQUIRED = 8`: the engine works only partly or not at all until the user logs in.
   - `HEALTH_REASON_LOGIN_EXPIRED = 9`: the user was logged in before and the engine now reports the session as invalid.
   The backend picks the state that matches reality: `DEGRADED` when it can still serve some capabilities (for example local pinyin), `UNAVAILABLE` when it cannot serve any. `detail` says in one short sentence what is limited, without account data.
3. **A new feature `login`** (`feature.pinshuo.dev/login`, revision 1, no new rpc): the backend has a login notion and may report the two reasons above. A backend that does not declare it is never shown a login hint. `protocol.minor` goes from 4 to 5 (recording only, not a compatibility check, as in `features.md`).
4. **The client protocol follows.** In `protocol/client/client.proto`, `StatusReason` gets `STATUS_REASON_LOGIN_REQUIRED = 10` and `STATUS_REASON_LOGIN_EXPIRED = 11` (`OTHER = 9` stays). Gateway's `reason_of` maps the two engine reasons one to one; old clients that do not know the new values already fall back to "other" (proto3 enums are open). The settings panel and the tray panel show "需要登录" and "登录已过期" and point to the backend's login command (item 6).
5. **The container health check must not turn a missing login into a restart loop.** `tools/pinshuo-healthcheck` treats `DEGRADED` as healthy; it must also treat `UNAVAILABLE` with `LOGIN_REQUIRED` or `LOGIN_EXPIRED` as healthy, in the same way it already treats `UNAVAILABLE` with `DEPENDENCY_MISSING`: a restart cannot fix it, and `--health-on-failure restart` would loop. The status stays visible in Gateway and in the panels. The private repository's copy (`backends/healthcheck`) is changed in step.
6. **Logging in is an action outside the protocol.** Each backend ships a command-line tool on the host (in the private repository) that: stops the backend container, makes a backup of the engine's data, opens the vendor's own login window in a visible session for the user to operate, and reads the resulting state with the same detector the backend uses. Gateway and the panels never start it; they only show the state and the command to run. Remote login windows served through the Gateway are a possible later step with their own decision (they need authentication in front of them), and are not part of this one.
7. **Nothing about a vendor goes into this repository.** Only the generic enum values, the feature, the display strings and the health-check rule. How each backend detects its login state, and its login tool, live in `pinshuo-ime-adapters`.

## Consequences

- Users see "login required" instead of a vague failure, and the container is not restarted for it.
- One more pair of values in two enums and one more feature: existing backends are unaffected (they never report the new reasons); the fake backend gets a test double that reports them, so Gateway and the panels can be tested without a real engine.
- Gateway mapping, health-check rule, panel strings and the contract test (`engine_contract.rs`) must change together; `protocol/engine/README.md` and `features.md` are updated with them.
- Not solved here: how a given vendor's "expired" shows up (each backend decides, and may report only `LOGIN_REQUIRED` until it has evidence); whether logging in sends data to the vendor that cannot be taken back (the backend's own decision must say so before its tool is used).
