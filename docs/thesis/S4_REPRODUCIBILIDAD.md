# REL-01: reproducibilidad de las comprobaciones (RNF-08)

**Fecha:** 14 de octubre de 2026 (`CHANGELOG.md`, 1.0.35). **Alcance:** qué se congela para que otra persona repita las comprobaciones del repositorio y obtenga lo mismo, dónde está cada dato y qué falta. Este documento no cierra RNF-08. La casilla de la Definition of Done que le corresponde (capítulo 06 §6.7: «Lockfiles, hashes, licencias, instalación, rollback y límites de compatibilidad están documentados») se marca desde el 15 de octubre de 2026 (CHANGELOG 1.0.52), porque esa documentación existe; no prueba que la instalación y el rollback funcionen. Falta ejecutarlos en una máquina limpia, y el corpus de aceptación pasa al próximo corte (§6).

Cada afirmación de las tablas la comprueba una prueba de Rust (`src/acceptance/tests/repository.rs`, funciones `rel_01_*`) o el script `tools/repro/environment.py`; lo que sólo describe, lo dice.

## 1. Qué se congela

| Qué | Dónde | Cómo se comprueba |
|---|---|---|
| Código | el commit del PR; el registro de cada medición lleva su `commit` y si el árbol estaba limpio | `tools/repro/environment.py` (`commit`, `tree_clean`) y el informe de `core_latency` |
| Dependencias de Rust | `Cargo.lock` (raíz), `tools/s4/testapp/Cargo.lock`, `tools/s4/testeditor/Cargo.lock`; ninguno está en `.gitignore` | `rel_01_the_lockfiles_are_committed_and_current`: existen, no se ignoran y `cargo metadata --locked --offline` resuelve el espacio de trabajo sin modificar `Cargo.lock` |
| Toolchain | `rust-toolchain.toml`: la versión exacta `1.99.0` (antes `stable`), con `rustfmt` y `clippy`; la CI instala esa misma versión | `rel_01_the_toolchain_is_pinned_to_one_release`: versión de tres números, no menor que `rust-version` del espacio de trabajo |
| Python de las comprobaciones | `docs/thesis/requirements-validacion.txt`: `jsonschema==4.26.0`; el oráculo sólo usa la biblioteca estándar | `rel_01_the_python_checks_are_pinned` |
| Modelos y runtimes | `docs/thesis/plantillas/model_manifest.s0.json` y `model_manifest.rnf05.json`; las configuraciones del operador `tools/s0/ommatix.s0.toml`, `ommatix.s0.directml.toml` y `ommatix.rnf05.directml.toml` fijan los SHA-256 de los manifiestos, de ONNX Runtime y de DirectML; los pesos los fija cada manifiesto | `rel_01_every_pinned_digest_is_listed_with_its_provenance` (cada digest fijado está en [`S0_RESULTADOS.md`](S0_RESULTADOS.md) §2 con su origen, y cada manifiesto fijado es el que el repositorio distribuye) y `sec_06_*` (el motor rechaza cualquier archivo que no coincida) |
| Licencias de los pesos | el campo `license` de cada manifiesto, y la tabla de [`S0_RESULTADOS.md`](S0_RESULTADOS.md) §2 | `sec_06_the_shipped_manifests_record_origin_digest_and_licence` |
| Licencias de las dependencias | §3 de este documento | `rel_01_every_dependency_has_a_licence_and_none_is_copyleft` |
| Hardware y software de las mediciones | `docs/thesis/plantillas/hardware_profile.s0.json` (formato de `hardware_profile.json`, completo) y el registro de cada medición | `rel_01_the_hardware_of_the_measurements_is_recorded` y `tools/repro/environment.py` |
| Corpus | §5 | descripción; no hay corpus de aceptación todavía |

## 2. Artefactos fijados, comprobados en la máquina de referencia

