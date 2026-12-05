# REL-01: instalación, verificación y reversión

**Fecha:** 15 de octubre de 2026 (`CHANGELOG.md`, 1.0.47). **Alcance:** cómo dejar Ommatix funcionando en una máquina Windows 11 x64, cómo comprobar que lo instalado es lo que el repositorio fija, cómo conectar un cliente MCP y cómo volver atrás hasta una versión anterior sin dejar nada. Es la parte de «instalación, rollback y límites de compatibilidad» de la casilla de la Definition of Done (capítulo 06 §6.7) que [`S4_REPRODUCIBILIDAD.md`](S4_REPRODUCIBILIDAD.md) §6 daba por faltante.

**Estado: escrita, no ejecutada de principio a fin.** Cada orden y cada ruta que nombra existe en el repositorio (lo comprueba una prueba, ver §9), y los digests son los de [`S0_RESULTADOS.md`](S0_RESULTADOS.md) §2. Pero nadie ha seguido esta guía en una máquina limpia. Esa ejecución, con su `environment.json`, es la evidencia que falta y es del responsable ([`S4_SESIONES_PENDIENTES.md`](S4_SESIONES_PENDIENTES.md), sesión A). La casilla sigue sin marcar.

Nada de lo que sigue necesita entrada real. El motor no instala nada fuera de lo que el operador copia (§7): no escribe en el registro, no crea servicios ni tareas programadas y no arranca solo.

## 1. Requisitos previos

| Qué | Versión | Para qué |
|---|---|---|
| Windows 11 x64 | el perfil de [ADR-0008](../adr/0008-one-real-platform-first.md); medido en la build 26300.9550 | única plataforma real |
| Rust vía `rustup` | **1.99.0** exacta, fijada en `rust-toolchain.toml` (`rustup` la instala sola con `rustfmt` y `clippy` al entrar en el repositorio) | compilar |
| Herramientas de compilación de C++ de Visual Studio | las que pide `rustup` para el destino `x86_64-pc-windows-msvc` | enlazar |
| Git | cualquiera reciente | obtener y volver a un commit |
| Python | 3.11 o posterior | comprobaciones de la tesis, `tools/repro`, `tools/perf` |
| Idioma de OCR de Windows `es-ES` | instalado en Windows | `[models] ocr = "winrt"`; si falta, el motor se detiene antes de capturar |
| Una GPU con DirectX 12 | sólo para `directml` | el detector en la GPU; sin ella, la configuración de CPU |
| Una cuenta sin privilegios elevados | — | el actuador `SendInput` rechaza un primer plano elevado |

Para las comprobaciones de la tesis (`docs/thesis/`): `pip install -r docs/thesis/requirements-validacion.txt` (sólo `jsonschema==4.26.0`).

## 2. Obtener el código

```powershell
git clone https://github.com/Yosoyepa/Ommatix.git
cd Ommatix
git checkout <commit-de-entrega>
rustup show
```

Mientras el responsable no etiquete la entrega (RNF-08 pide un commit congelado, [`S4_REPRODUCIBILIDAD.md`](S4_REPRODUCIBILIDAD.md) §6), `<commit-de-entrega>` es el commit que el responsable indique, y se anota en `environment.json` (§6). El repositorio no tiene etiquetas todavía. `rustup show` debe nombrar `1.99.0`.

## 3. Compilar cada conjunto de rasgos

Siempre con `--locked`: `Cargo.lock` es parte de lo fijado y un cambio en él es un fallo, no una actualización.

| Para | Orden | Salida |
|---|---|---|
| Probar el motor sobre el escritorio simulado | `cargo build --release --locked` y `cargo run -- demo` | `target\release\ommatix.exe`; no necesita modelos |
| Capturar la pantalla con el detector en CPU | `cargo build --release --locked -p ommatix --features dxgi,onnx,winrt-ocr` | idem |
| El detector en la GPU (DirectML) | `cargo build --release --locked -p ommatix --features dxgi,directml,winrt-ocr` | idem |
| Con evidencia de accesibilidad (UI Automation, [ADR-0017](../adr/0017-ui-automation-evidence-fused-with-vision.md)) | añadir `uia` a cualquiera de las dos anteriores | idem |
| Con entrada real, **sólo en una sesión supervisada con el consentimiento del responsable** | añadir `sendinput` (implica `dxgi`) | idem; sigue necesitando el §5.2 |
| Varios agentes por un tubo con nombre ([ADR-0043](../adr/0043-local-named-pipe-transport-for-several-clients.md), propuesta; apagado por defecto) | añadir `broker-pipe`, p. ej. `cargo build --release --locked -p ommatix --features broker-pipe` | idem, con la orden `attach`; sigue necesitando el §7.1 |

El conjunto de las mediciones de latencia y de las sesiones de [`S4_SESIONES_PENDIENTES.md`](S4_SESIONES_PENDIENTES.md) es `dxgi,directml,winrt-ocr,uia`. Las pruebas de CI de Windows usan `dxgi,sendinput,onnx,winrt-ocr`.

