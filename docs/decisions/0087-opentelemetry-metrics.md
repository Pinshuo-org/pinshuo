# 0087 Gateway metrics over OpenTelemetry

Status: Proposed (2026-12-30).

## Context

The Gateway already measures every backend call (ADR 0034), but only the last 30 seconds are visible, in the status panel. The owner wants history in their OpenObserve instance.

## Decision

1. The Gateway exports metrics with the OpenTelemetry SDK, using OTLP over HTTP. Backends are not changed; the Gateway sees every call, including those to the commercial backends.
2. The export is off until a destination is configured. The settings `otel-endpoint` and `otel-headers` (settings page, `pinshuo config`) win over `OTEL_EXPORTER_OTLP_ENDPOINT` and the header variables; `otel-enabled = off` turns it off. The Gateway reads them again every ten seconds. The other standard `OTEL_*` variables apply.
3. Three histograms, in seconds: `pinshuo.backend.call.duration` (`backend`, `outcome`, `keystroke`), `pinshuo.speech.audio.duration` and `pinshuo.speech.final_wait.duration` (`backend`).
4. No pinyin, recognized text, audio or vocabulary leaves the process.
5. No traces or logs for now. A span for every keystroke would be mostly noise, and logs can be collected from the container runtime without code.

## Consequences

- The exporter speaks plain HTTP only. An HTTPS endpoint needs a collector in between.
- An unreachable endpoint or a rejected credential does not affect input, and nothing is logged about it. Check that data arrives after configuring.
- Vendored source packages grow by the SDK and its HTTP client.