Con `python tools/repro/environment.py` (sólo lectura, sin red), el 14 de octubre de 2026, sobre `%LOCALAPPDATA%\Ommatix`, **los 11 archivos que fijan las tres configuraciones de `tools/s0/` tienen el digest fijado**: los tres manifiestos, los dos pesos (`icon_detect_v3.onnx`, `icon_detect_v3_fp16.onnx`; cada manifiesto declara los suyos y coinciden), ONNX Runtime 1.28.0 (CPU), ONNX Runtime 1.24.4 con DirectML y `DirectML.dll` 1.15.4. Ningún mensaje de error ni el informe imprimen contenido de un archivo. El registro de esa comprobación, con el commit, el toolchain, los digests de los tres `Cargo.lock` y la máquina, es `plantillas/environment.rel01.json`.

**Lo que el digest de un `.onnx` exportado verifica (20 de octubre de 2026, §7).** El digest fijado de `icon_detect_v3.onnx` verifica **el archivo que el operador carga**. No es una promesa de que `tools/s0/export_omniparser_v3.py` lo reproduzca byte a byte en otra máquina: en una máquina limpia, con el entorno de exportación completo fijado, la exportación salió con otro SHA-256 y los mismos números dentro de las tolerancias del propio script. La exportación se verifica numéricamente (las comprobaciones del script); los bytes se verifican con el digest. La decisión de cómo obtener el archivo fijado en una máquina limpia está abierta ([`S4_SESIONES_PENDIENTES.md`](S4_SESIONES_PENDIENTES.md) §A.1).

Las pruebas `sec_06_*` hacen lo contrario con archivos temporales falsos, nunca con los pesos reales: un bit cambiado, un archivo truncado, ampliado, vacío o sustituido por otro, un manifiesto editado después de fijarlo, un runtime parcheado y un archivo de prototipos de íconos con una línea añadida se rechazan antes de cargar nada.

## 3. Licencias del grafo de dependencias

`cargo metadata --locked` lista 248 paquetes para todas las plataformas, con las funciones por defecto: los 10 del espacio de trabajo (`MIT OR Apache-2.0`, más abajo) y **238 de terceros**. Todos los de terceros declaran licencia; ninguno es copyleft fuerte. Las expresiones distintas y cuántos paquetes tiene cada una:

| Expresión | Paquetes |
|---|---|
| `MIT OR Apache-2.0` | 129 |
| `MIT` | 43 |
| `Unicode-3.0` | 18 |
| `Apache-2.0 OR MIT` | 12 |
| `Unlicense OR MIT` | 7 |
| `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | 4 |
| `MIT/Apache-2.0` | 3 |
| `BlueOak-1.0.0` | 3 |
| `Zlib OR Apache-2.0 OR MIT` | 2 |
| `Zlib` | 2 |
| `MIT OR Zlib OR Apache-2.0` | 2 |
| `BSD-3-Clause OR Apache-2.0` | 2 |
| `Apache-2.0` | 2 |
| `Unlicense/MIT` | 2 |
| `BSD-2-Clause OR Apache-2.0 OR MIT` | 2 |
| `0BSD OR MIT OR Apache-2.0` | 1 |
| `MIT-0` | 1 |
| `Apache-2.0/MIT` | 1 |
| `MIT OR Apache-2.0 OR LGPL-2.1-or-later` | 1 |
| `(MIT OR Apache-2.0) AND Unicode-3.0` | 1 |

El paquete con `LGPL-2.1-or-later` la ofrece como alternativa (`OR`): se usa bajo MIT.

**Con la función `broker-pipe`** (el tubo con nombre de Windows de ADR-0043, propuesto; desactivada por defecto y solo en Windows) entran tres paquetes más en `Cargo.lock`, que la lista anterior no cuenta porque no están en el grafo por defecto: `interprocess` 2.4.9 (`0BSD OR Apache-2.0`), `doctest-file` 1.1.1 y `recvmsg` 1.0.0 (`0BSD`). Ninguno es copyleft. `widestring` 1.2.1 (`MIT OR Apache-2.0`) ya estaba en `Cargo.lock` con la misma versión. El ejecutable, con la misma función y sólo en Windows, depende además de `winapi-util` 0.1.11 (`Unlicense OR MIT`, expresión ya listada arriba), para saber de qué tipo es un manejador abierto y leer los archivos del operador sólo de archivos de disco; ya estaba en `Cargo.lock` por las herramientas de desarrollo, con su `windows-sys` 0.61.2, así que no entra ningún paquete nuevo, pero sí una crate nueva en el grafo que se distribuye con la función.

**Licencias propias.** El código del repositorio (los crates, `tools/` y las aplicaciones de prueba de `tools/s4`) es `MIT OR Apache-2.0`: `Cargo.toml` y los manifiestos de `tools/s4/testapp` y `tools/s4/testeditor` lo declaran, y los textos están en [`LICENSE-MIT`](../../LICENSE-MIT) y [`LICENSE-APACHE`](../../LICENSE-APACHE). Los documentos (el dossier, `docs/` y los README) son CC BY 4.0 ([`LICENSE-DOCS`](../../LICENSE-DOCS)). Lo decidió el responsable el 15 de octubre de 2026.

**Terceros que no son del proyecto y nunca se versionan.** Ninguno de estos archivos está en el repositorio ni aparece en su historia (`git log --all` no contiene ningún `.onnx`, `.pt`, `.dll` ni `.zip`), y `.gitignore` los excluye. Viven fuera del repositorio, bajo `%LOCALAPPDATA%\Ommatix`, con su SHA-256 fijado en la configuración del operador y en el manifiesto:

- Pesos del detector `icon_detect_v3` (OmniParser v3): MIT según su ficha; el `LICENSE` del modelo es el texto MIT de Microsoft Corporation ([`S0_RESULTADOS.md`](S0_RESULTADOS.md) §2).
- ONNX Runtime 1.28.0 (CPU) y 1.24.4 (DirectML): MIT.
- `DirectML.dll` 1.15.4: términos de licencia de software de Microsoft para DirectML (`LICENSE.txt` del paquete). No es MIT, y el repositorio no la incluye ni la redistribuye.
- Pesos `icon_detect` AGPL-3.0 (YOLOv8): no se descargaron ni se usan.

Si cambia el grafo, la prueba falla hasta que esta tabla lo recoja.

## 4. Cómo repetir las comprobaciones

Desde la raíz del repositorio, con el toolchain de `rust-toolchain.toml` (`rustup` lo instala solo):

```bash
cargo fetch --locked
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
python -m unittest discover -s tools/repro -p "test_*.py"
python tools/repro/environment.py --out environment.json
```

`cargo fetch --locked` va antes de `cargo test` en una máquina que sólo ha compilado: dos pruebas REL-01 ejecutan `cargo metadata --locked --offline`, que necesita los crates de todos los destinos de `Cargo.lock` y `cargo build` sólo descarga los del destino de la máquina. Sin él esas dos pruebas fallan (con un mensaje que nombra esta orden; la prueba nunca descarga) y `cargo test` no corre las suites siguientes. La CI ejecuta `cargo fetch --locked` antes de compilar (trabajo `check` de `ci.yml`, desde 1.0.114), así que no reproduce el orden de una máquina que sólo ha compilado: ese orden lo sostienen esta guía y el mensaje de las dos pruebas (§7).

`environment.py` registra también, desde 1.0.118, el triple de Rust de la máquina (`rustc_host`: `x86_64-pc-windows-msvc` por la ruta de esta guía, `x86_64-pc-windows-gnu` si se compiló con el toolchain GNU) y, en Windows, el estado del control inteligente de aplicaciones (`machine.smart_app_control`: `on`, `off`, `evaluation`, `not_reported` o `unknown`, nunca `off` por omisión). Con `on`, Windows puede negarse a ejecutar un binario compilado en la máquina ([S4_INSTALACION_Y_REVERSION.md](S4_INSTALACION_Y_REVERSION.md) §10 y [S4_SESIONES_PENDIENTES.md](S4_SESIONES_PENDIENTES.md) §A.2).

Desde `docs/thesis/` (necesita `pip install -r requirements-validacion.txt`):

```bash
python referencia_ejecutable/run_tests.py
python validar_paquete.py
```

Medición de PERF-01 (compilación `release`; no abre la pantalla ni envía entrada; tarda unos dos minutos de un solo hilo):

```bash
cargo run --release -p ommatix-acceptance --example core_latency -- --out perf01.json
```

El informe `perf01.json` nombra la compilación, la máquina, el commit y los argumentos. Sus cifras, tal como se midieron, están en [`S0_RESULTADOS.md`](S0_RESULTADOS.md) §11 y el informe de esa corrida es `plantillas/perf01_core_latency.s0.json`. En una máquina distinta las cifras cambian; la prueba que fija las reglas del método es `perf_01_*` en `src/acceptance/examples/core_latency.rs`, que corre con `cargo test`.

## 5. Corpus

| Corpus | Qué es | Cómo se reproduce |
|---|---|---|
| Escritorio simulado | `SimulatedDesktop` y `FixtureDesktop` (`src/adapters/sim`), determinista; `ommatix_adapter_sim::scripted_session(theme)` | `cargo run -- demo`; mismas entradas, mismos elementos, IDs y JSON |
| Fotogramas sintéticos del spike | `tools/s0/synthetic_frames.py` (una ventana de 1920×1080 dibujada con formas fijas y una semilla fija, y sus variantes; ninguna es una captura) | `python tools/s0/synthetic_frames.py --out-dir <directorio fuera del repositorio>` (necesita numpy y Pillow, que no son dependencias del binario) |
| Escena de PERF-01 | 300 controles y 600 fragmentos de texto en 1920×1080, generada por `src/acceptance/examples/core_latency.rs` (sin aleatoriedad) | el ejemplo; `perf_01_the_synthetic_scene_has_300_controls_and_600_spans` fija su tamaño |
| Aplicaciones de prueba de S4 | `tools/s4/testapp` y `tools/s4/testeditor`, con su `Cargo.lock` | los clientes de `tools/s4` y [`S4_ACEPTACION_REDUCIDA.md`](S4_ACEPTACION_REDUCIDA.md) |

El **corpus de aceptación** del capítulo 03 §3.5 (al menos 300 capturas etiquetadas para percepción y las 450 corridas E2E planificadas) **no existe**: capítulo 09 §9.3 lo declara por construir. Hasta que exista no hay corpus que congelar, y este documento no inventa uno.

## 6. Lo que falta para cerrar REL-01 y RNF-08

1. **Corpus de aceptación congelado** (§5): construirlo, etiquetarlo y fijarlo por hash. Es trabajo del responsable y de corridas supervisadas. Desde el 15 de octubre de 2026 pasa al próximo corte, junto con EV-01, EV-02 y IT-07 (capítulo 06 §6.7); IT-07 se ejecutó después, el 15 de octubre de 2026 ([S4_SESIONES_PENDIENTES.md](S4_SESIONES_PENDIENTES.md) §C.1).
2. **Commit de entrega**: RNF-08 pide «commit … congelados». Un commit se congela en S4 al etiquetar la entrega; este PR sólo hace que cada medición lo registre.
3. **Instalación, rollback y límites de compatibilidad** (documentados; la ejecución en una máquina limpia se intentó una vez, el 20 de octubre de 2026, y no pasó limpia: §7; la sesión A completa sigue sin cerrarse): desde 1.0.47 hay una guía escrita, [`S4_INSTALACION_Y_REVERSION.md`](S4_INSTALACION_Y_REVERSION.md), con la compilación de cada conjunto de rasgos, los archivos del operador con su digest, la verificación, la conexión de un cliente MCP, la reversión y los límites de compatibilidad, y pruebas que comprueban que lo que nombra existe (`rel_01_the_install_guide_points_at_files_that_exist` y `tools/repro/test_install_guide.py`). **Se siguió una vez en una máquina limpia (una VM) y no pasó limpia** (§7); la sesión A de [`S4_SESIONES_PENDIENTES.md`](S4_SESIONES_PENDIENTES.md) con su `environment.json` sigue sin cerrarse. Lo que dice sobre la escala (100, 125 y 150 %) tampoco está medido: IT-07 sigue sin ejecutar (sesión C).
4. **Proveniencia más allá del hash**: S0 comprobó a mano la firma Authenticode de `onnxruntime.dll` (DirectML) y de `DirectML.dll`, y que los digests de los zips coinciden con los publicados; no hay una comprobación automática de firma.
5. **Aprobación de licencias por el responsable**: la licencia del código y la de los documentos están decididas desde el 15 de octubre de 2026 (§3). Quedan para el responsable el detector del producto (ADR-0009: pesos y su licencia) y la distribución de `DirectML.dll`, que el repositorio no redistribuye.

Por eso `matrices/plan_pruebas.csv` mantiene REL-01 en `PENDIENTE_PRODUCTO`.

## 7. Sesión A en una máquina limpia (20 de octubre de 2026)

Primera ejecución de la guía [`S4_INSTALACION_Y_REVERSION.md`](S4_INSTALACION_Y_REVERSION.md) en una máquina sin el repositorio ni `%LOCALAPPDATA%\Ommatix`, sobre `46fba4f`. El registro completo (máquina, pasos, hallazgos, segmento suplementario, lo no ejecutado) está en [`S4_SESIONES_PENDIENTES.md`](S4_SESIONES_PENDIENTES.md) §A.1. Lo que cambia aquí:

- **Resultado: 30 PASS, 7 FAIL, 2 SKIP, 0 LIMIT.** La sesión A **no pasó limpia** y REL-01 no se cierra con ella. Ningún estado de requisito ni casilla de [06 §6.7](06_PLAN_INTEGRACION_DOD_Y_ROADMAP.md) cambia.
- **P3.8, `cargo test --workspace`** falló en dos pruebas REL-01 por falta de los crates de otros destinos (`cargo fetch --locked`); corregido aquí: la guía lo ordena (§4) y las dos pruebas nombran la orden en su mensaje (`rel_01_an_offline_metadata_failure_names_cargo_fetch`). La CI no lo veía con la caché del registro caliente: con la caché fría (`No cache found.`) las mismas dos pruebas fallaron con `failed to download android_system_properties v0.1.6` en las ejecuciones 39490166977 (rama `feat/box7-icon-cache`) y 39509993108 (`main`, fusión de la PR 106). Las ejecuciones con la caché restaurada pasan (el registro guardado ya trae el crate; no se determinó cuándo llegó a ella por primera vez), y `CACHE_ON_FAILURE` es `false`, así que una ejecución fría que falla no deja caché. El 1 de noviembre de 2026 la ejecución de esta corrección (41350961908) arrancó con la caché fría en todos los trabajos (`No cache found.`; no se determinó por qué: una causa posible es el desalojo de la caché tras días sin ejecuciones) y el trabajo `fmt · clippy · test` falló en esas mismas dos pruebas, ya con el mensaje que nombra `cargo fetch --locked`. Por eso el trabajo `check` de `.github/workflows/ci.yml` ejecuta ahora `cargo fetch --locked` antes de compilar. La CI, por tanto, sigue sin verificar el orden de una máquina limpia (el `fetch` lo oculta): lo hace la guía y el mensaje de la prueba.
- **P4.4, la exportación del ONNX** no dio el digest fijado (§2): se corrige el texto, no los digests.