La aplicación de prueba propia (necesaria para `tools/perf/measure_latency.py`, `tools/perf/soak.py` y `tools/perf/dpi_probe.py`) es un crate aparte con su propio `Cargo.lock`:

```powershell
cd tools\s4\testapp
cargo build --release --locked
cd ..\..\..
```

Deja `tools\s4\testapp\target\release\ommatix-testapp.exe`. El editor propio (`tools\s4\testeditor`, sólo para E2E-02) se compila igual.

Comprobación de lo compilado, sin pantalla:

```powershell
cargo fetch --locked
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

`cargo fetch --locked` va **antes** de `cargo test` en una máquina que sólo ha compilado: dos pruebas de REL-01 (`rel_01_the_lockfiles_are_committed_and_current` y `rel_01_every_dependency_has_a_licence_and_none_is_copyleft`) ejecutan `cargo metadata --locked --offline`, que necesita los crates de **todos** los destinos de `Cargo.lock`, mientras que `cargo build` sólo descarga los del destino Windows (en la sesión A, `android_system_properties`). Sin el `fetch` esas dos pruebas fallan con un mensaje que lo nombra (la prueba nunca descarga por sí misma) y `cargo test` se detiene en esa suite: las siguientes no corren. Necesita red; el resto de los pasos de esta guía ya la necesitaba.

## 4. Los archivos del operador

El repositorio no contiene pesos, runtimes ni capturas (regla 7 de `AGENTS.md`). Todo lo que carga el motor vive en `%LOCALAPPDATA%\Ommatix` y está fijado por SHA-256 en la configuración del operador: el motor lo comprueba **antes de cargar nada** y rechaza cualquier diferencia ([ADR-0021](../adr/0021-pin-every-loaded-artefact-and-keep-text-out-of-errors.md), pruebas `sec_06_*`). No hay descarga automática.

Estructura que esperan las tres configuraciones de `tools/s0/`:

```text
%LOCALAPPDATA%\Ommatix\
├── ommatix.s0.toml | ommatix.s0.directml.toml | ommatix.rnf05.directml.toml   (copias de tools\s0\)
├── models\
│   ├── manifest.json                       (CPU y DirectML de S0)  o  manifest.rnf05.json (fp16)
│   └── omniparser-icon-detect-v3\
│       ├── icon_detect_v3.onnx             (S0)
│       └── icon_detect_v3_fp16.onnx        (RNF-05)
└── runtime\
    ├── onnxruntime-1.28.0\lib\onnxruntime.dll
    └── onnxruntime-directml-1.24.4\{onnxruntime.dll, DirectML.dll}
```

Qué colocar y con qué digest (los mismos de [`S0_RESULTADOS.md`](S0_RESULTADOS.md) §2, donde están con su origen y licencia):

| Archivo | De dónde | SHA-256 |
|---|---|---|
| `models\manifest.json` | copia de `docs/thesis/plantillas/model_manifest.s0.json` | `63d9df24109308d1e2b354648139fee0c1d4e2563f8cb2a83497d4e26b7d728e` |
| `models\manifest.rnf05.json` | copia de `docs/thesis/plantillas/model_manifest.rnf05.json` | `f8b04be90e3259ac2ca877d3e6928af155adf250a6d6d6c5292b1c4b0ae7fe47` |
| `icon_detect_v3.onnx` | exportado con `tools/s0/export_omniparser_v3.py` (**una máquina limpia no obtiene este digest**: véase el párrafo «Digest de la exportación» más abajo) | `bcbec780f2b3e5fcbc13c26a73a73541c84ea3482a7696540eb258a076c9d968` |
| `icon_detect_v3_fp16.onnx` | el mismo script con `--fp16` | `d7a8901db0ae650616ee43f53e6ee8f57a829de54ab8daae431be77556cc0805` |
| `onnxruntime.dll` 1.28.0 (CPU) | `onnxruntime-win-x64-1.28.0.zip` de la release v1.28.0 de `microsoft/onnxruntime` | `18370c375f07357fa5874344a9d9ac17e6b6fe1eb18b1dd209d79483b4470257` |
| `onnxruntime.dll` 1.24.4 (DirectML) | paquete NuGet `Microsoft.ML.OnnxRuntime.DirectML` 1.24.4, `runtimes/win-x64/native/` | `e7eedec6a6f26dc39dc948276a75ef6d2bee3fff944d874ceed0bbd3b97bff40` |
| `DirectML.dll` 1.15.4 | paquete NuGet `Microsoft.AI.DirectML` 1.15.4, `bin/x64-win/` | `9c9e6d822561c6c41b90e6994b3e8857cf1d66dbfb1e0c4c799c7c89b4e92da1` |

Los pesos de partida (`icon_detect_v3/model.pt`, MIT) se descargan de `microsoft/OmniParser-v2.0`, revisión `f55d0750e5b94db2125ef0b45b0fa4a85ddc59b4`, en `https://huggingface.co/microsoft/OmniParser-v2.0/resolve/f55d0750e5b94db2125ef0b45b0fa4a85ddc59b4/icon_detect_v3/model.pt` (281 182 680 bytes), y su digest (`11c6cbb77f22569fab22d86c76407a83ec81ab89dbfe28279854822d6e3fb00c`) lo comprueba el script de exportación antes de exportar; **no se usan los pesos `icon_detect` AGPL-3.0.** Cópielos a `%LOCALAPPDATA%\Ommatix\models\omniparser-icon-detect-v3\model.pt`, la ruta que usa la orden de exportación del encabezado del script. El entorno de exportación (torch, onnx, onnxruntime) es un `venv` temporal fuera del repositorio; el encabezado del script da las órdenes exactas y todas sus versiones están fijadas en `tools/s0/export_requirements.txt` (`pip install -r`).

