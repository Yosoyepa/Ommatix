# Diagrams

[All documentation](../README.md) · [Architecture](../architecture/overview.md) · [Arquitectura](../architecture/overview.es.md)

All diagrams are [Mermaid](https://mermaid.js.org) inside Markdown, so GitHub renders them and
diffs stay reviewable. Labels are in English and captions are bilingual. The first four are
the thesis views of [`docs/thesis/diagramas/`](../thesis/diagramas/README.md), whose Spanish
sources stay canonical. The last two are historical: the hexagon shows how ADR-0014 laid those
components out in crates at S2b, and the engine view shows the code at S2b. These views show what the executable does: one
agent over stdio. The Spanish sources of the context, components and action views also show the
broker of the proposed [ADR-0039](../adr/0039-several-agents-through-one-engine-with-an-input-lease.md),
which exists in `ommatix-adapter-mcp` and which the executable serves only behind the pipe
switch of the proposed [ADR-0043](../adr/0043-local-named-pipe-transport-for-several-clients.md) (Windows, `broker-pipe`, `[mcp] transport = "pipe"`).

| Diagram | Shows |
|---|---|
| [context.md](context.md) | System context: operator, local policy, agent, engine, desktop |
| [components.md](components.md) | The engine's components, from capture to effect verification |
| [action-sequence.md](action-sequence.md) | `observe_screen` followed by `execute_action`, with its three outcomes |
| [snapshot-state.md](snapshot-state.md) | Lifecycle of the published snapshot, including the degraded state |
| [hexagon.md](hexagon.md) | Crates, ports and allowed dependencies at S2b (historical) |
| [engine.md](engine.md) | What the `Engine` did at S2b for `observe_screen` and `execute_action`, port by port (historical) |
