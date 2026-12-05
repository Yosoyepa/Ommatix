# Hexagonal architecture at S2b / Arquitectura hexagonal en S2b

[Diagrams](README.md) · [Architecture](../architecture/overview.md) · [Arquitectura](../architecture/overview.es.md)

> [!NOTE]
> A historical view: the crates as they were at S2b. It does not show what came after, such as the
> accessibility adapter and the Windows adapters; the present state is in the
> [architecture overview](../architecture/overview.md#where-the-code-is-today).
>
> Vista histórica: los crates tal como estaban en S2b. No muestra lo posterior, como el adaptador de
> accesibilidad y los adaptadores de Windows; el estado presente está en la
> [visión general](../architecture/overview.es.md#dónde-está-el-código-hoy).

*Crate layout from ADR-0014, as of S2b. Arrows point in the direction of the code
dependency; nothing points out of the domain.*
*Disposición en crates según ADR-0014, a partir de S2b. Las flechas indican la dirección de
la dependencia; nada sale del dominio.*

*`ommatix-adapter-mcp` also holds the broker of the proposed ADR-0039 (several agents, one input
lease). The composition root constructs it only on Windows, in a build with `broker-pipe` and
with `[mcp] transport = "pipe"` (proposed ADR-0043), and serves it over a local named pipe;
otherwise only tests do, the crate's own and the acceptance suite's scenarios BDD-63 to
BDD-71.*
*`ommatix-adapter-mcp` contiene también el intermediario de la propuesta ADR-0039 (varios
agentes, un arrendamiento de entrada). La raíz de composición lo construye sólo en Windows, en
un binario con `broker-pipe` y con `[mcp] transport = "pipe"` (propuesta ADR-0043), y lo sirve
por un tubo con nombre local; si no, sólo lo hacen las pruebas, las del propio crate y los
escenarios BDD-63 a BDD-71 de la suite de aceptación.*

```mermaid
flowchart TB
    subgraph app["ommatix (src/app): composition root and CLI"]
      direction TB
      subgraph driving["Driving adapter"]
        mcp["ommatix-adapter-mcp<br/>MCP 2026-07-28 (+ opt-in 2025-11-25) · rmcp wire types<br/>bounded message loop · wire DTOs · tools"]
      end
      subgraph core["Core"]
        appl["ommatix-application<br/>Engine: observe_screen · execute_action · get_engine_metrics<br/>(observation coordinator · policy and action gate · effect verifier)<br/>ports: FrameCapturer, VisionDetector, TextRecognizer,<br/>OsActuator, Clock, PolicyStore"]
        dom["ommatix-domain<br/>Tiles and regions (Alg. 1) · Spatial fusion (Alg. 2)<br/>Icon descriptor (Alg. 3A) · Temporal registry (Alg. 3B) · Snapshots"]
      end
      subgraph driven["Driven adapters"]
        cap["ommatix-adapter-capture<br/>scripted · PNG frames · screen (xcap)<br/>DXGI in S3"]
        vis["ommatix-adapter-vision<br/>flat-region detector · no OCR<br/>ONNX Runtime models in S3"]
        inp["ommatix-adapter-input<br/>dry run · native (enigo)<br/>SendInput in S3"]
        sim["ommatix-adapter-sim<br/>simulated and fixture desktops"]
      end
    end
    mcp --> appl
    appl --> dom
    cap -->|implements FrameCapturer| appl
    vis -->|implements VisionDetector, TextRecognizer| appl
    inp -->|implements OsActuator| appl
    sim -->|implements FrameCapturer, VisionDetector,<br/>TextRecognizer, OsActuator| appl
    cap --> dom
    vis --> dom
    inp --> dom
    sim --> dom
```

`app` reads the configuration (shaped like `docs/thesis/plantillas/configuracion_mvp.toml`),
provides the `Clock` and the `PolicyStore`, picks the adapters and builds the `Engine`. The
bootstrap ports `FrameSource`, `ElementDetector` and `InputController` are gone. The Windows
adapters (DXGI, ONNX Runtime, `SendInput`) replace these driven adapters in S3.

`app` lee la configuración (con la forma de `docs/thesis/plantillas/configuracion_mvp.toml`),
aporta el `Clock` y el `PolicyStore`, elige los adaptadores y construye el `Engine`. Los puertos
del arranque `FrameSource`, `ElementDetector` e `InputController` ya no existen. Los
adaptadores de Windows (DXGI, ONNX Runtime, `SendInput`) reemplazan en S3 a estos adaptadores
conducidos.