**Digest de la exportación (sesión A, 20 de octubre de 2026).** Lo que esta guía puede prometer de la exportación es que **el script la verifica numéricamente** (ONNX Runtime frente al TorchScript y el envoltorio frente a la decodificación de la ficha, que imprime al terminar) y que el mismo entorno en la misma máquina escribe los mismos bytes. **No** promete el digest de la tabla en otra máquina: en una máquina Windows 11 limpia, con el entorno de exportación completo fijado (incluidas las versiones transitivas del entorno del responsable), la exportación salió con otro SHA-256 (`92ae77a1…` frente a `bcbec780…`) y con diferencias máximas, frente al TorchScript, de 1,6·10⁻² px en las cajas y 7,2·10⁻⁷ en las puntuaciones (en la imagen sintética; con ruido, 4,9·10⁻⁴ px y 1,2·10⁻⁷). Con todos los paquetes de Python en las versiones del entorno del responsable el digest fue el mismo, así que fijar el entorno (`tools/s0/export_requirements.txt`) **no lo arregló**. Una máquina limpia reproduce los **números**, no los **bytes**; la causa no está determinada. El digest fijado verifica el archivo que el operador carga: con el exportado localmente, el motor se niega a cargarlo (`SHA-256 mismatch … refusing to load`, como debe) y `environment.py` da `mismatch` en los pesos. Cómo obtener el archivo fijado en una máquina limpia es una decisión abierta del responsable ([`S4_SESIONES_PENDIENTES.md`](S4_SESIONES_PENDIENTES.md) §A.1); esta guía no la toma ni cambia ningún digest.

`DirectML.dll` se distribuye con los términos de Microsoft para DirectML (no MIT) y el repositorio no la incluye; usarla es una decisión de licencia del responsable ([`S4_REPRODUCIBILIDAD.md`](S4_REPRODUCIBILIDAD.md) §3).

Con la compilación de CPU (`--features dxgi,onnx,winrt-ocr`, §3) basta con `models\manifest.json`, `icon_detect_v3.onnx` y `onnxruntime.dll` 1.28.0 de la tabla, y con la configuración `tools\s0\ommatix.s0.toml`. Los demás archivos de la tabla no hacen falta: `environment.py` los da por `absent`, que no es un fallo (§6).

Para copiar la configuración y comprobar un archivo a mano:

```powershell
New-Item -ItemType Directory -Force "$env:LOCALAPPDATA\Ommatix" | Out-Null
Copy-Item tools\s0\ommatix.s0.directml.toml "$env:LOCALAPPDATA\Ommatix\"
Get-FileHash -Algorithm SHA256 "$env:LOCALAPPDATA\Ommatix\models\manifest.json"
```

Las rutas de la configuración son relativas a su archivo. Una ruta mal puesta, un digest distinto, un runtime parcheado o un idioma de OCR sin instalar detienen el motor antes de abrir la captura; nada recurre a otro modelo o idioma.

## 5. La configuración del operador

El archivo tiene la forma de `docs/thesis/plantillas/configuracion_mvp.toml` (se valida con rigor: una clave desconocida lo rechaza). Sin archivo, el motor niega toda actuación. Guárdelo en un directorio que sólo el operador pueda escribir.

### 5.1 Por defecto: sólo observar

Las tres configuraciones de `tools/s0/` ya son así: `actuation_enabled = false` y `allowed_applications = []`. Con ellas ninguna acción llega al sistema aunque el agente pida `dry_run: false`. Las sesiones de medición (`tools/perf`) las exigen y se niegan a arrancar con otra.

### 5.2 Para una sesión supervisada con entrada real

Sólo cuando el responsable la autoriza, y siempre con el motor compilado con `sendinput` y `--input sendinput --source dxgi`. Hace falta **todo** esto en la configuración:

