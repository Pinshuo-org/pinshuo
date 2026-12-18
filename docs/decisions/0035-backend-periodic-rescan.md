# 0035 Periodic backend rescan: registration only grows, and the engine lists are generated from registrations

Status: Accepted (2026-12-14). Partly supersedes the "scans only once at startup" consequence in ADR 0029 (that item no longer holds); the rest of ADR 0029 is unchanged. Supplements ADR 0023 (engine declarations) with its priority parameter.

## Context

ADR 0029 made the Gateway scan the `gateway.discover` directory at startup, register backends automatically, and generate `speech_engines` and `pinyin_engines`. But the scan happened only once, and the generated lists were written into the expanded configuration at startup and never changed afterwards.

In a real startup, the Gateway scans about 0.5 seconds after launch, while the Sogou container becomes ready about 30 seconds later. Sogou, Baidu, QQ pinyin, and WeChat IME therefore did not appear in any list until the Gateway was restarted. Starting a new backend container also required restarting the Gateway. The lists should follow the backends that are actually connected, not the ones that happened to be ready during the two seconds of the scan.

## Decision

1. **Periodic rescanning.** A new `gateway.discover_interval_ms`, default 5000 ms; writing `0` turns periodic rescanning off. The upper limit is the same as for other duration settings (3600000 ms). It takes effect only when `gateway.discover` is written. The directory is scanned once at startup; after each scan finishes, the Gateway waits `discover_interval_ms` before scanning again, so scans never overlap. A newly appearing `<id>.sock` is probed; if it answers, it is registered and a supervision task is started; if it does not answer, it is retried next time. The log writes one line only when the state changes, not each time.
2. **Registrations only grow.** The same id is registered once, is never removed from the registration table, and never changes position. When a socket disappears, the backend stays registered and is shown as unavailable; when the socket comes back, it recovers automatically. If a hand-written `[[backend]]` has the same id as a socket, the hand-written one wins and that socket is not registered. Existing backend indices do not change, and established connections and handles stay valid.
3. **Lists are generated from the registrations, dynamically.** When `speech_engines` and `pinyin_engines` are not written and `discover` is on, the lists are derived from the current registration table: backends that declare the capability are ordered by their declared priority (default 100), with ties broken alphabetically by id. The result depends only on what has been registered, not on the order in which backends arrive. Lists are no longer written into the expanded configuration; they are computed each time they are read.
4. **A written list is the escape hatch.** If `gateway.toml` writes `speech_engines` or `pinyin_engines`, the written list is used and later registrations do not change it. To keep the fixed behaviour from before ADR 0029, write the lists.
5. **In-progress sessions are not affected.** Each pinyin composition and each speech press reads the list only once, when it starts; later registrations affect only sessions that start afterwards.

## Consequences

- **Priority decides the preferred engine.** Changing a backend's priority changes the preferred engine order: the first pinyin entry anchors the preferred choice, and the first speech entry is the one selected automatically when the countdown ends. A high-priority backend that arrives late also changes the preferred engine. This is intentional: the order is decided by the backend's declaration. To fix the order, write the list in the configuration.
- Adding a backend still just means starting a container and putting its socket in the directory; no Gateway configuration change and no restart is needed. It appears in the list at the next scan (at most `discover_interval_ms` later).
- A configuration that already had `discover` gets periodic rescanning on by default (5000 ms) after the upgrade. To keep the old behaviour, write `discover_interval_ms = 0`.
- Each scan makes one extra refused connection for every stale socket file. At the default of 5 seconds the cost is small. Polling was chosen over inotify because the directory is a shared directory mounted from the host into the container, and inotify is unreliable on such mounts.
- The rest of ADR 0029 still applies: registration from declarations, the source of priorities, the override rule for `[[backend]]`, and scanning Unix sockets only.
- Approaches not taken: removing vanished sockets from the registration table (it would change indices and in-progress connections; left for later); watching the directory with inotify; scanning TCP backends (there is nothing to scan, so they stay hand-written).
- Known risk: a backend that declares a capability but is slow or unstable will enter the automatic list and lower the status of the multi-engine setup. This is the same as for backends in hand-written lists, and the existing degradation and elimination mechanisms handle it; no new mechanism was added.