```toml
[safety]
actuation_enabled = true
allowed_applications = ["notepad.exe"]   # minúsculas; nunca applicationframehost.exe
stop_file = "STOP"                        # relativo a la configuración
allowed_window_classes = {}               # {"explorer.exe" = ["CabinetWClass"]} si se permite el explorador
window_pin_file = ""                      # ADR-0020: ventana única registrada por el operador

[models]
accessibility = "uia"                     # evidencia de UI Automation (ADR-0017); nunca lee el valor de un campo
```

- **Parada.** Mientras exista el archivo `STOP` junto a la configuración, el motor no entrega entrada nueva (`POLICY_DENIED`); borrarlo la reanuda. Ningún tool de MCP puede crearlo ni borrarlo. Terminar el proceso también detiene.
- **Alcance por ventana.** Un proceso como `explorer.exe` es dueño también del escritorio y de la barra de tareas: `allowed_window_classes` y `window_pin_file` lo acotan ([ADR-0020](../adr/0020-operator-scope-on-windows.md)). El motor avisa en `stderr` si se permite `explorer.exe` sin ninguno de los dos.
- **Accesibilidad.** Requiere la compilación con `uia` y una fuente en vivo; se fusiona con la visión y nunca la sustituye.

El detalle de cada clave y sus rangos está en `README.md` (sección «Quick start»). Esta guía no los repite.

## 6. Verificar lo instalado

Desde la raíz del repositorio, sólo lectura y sin red:

```powershell
python tools/repro/environment.py --operator-dir "$env:LOCALAPPDATA\Ommatix" --out ..\environment.json
```

Termina con código 1 si algún archivo existe con un digest distinto del fijado (`status: mismatch`); un archivo de otra variante que no se instaló aparece como `absent`, que no es un fallo. Si el `icon_detect_v3.onnx` es el exportado en esa máquina y no el fijado, `mismatch` en los pesos es lo que hoy se obtiene en una máquina limpia y es correcto: el digest no es el fijado (§4, «Digest de la exportación»). Escribe el commit, si el árbol estaba limpio, `rustc`, los digests de los tres `Cargo.lock`, la máquina y el estado de cada archivo fijado. No imprime el contenido de ningún archivo. Guárdelo junto a la entrega: es el registro de lo que se instaló. Se escribe fuera del repositorio (`..\environment.json`) para que el árbol quede limpio en §8.4.

Después, el motor de punta a punta sobre el escritorio simulado y sobre la pantalla real (esto último captura fotogramas en memoria, nunca se guardan, y no envía entrada):

```powershell
cargo run -- demo
target\release\ommatix.exe demo --source dxgi --config "$env:LOCALAPPDATA\Ommatix\ommatix.s0.directml.toml" --session-id verificacion --observations 3 --timings
```

La segunda debe imprimir tres observaciones con elementos y, en `stderr`, sus tiempos por etapa. Si falla antes de capturar, el mensaje nombra el artefacto o la clave, nunca su contenido.

Con la compilación de CPU (§3) la configuración es `ommatix.s0.toml`. La orden anterior con `ommatix.s0.directml.toml` necesita los archivos de DirectML de §4 y, sin ellos, se rechaza; la de CPU es:

```powershell
target\release\ommatix.exe demo --source dxgi --config "$env:LOCALAPPDATA\Ommatix\ommatix.s0.toml" --session-id verificacion --observations 3 --timings
```

## 7. Conectar un cliente MCP

El motor habla MCP por `stdio` (perfil 2026-07-28; `--legacy` añade el 2025-11-25). `stdout` lleva sólo mensajes del protocolo; los diagnósticos van a `stderr`. En un cliente que lea una lista de servidores con `command` y `args`:

```json
{
  "mcpServers": {
    "ommatix": {
      "command": "C:\\ruta\\al\\repositorio\\target\\release\\ommatix.exe",
      "args": ["serve", "--source", "dxgi",
               "--config", "C:\\Users\\<usuario>\\AppData\\Local\\Ommatix\\ommatix.s0.directml.toml"]
    }
  }
}
```

Expone tres herramientas con los esquemas de `docs/thesis/contratos/esquemas/`: `observe_screen`, `execute_action` y `get_engine_metrics`. El agente actúa por identificador y revisión de elemento, nunca por coordenadas, y toda acción es un ensayo en seco salvo que se cumpla el §5.2. Con las configuraciones de `tools/s0/` el cliente sólo puede observar.

**Compatibilidad comprobada:** los clientes de `tools/s3/mcp_driver.py` y `tools/s4/` (propios) y los 10 contratos CT-01..10 del adaptador. Ningún cliente MCP de terceros se ha probado (`README.md`). Un cliente que no hable el perfil 2026-07-28 necesita `--legacy`.

### 7.1 Varios agentes por un tubo con nombre (ADR-0043 y ADR-0040, propuestas)

Apagado por defecto y **sin validar** con un segundo usuario local, un motor elevado, un anfitrión MCP real ni el anfitrión MSVC (capítulo 08 §8.6). Un solo agente por stdio sigue siendo el camino por defecto y el documentado arriba. Sólo en Windows.

1. Compilar con la función: `cargo build --release --locked -p ommatix --features broker-pipe`.
2. En la configuración del operador, encender el interruptor y, si se quiere, nombrar el tubo y el archivo de concesiones (rutas relativas al archivo de configuración):

   ```toml
   [mcp]
   transport = "pipe"
   # vacío: "ommatix-" y el nombre del usuario
   pipe_name = ""
   [safety]
   grants_file = "grants.toml"
   ```

   No se combina con `legacy_enabled = true` ni con `--legacy`. Sin `grants_file`, ningún agente tiene concesión: observa sin valores y no entrega nada. El nombre por defecto no es propio de cada usuario ni de cada sesión: los nombres de tubo son un solo espacio para toda la máquina, y otro `pipe_name` permite otro motor.
3. Crear un tique por agente, en un archivo **sin salto de línea** (`Set-Content` y `Out-File` añaden uno; `WriteAllText` no), y su SHA-256:

   ```powershell
   $bytes = New-Object byte[] 32
   [System.Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($bytes)
   $ticket = [Convert]::ToBase64String($bytes).TrimEnd('=').Replace('+', '-').Replace('/', '_')
   [System.IO.File]::WriteAllText("$env:LOCALAPPDATA\Ommatix\agente1.ticket", $ticket)
   $sha = [System.Security.Cryptography.SHA256]::Create().ComputeHash([System.Text.Encoding]::ASCII.GetBytes($ticket))
   ([System.BitConverter]::ToString($sha) -replace '-', '').ToLower()
   ```

   Restrinja el archivo del tique al usuario que lanza el agente: quien pueda leerlo puede presentarlo antes. Un tique sirve una vez por proceso del motor; bórrelo cuando su agente se haya conectado.
4. Escribir el archivo de concesiones, una tabla por tique (el SHA-256 del paso anterior, 64 hexadecimales). Se lee en cada llamada; si falta o no vale (una clave desconocida, un hash repetido, más de 64 concesiones, más de 64 KiB), ningún agente tiene concesión:

   ```toml
   [[grant]]
   ticket_sha256 = "<SHA-256 del tique>"
   applications = ["notepad.exe"]
   deliver_input = false
   read_values = true
   # opcionales: window_pin = <identificador>, delivery_budget, term_ms y action_kinds (abajo), y [grant.window_classes]
   ```

   Una concesión sólo estrecha la política local de `[safety]`: nunca permite lo que ésta no permite.

   Una concesión puede llevar dos claves opcionales para el presupuesto y el plazo, que aplica el intermediario (ADR-0040, propuesta). `delivery_budget` admite enteros de 0 a 4294967295 y cuenta, desde la admisión, las acciones en vivo nuevas cuyo resultado informa de entrada entregada o es `indeterminate`. Con cero se rechaza la entrada en vivo. `term_ms` admite enteros de 0 a 9223372036854775807 y cuenta milisegundos desde la admisión. El intermediario comprueba el plazo con el instante de entrada de una acción en vivo nueva. Con cero el plazo termina al admitir al cliente y éste se sirve sin concesión. Una clave ausente no fija un límite en el archivo. Un valor negativo, no entero, entre comillas o mayor que la cota invalida el archivo entero. En el ejemplo siguiente el presupuesto es de 20 y el plazo de diez minutos. Una acción cuyo instante de entrada sea anterior a esos diez minutos puede acabar después. Alcanzar el fin no vuelve a comprobar ni interrumpe esa acción.

   ```toml
   [[grant]]
   ticket_sha256 = "<SHA-256 del tique>"
   applications = ["notepad.exe"]
   deliver_input = true
   read_values = false
   delivery_budget = 20
   term_ms = 600000
   ```

   Mientras el agente está conectado, el presupuesto y el plazo tienen techos. Una bajada se aplica en la primera llamada de herramienta que lee el valor nuevo y conserva lo ya gastado. Una subida o la retirada de la concesión no aumenta los techos ni devuelve lo gastado. Al volver a listar una concesión se conserva la cuenta. La primera lectura de la nueva concesión toma el mínimo de cada valor con su techo anterior. Para dar más a un agente en el mismo proceso, emita un tique nuevo (paso 3) con su concesión. Tras reiniciar el motor, la nueva admisión de un tique que siga listado empieza con un presupuesto entero y un plazo desde esa admisión. Las claves no admitidas, incluidas otras grafías de `action_kinds`, las de región u otros nombres de presupuesto o plazo, invalidan el archivo entero.

   La clave opcional `action_kinds` admite los nombres exactos `click`, `type` y `scroll`. El intermediario rechaza con `POLICY_DENIED` una petición nueva para el diario cuyo tipo quede fuera del techo del agente, también en simulación. Omitir la clave no fija un límite de tipos en el archivo, incluido para un tipo que añada un contrato posterior. Una lista `action_kinds = []` deja un techo vacío al leerse. Una petición conocida se reproduce o recibe `REQUEST_CONFLICT` según sus argumentos. Un nombre repetido cuenta una vez. Un nombre en otra caja o desconocido, una cadena vacía, una cadena en lugar de una lista o un número invalidan el archivo entero. Por ejemplo, para un agente que sólo debe hacer clic:

   ```toml
   [[grant]]
   ticket_sha256 = "<SHA-256 del tique>"
   applications = ["notepad.exe"]
   deliver_input = true
   read_values = false
   action_kinds = ["click"]
   ```

   Mientras el agente está conectado, los tipos tienen un techo, como el presupuesto y el plazo. La primera llamada de herramienta que lee una concesión válida puede estrechar el techo de tipos. Añadir tipos a la lista, retirar la concesión o volver a listarla nunca amplía el techo. Para dar a un agente más tipos, emita un tique nuevo (paso 3) con su concesión.

   El archivo de concesiones, los archivos de tique y la configuración que lee `attach` tienen que ser archivos regulares en un **disco local fijo**: un directorio, un dispositivo (`NUL`) o un tubo con nombre se rechazan antes de leer nada, pero nada acota el tiempo de abrirlos, de las dos consultas de su manejador (los metadatos y el tipo) ni de leerlos. Si están en un recurso de red o en un volumen que se suspende o se retira, el arranque espera, y como el archivo de concesiones se lee en cada llamada bajo el cerrojo del intermediario, todos los agentes esperan mientras su lectura se bloquea.
5. Arrancar el motor, el operador, desde una sesión **no elevada**: `ommatix.exe serve --config <configuración>` (con `--source dxgi` para la pantalla). No escribe nada en stdout; en stderr dice el nombre del tubo y cuántas concesiones lee. Un segundo `serve` con el mismo nombre se niega a arrancar y sale con 7: el sistema le negó crear la primera instancia del nombre, y la causa habitual, no segura, es que otro proceso ya tiene ese nombre. Sirve hasta que se le termina (Ctrl+C); si el oyente deja de aceptar, por un error que no es pasajero o porque su hilo de aceptación terminó sin error, `serve` lo dice en stderr, lo para y sale con 3 (parada completa: el hilo de aceptación, todos los hilos de trabajo y el segador unidos), 4 (quedaban hilos de trabajo sin unir, de conexiones o de rechazos, por ejemplo un cliente que ni envía ni se va o una petición que pasó la comprobación de parada y sigue en curso, o sólo faltaba que terminara el segador; el fin del proceso los termina) o 5 (el despertar no llegó al hilo de aceptación, por ejemplo porque otro proceso que puede abrir el nombre tiene instancias suyas; el fin del proceso lo termina). Con 1 se negó a arrancar por cualquier otra causa.
6. En el anfitrión MCP de cada agente, lanzar `attach` en lugar de `serve`; `attach` nunca arranca un motor:

   ```json
   {
     "mcpServers": {
       "ommatix": {
         "command": "C:\\ruta\\al\\repositorio\\target\\release\\ommatix.exe",
         "args": ["attach", "--config", "C:\\Users\\<usuario>\\AppData\\Local\\Ommatix\\ommatix.toml",
                  "--ticket-file", "C:\\Users\\<usuario>\\AppData\\Local\\Ommatix\\agente1.ticket"]
       }
     }
   }
   ```

   Códigos de salida de `attach`: 0, su entrada terminó; 1, se negó a arrancar (configuración inválida o sin `transport = "pipe"`, o archivo de tique inválido); 3, ningún motor escucha; 4, el motor lo rechazó o cerró antes de responder (un tique ya usado, sin plaza); 5, el motor terminó la conexión después de responder; 6, falló la retransmisión. En stderr escribe una sola línea: cuál de esos lados terminó o, si se negó a arrancar, la ruta que dio el operador y una causa cerrada (no legible; TOML no válido, sólo con números de línea y columna; las claves que no cumplen su regla); nunca el tique, una línea o un valor de un archivo, ni el tráfico.

   Cuándo sale: El plazo de salida empieza cuando la retransmisión informa de su resultado: tras observar el fin de la entrada del anfitrión, lo que exige que las escrituras de las peticiones anteriores hayan vuelto, `attach` sale sin esperar ningún vaciado, y tras informar la retransmisión de un fin o un error de lectura o de escritura del lado del motor, `attach` concede hasta cinco segundos a la salida pendiente; en ambos casos, siempre que su stderr de diagnóstico se pueda escribir cuando haga falta. Cuando una escritura pendiente hacia la salida estándar no leída del anfitrión ya está bloqueada y la dirección opuesta espera la entrada estándar del anfitrión, el cierre del motor puede pasar inadvertido indefinidamente, salvo que la E/S del anfitrión deje terminar una dirección de la retransmisión, y la salida puede descartar la salida pendiente de la retransmisión, mientras que los bytes ya guardados en el tubo de salida del anfitrión pueden seguir siendo legibles. Para ese caso no existe ninguna cota de tiempo.
7. **Apagarlo todo:** terminar `serve` (un `attach` conectado sale según el paso 6: cuando su retransmisión informa del fin o de un error de uno de sus lados, con el código que allí se clasifica; que el motor le hubiera respondido no basta para prometer el 5, y si la retransmisión no lo observa, la E/S del anfitrión sólo ayuda cuando deja terminar una dirección de la retransmisión), volver a `transport = "stdio"` y vaciar `pipe_name` y `grants_file` (con `stdio` se rechazan si no están vacíos), borrar los archivos de tique y de concesiones y, si se quiere, volver a compilar sin `broker-pipe`.

### Qué deja el motor en la máquina

Nada propio: ninguna crate de producción abre un socket, escribe un archivo ni lanza un proceso (prueba `sec_04_no_production_code_opens_a_socket_writes_a_file_or_starts_a_process`). Con el tubo del §7.1, `serve` crea un tubo con nombre, un objeto del núcleo que no es un archivo y desaparece con el proceso, y `attach` lo abre con la única excepción a esa prueba (capítulo 08 §8.6); ninguno de los dos escribe nada. Los únicos archivos son los que el operador colocó (§4), los que crea para la parada y la ventana registrada (§5.2) y los informes que las herramientas de `tools/` escriben donde se les indica con `--out`.

## 8. Reversión

Volver atrás son tres cosas independientes: parar, volver a una versión anterior y, si se quiere, retirar los archivos del operador. Ninguna deshace una acción ya entregada al sistema (el motor no las revierte; capítulo 10).

### 8.1 Parar

Cree el archivo de parada (`New-Item "$env:LOCALAPPDATA\Ommatix\STOP"`) si el motor corre con entrada real, y termine el proceso. Compruebe que no queda ninguno de los tres:

```powershell
tasklist /FI "IMAGENAME eq ommatix.exe"
tasklist /FI "IMAGENAME eq ommatix-testapp.exe"
tasklist /FI "IMAGENAME eq ommatix-testeditor.exe"
```

### 8.2 Volver a un commit y a un binario anteriores

El binario, la configuración y el manifiesto van juntos: una configuración se valida con rigor y fija el digest del manifiesto, así que un binario viejo con la configuración nueva puede rechazarse (clave desconocida) y uno nuevo con un manifiesto viejo, también (digest distinto). Es lo esperado.

```powershell
git fetch --all --tags
git worktree add ..\Ommatix-anterior <etiqueta-o-commit-anterior>
cd ..\Ommatix-anterior
cargo build --release --locked -p ommatix --features dxgi,directml,winrt-ocr,uia
```

Con la compilación de CPU, use `--features dxgi,onnx,winrt-ocr` en la orden anterior y `ommatix.s0.toml` en el paso 4.

1. Use el `environment.json` de esa entrega para comprobar que el toolchain (`rustc`) y los digests de los tres `Cargo.lock` coinciden con los de la compilación que acaba de hacer.
2. Copie a `%LOCALAPPDATA%\Ommatix` la configuración **de ese commit** (`tools\s0\*.toml` y el manifiesto de `docs\thesis\plantillas\` de ese commit), sustituyendo las actuales. Conserve antes las actuales si piensa volver a ellas.
3. Si los pesos o los runtimes de esa entrega eran otros, sus digests están en la configuración y en el manifiesto de ese commit; colóquelos (§4) antes de arrancar.
4. Verifique con el §6, ahora con el árbol de trabajo de la versión anterior, pero con `--out ..\environment-anterior.json`: `..\Ommatix-anterior` está junto al repositorio, y `..\environment.json` ya es el registro de la entrega actual.

Convención recomendada (no la exige el motor): guardar cada entrega como `%LOCALAPPDATA%\Ommatix\releases\<commit>\` con su `ommatix.exe`, su `environment.json` y las configuraciones que usó, para volver sin recompilar. Un binario guardado se verifica comparando su SHA-256 con el anotado.

### 8.3 Retirar los archivos del operador

Primero mire qué hay; los pesos pesan cientos de megabytes y tardan en volver a obtenerse:

```powershell
Get-ChildItem -Recurse "$env:LOCALAPPDATA\Ommatix" | Measure-Object -Property Length -Sum
```

- **Retirada parcial** (dejar la máquina sin configuración, conservar los modelos): borre los `*.toml`, `STOP`, el archivo de ventana registrada y `releases\`.
- **Retirada completa:** `Remove-Item -Recurse "$env:LOCALAPPDATA\Ommatix"`. Es la única orden destructiva de esta guía y no tiene vuelta atrás: los pesos exportados se regeneran con `tools/s0/export_omniparser_v3.py` (con los mismos números pero, en otra máquina, no necesariamente los mismos bytes: §4), y los runtimes se vuelven a bajar de su origen y se comprueban contra los digests del §4.
- La salida de compilación se retira con `cargo clean` en la raíz y en `tools\s4\testapp` y `tools\s4\testeditor`; el árbol de trabajo extra, con `git worktree remove ..\Ommatix-anterior`.

### 8.4 Comprobar que no queda nada

```powershell
tasklist /FI "IMAGENAME eq ommatix.exe"
Test-Path "$env:LOCALAPPDATA\Ommatix"
git worktree list
git status --porcelain
```

Esperado tras una retirada completa: ningún proceso, `False`, sólo el árbol de trabajo principal y un árbol limpio. No hay nada más que mirar fuera de esas rutas (§7): ni claves del registro, ni servicios, ni tareas programadas, ni entradas de inicio. Los informes de `tools/` (`environment.json`, `soak-*.json`, `dpi-probe-*.json`) están donde el responsable los dejó con `--out`; no contienen datos de pantalla, pero son suyos y se borran a mano.

## 9. Lo que comprueba el repositorio de esta guía

`rel_01_the_install_guide_points_at_files_that_exist` (`src/acceptance/tests/repository.rs`) comprueba que cada ruta del repositorio que nombra este documento y [`S4_SESIONES_PENDIENTES.md`](S4_SESIONES_PENDIENTES.md) existe, y `tools/repro/test_install_guide.py` que cada opción de `ommatix`, cada rasgo de compilación, cada opción de las herramientas de Python y cada digest de la guía existe en el código o en [`S0_RESULTADOS.md`](S0_RESULTADOS.md). Si el CLI o una herramienta cambian de nombre, las pruebas fallan hasta que la guía lo recoja. No prueban que las órdenes funcionen en una máquina limpia: eso es la sesión A.

## 10. Límites de compatibilidad

| Límite | Valor | Fuente |
|---|---|---|
| Sistema | Windows 11 x64; un monitor (la salida 0 de DXGI, `--output N`) | ADR-0008 |
| Pantalla | sin rotar, formato BGRA8; una pantalla rotada se rechaza | `README.md` |
| Escala | 100, 125 y 150 %; IT-07 ejecutada el 15 de octubre de 2026 (observación sin entrada; un monitor; [§C.1](S4_SESIONES_PENDIENTES.md)). Fuera del perfil el motor rechaza con `UNSUPPORTED_GEOMETRY` ([ADR-0031](../adr/0031-refuse-scaling-outside-the-dpi-profile.md)) | RNF-07, [`S4_SESIONES_PENDIENTES.md`](S4_SESIONES_PENDIENTES.md) sesión C |
| OCR | Windows OCR `es-ES`; sin recurso a otro idioma | `README.md` |
| Detector | `icon_detect_v3` con una sola clase (rol `unknown`) | `S0_RESULTADOS.md` §4 |
| Entrada | sólo `SendInput`; rechaza primer plano elevado, punto fuera de las ventanas, modificadores pulsados; sin `applicationframehost.exe` | ADR-0007, ADR-0020 |
| Otras plataformas | `screen` y `native-input` (macOS, Linux) son interinos; el motor nunca los deja actuar en vivo | `AGENTS.md` regla 6 |
| Control inteligente de aplicaciones (Smart App Control) | Activado (`(Get-MpComputerStatus).SmartAppControlState` es `On`), Windows puede negarse a ejecutar binarios recién compilados en la máquina, que no van firmados: el error es `os error 4551` / `WinError 4551` («Una directiva de Control de aplicaciones bloqueó este archivo») y el registro `Microsoft-Windows-CodeIntegrity/Operational` anota los eventos 3033 y 3077. En un segundo equipo bloqueó `ommatix.exe`, un ejemplo de pruebas y dos *build scripts*, mientras otros binarios del mismo `target` se ejecutaron: el bloqueo depende de cada archivo y no se puede prever. `tools/repro/environment.py` registra el estado en `machine.smart_app_control`. Esta guía no lo resuelve: desactivar el control es una decisión del operador y firmar el binario no está decidido | [§A.2](S4_SESIONES_PENDIENTES.md) |

## 11. Lo que sigue siendo del responsable

1. **Commit de entrega congelado** y su etiqueta (RNF-08).
2. **Corpus de aceptación** (≥ 300 capturas etiquetadas y las 450 corridas E2E, capítulo 03 §3.5): no existe.
3. **Ejecutar esta guía en una máquina limpia** y archivar el `environment.json` resultante.
4. **Licencias:** la del código y la de los documentos quedaron decididas el 15 de octubre de 2026 (`MIT OR Apache-2.0` y CC BY 4.0; [`S4_REPRODUCIBILIDAD.md`](S4_REPRODUCIBILIDAD.md) §3). Queda la de `DirectML.dll`, que el repositorio no contiene ni redistribuye.
