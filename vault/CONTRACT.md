# Contrato de chispa

Fuente de verdad del producto: qué debe hacer el sistema y las decisiones cerradas en K0. Los límites del proyecto viven solo en `LIMITATIONS.md`; las fuentes y versiones fijadas, en `vault/RESEARCH.md`.

Etiquetas: **[hecho]** observado en esta máquina o en una fuente fijada; **[diseño]** decisión aceptada, aún sin implementar; **[hipótesis]** sin confirmar. Al cerrar K0 no hay comportamiento implementado: todo lo que sigue es [diseño] salvo que diga [hecho].

## 1. Qué es

chispa es un runtime de edge functions multi-tenant hecho desde cero, con dos niveles y un solo contrato de función:

- **Nivel isolate.** Un proceso recibe HTTP, enruta `/<proyecto>/<función>` a la versión desplegada y la ejecuta en un isolate de V8 propio de esa función, con límites de heap, CPU y reloj de pared por invocación, pool tibio, snapshot de arranque, despliegue en caliente, streaming, WebSockets, tareas en segundo plano, funciones programadas, almacenamiento efímero, rutas propias, variables de entorno y secretos por función, y una métrica y un span OTLP por invocación.
- **Nivel microVM.** La misma función, sin cambios, corre dentro de una microVM Firecracker (para cargas largas o agénticas), con restore desde snapshot.

Todo corre en local (Arch Linux, x86-64, 16 GB) sin servicios de pago ni red externa en las pruebas.

## 2. Contrato de función

Una función es un directorio con `function.json` y su código JS o TS. La API es un subconjunto compatible con Supabase Edge Functions:

| API | Comportamiento |
| --- | --- |
| `Deno.serve(handler)` | Registra el handler `(req: Request, info) => Response \| Promise<Response>`. Es la única forma de servir. Llamarlo dos veces es `boot_error`. |
| `Deno.env.get(name)` | Devuelve la variable de entorno o el secreto de la función; `undefined` si no existe. Los nombres con prefijo `CHISPA_` están reservados y nunca se exponen. |
| `Deno.upgradeWebSocket(req)` | Devuelve `{ socket, response }`; `socket` es un `WebSocket` del lado servidor. |
| `EdgeRuntime.waitUntil(promise)` | Mantiene viva la invocación tras responder, hasta que la promesa se resuelve o vence el reloj de pared. |
| `Chispa.pg.query(sql, params?)` | Consulta el Postgres del proyecto (secreto `DATABASE_URL`) y devuelve `{ rows, rowCount }`. Tipos: int2/int4/float4/float8 → number, int8 → string, bool, text/varchar, json/jsonb → valor, timestamptz → string ISO, NULL → null. |
| `Chispa.tmp.writeTextFile(path, text)`, `readTextFile(path)`, `remove(path)` | Almacenamiento efímero bajo `/tmp/` virtual, propio del isolate, con cuota de 64 MiB; se borra al destruir el isolate. Rutas fuera de `/tmp/` o con `..` lanzan `TypeError`. |
| Globales web | `Request`, `Response`, `Headers`, `fetch`, `URL`, `URLPattern`, `ReadableStream` y demás streams, `TextEncoder`/`TextDecoder`, `AbortController`, `Blob`, `console`, `setTimeout`/`setInterval`, `structuredClone`, `crypto.randomUUID`. |

`fetch` saliente solo llega a los `host:port` de la lista `egress` del `function.json`; cualquier otro destino rechaza con `TypeError`. No hay `Deno.connect`, Web Workers ni `node:` modules.

### `function.json`

```json
{
  "entrypoint": "index.ts",
  "tier": "isolate",
  "limits": { "memory_mb": 256, "cpu_ms": 2000, "wall_ms": 150000 },
  "env": { "GREETING": "hola" },
  "verify_jwt": false,
  "egress": [],
  "schedule": null
}
```

Todos los campos son opcionales menos `entrypoint`. `tier` es `isolate` o `microvm`. `schedule` es `null` o `{ "interval_ms": <n≥100> }`. Los valores por defecto de `limits` son los de Supabase (§4); `memory_mb` es al menos 32 y `cpu_ms` y `wall_ms` al menos 1 (D22).

## 3. Arquitectura del nivel isolate

- **Un proceso** `chispa serve`. Un runtime tokio multihilo atiende el HTTP público y el admin (hyper 1.x).
- **W hilos worker** (por defecto 4, `workers` en la configuración). Cada worker tiene un runtime tokio `current_thread` y es dueño de sus `JsRuntime` de deno_core. Un isolate nace, vive y muere en su worker: nunca cambia de hilo.
- **Un isolate atiende una invocación a la vez.** La invocación dura hasta que la respuesta termina (incluido el stream o el WebSocket) y las promesas de `waitUntil` se resuelven. Varias invocaciones concurrentes de una función usan varios isolates, hasta `max_isolates_per_function` (8); el resto espera en cola.
- **Despacho.** El router elige el worker con menos invocaciones activas y, entre los empatados, uno que tenga un isolate tibio libre de esa versión (D20).
- **Vigilante.** Un hilo del proceso revisa cada 5 ms el reloj de CPU de cada worker (`pthread_getcpuclockid` + `clock_gettime`) y llama a `IsolateHandle::terminate_execution` cuando la invocación activa excede su CPU.
- **Contabilidad de CPU.** El worker acumula, por invocación, el delta de `CLOCK_THREAD_CPUTIME_ID` alrededor de cada poll del event loop de ese isolate. Como un worker solo ejecuta un isolate a la vez dentro de un poll, el delta es atribuible. La espera de E/S no cuenta.

## 4. Límites, terminación y errores

| Límite | Defecto | Mecanismo | Respuesta si aún no hubo cabeceras |
| --- | --- | --- | --- |
| Heap | 256 MiB | `v8::CreateParams::heap_limits(0, max)` y `JsRuntime::add_near_heap_limit_callback`, que llama a `terminate_execution` y devuelve un margen (el doble del límite actual) para que V8 no aborte el proceso | `546`, `x-chispa-error: memory_limit_exceeded` |
| CPU | 2000 ms | vigilante (§3) | `546`, `x-chispa-error: cpu_time_exceeded` |
| Reloj de pared | 150000 ms | temporizador tokio por invocación; al vencer, `terminate_execution` si hay JS corriendo y destrucción del isolate | `504`, `x-chispa-error: wall_clock_exceeded` |

Otros errores (los del nivel microVM están en §13): excepción no capturada → `500` `function_error`; falla al cargar el módulo → `503` `boot_error`; función inexistente → `404` `function_not_found`; JWT inválido, ausente o caducado con `verify_jwt` → `401` `invalid_jwt`. El cuerpo de error es siempre JSON `{"error":"<código>"}` con el mismo código que la cabecera.

Si el límite llega con la respuesta ya empezada (stream o WebSocket), la conexión se cierra sin completar el cuerpo y el resultado queda registrado con su código. **Tras cualquier terminación el isolate se destruye**; nunca vuelve al pool.

Resultado (`outcome`) de cada invocación: `ok`, `function_error`, `boot_error`, `cpu_time_exceeded`, `memory_limit_exceeded`, `wall_clock_exceeded`, `invalid_jwt`, `microvm_unavailable`, `microvm_crashed`.

## 5. Aislamiento, variables y secretos

- Un isolate se liga a una sola tripleta (proyecto, función, versión) y nunca se vuelve a ligar a otra. Reciclar es destruir.
- Cada función tiene su propio `JsRuntime` con su contexto, su module map y su loader. El loader solo resuelve especificadores dentro del directorio de la versión de la función; cualquier otro (`file:`, rutas absolutas, `http:`, otras funciones) es `boot_error` o rechazo del `import()` dinámico.
- `Deno.env.get` lee de un mapa que el host entrega al isolate al ligarlo: `env` del `function.json` más los secretos del proyecto. Nada se pone en el entorno del proceso.
- Secretos: `PUT /_chispa/v1/projects/{p}/secrets`. Se guardan en `<data>/projects/<p>/secrets.json` con modo 0600, **el único archivo que puede contener sus valores**. El snapshot se crea en compilación, antes de que exista cualquier secreto.
- **Redacción:** antes de escribir cualquier log, métrica, traza o alerta, el host reemplaza toda aparición literal de un valor de secreto del proyecto por `[REDACTED]`. También redacta lo que la función imprime con `console`.

## 6. Snapshot y pool tibio

- **Snapshot:** solo el runtime base (deno_webidl, deno_web y el bootstrap JS de chispa), creado en `build.rs` con `deno_core::snapshot::create_snapshot` y guardado como `CHISPA_SNAPSHOT.bin` en `OUT_DIR`. Nunca se snapshotea código de usuario. [hecho] en esta máquina un `JsRuntime` desde snapshot se creó en 1.3 ms contra 6.4 ms sin snapshot (deno_core 0.413.0 sin extensiones, release).
- **Pool en blanco:** cada worker mantiene `pool.blank_per_worker` (2) isolates creados desde el snapshot y todavía sin ligar; se reponen en segundo plano. Se crean con el límite de heap por defecto (256 MiB), que V8 fija al crear el isolate y no se puede cambiar después; una función con otro `memory_mb` no usa el pool en blanco: su isolate se crea desde el snapshot al ligarlo, con su propio límite.
- **Pool tibio ligado:** tras una invocación correcta, el isolate vuelve libre a su versión (el estado de módulo de esa misma función persiste, como en Supabase). Caduca a los `pool.idle_ttl_ms` (60000).
- **Desalojo:** LRU cuando hay más de `pool.max_idle_total` (64) isolates libres, o cuando el RSS del proceso supera `pool.rss_high_water_mb` (2048).
- `POST /_chispa/v1/pool/recycle` destruye todos los isolates libres (ligados y en blanco) y responde `{"destroyed": n}`.
- `pool.enabled=false` y `snapshot.enabled=false` existen para medir el arranque en frío.

## 7. Despliegue en caliente

- `PUT /_chispa/v1/projects/{p}/functions/{f}` con `{"files": {"<ruta>": "<contenido>"}}` crea una versión inmutable `n+1` en `<data>/projects/<p>/functions/<f>/versions/<n>/` y responde `{"version": n}` cuando ya está activa.
- Cada función tiene un puntero atómico (`ArcSwap`) a su versión vigente. Una petición captura la versión al ser admitida y termina con ella aunque llegue otra.
- La versión vieja se drena: cuando su cuenta de invocaciones en curso llega a cero, sus isolates se destruyen.
- Toda respuesta lleva `x-chispa-version: <n>` y `x-chispa-invocation-id: <uuid>`.

## 8. Características de plataforma

- **Streaming:** un `Response` con cuerpo `ReadableStream` sale con `Transfer-Encoding: chunked`, cada trozo se envía al llegar, y el límite de CPU sigue vigente mientras el stream esté abierto.
- **WebSockets:** `Deno.upgradeWebSocket` sobre el upgrade de hyper y tokio-tungstenite en el host.
- **Segundo plano:** `EdgeRuntime.waitUntil`.
- **Programadas:** si `schedule.interval_ms` existe, el host invoca la función cada intervalo con `POST /<p>/<f>` y la cabecera `x-chispa-trigger: schedule`. Una ejecución programada que sigue en curso no se solapa con la siguiente.
- **Almacenamiento efímero:** `Chispa.tmp` (§2), respaldado por `<data>/tmp/<isolate-id>/`.
- **Rutas propias:** `PUT /_chispa/v1/projects/{p}/routes` con `{"routes": [{"pattern": "/s/:code", "function": "shortener"}]}`. Una petición `/<p>/<resto>` cuyo primer segmento no es una función se compara, en orden, con los patrones (segmentos literales, `:param` y `*` final). Los parámetros llegan a la función en la cabecera `x-chispa-route-params` (JSON); el host borra esa cabecera si viene del cliente.

## 9. Observabilidad y alertas

- **Por invocación, exactamente un span y un punto de métrica**, exportados por OTLP/HTTP con codificación JSON (`POST /v1/traces` y `POST /v1/metrics`) al `otlp.endpoint` de la configuración, en lotes de hasta 1 s.
  - Span `invoke` (kind SERVER), recurso `service.name=chispa`.
  - Métrica `chispa.invocation`, tipo gauge, unidad `ms`, valor = duración.
  - Ambos llevan los atributos `chispa.project`, `chispa.function`, `chispa.version`, `chispa.invocation_id`, `chispa.duration_ms`, `chispa.cpu_ms`, `chispa.memory_bytes` (heap usado máximo) y `chispa.outcome`.
- **Colector local:** OpenTelemetry Collector Contrib v0.166.0 con receptor `otlp` (http) y exportador `file` que escribe JSON por líneas. [hecho] probado en esta máquina: aceptó OTLP/HTTP JSON y escribió una línea por envío; RSS 217 MB.
- **Logs propios:** `<data>/logs/invocations.jsonl` (una línea por invocación con los mismos campos) y `<data>/logs/console.jsonl` (salida de `console`).
- **Alertas:** reglas en la configuración, evaluadas por el host cada segundo sobre una ventana deslizante por función:

```json
{"alerts": [
  {"name": "high_error_rate", "kind": "error_rate", "threshold": 0.5, "window_ms": 5000, "min_invocations": 4},
  {"name": "high_latency", "kind": "p95_latency_ms", "threshold": 300, "window_ms": 5000, "min_invocations": 4}
]}
```

  Al cruzar el umbral se escribe en `<data>/logs/alerts.jsonl` una línea `{"ts","rule","project","function","state":"firing","value"}`, y `"state":"resolved"` cuando vuelve por debajo. Una regla no se repite como `firing` mientras siga activa.

## 10. Integraciones locales

- **Auth:** JWT HS256 verificado por el host con `jsonwebtoken` y el secreto reservado `CHISPA_JWT_SECRET` del proyecto (claims `sub`, `role`, `exp`). Con `verify_jwt: true`, un token válido pasa a la función como la cabecera `x-chispa-claims` (JSON de los claims; el host borra la que mande el cliente) y uno inválido, ausente o caducado responde 401 sin ejecutar la función.
- **Postgres:** PostgreSQL 18.7 del sistema (`initdb`, `pg_ctl`), arrancado por las pruebas en un directorio temporal con socket Unix y sin TCP. El host conecta con tokio-postgres. [hecho] `initdb` y `pg_ctl` funcionan sin privilegios; RSS 127 MB.
- **Storage y Realtime:** `chispa services` levanta un proceso aparte con un subconjunto compatible:
  - Storage: `POST|GET|DELETE /storage/v1/object/{bucket}/{*path}` y `POST /storage/v1/object/list/{bucket}` (`{"prefix": ""}` → `[{"name": ...}]`), sobre el sistema de archivos, con `Authorization: Bearer <service_key>` obligatorio (401 si falta).
  - Realtime: WebSocket `GET /realtime/v1/websocket?topic=<t>` y `POST /realtime/v1/api/broadcast` con `{"messages": [{"topic","event","payload"}]}` → 202; cada suscriptor del tópico recibe un frame de texto `{"topic","event","payload"}`.
  - Las funciones los alcanzan con `fetch` (URL y clave como secretos del proyecto, destino en `egress`).

## 11. Funciones de ejemplo (`examples/`)

| Ejemplo | Qué hace |
| --- | --- |
| `mcp-server` | Servidor MCP sin estado, revisión `2026-07-28` (Streamable HTTP, JSON-RPC 2.0 por POST): `server/discover`, `tools/list` con una herramienta `add` y `tools/call` que suma; resultados con `resultType: "complete"`. |
| `static-site` | Sirve `index.html`, `style.css` y `404` con `Content-Type` correcto y `ETag`; responde 304 a `If-None-Match`. |
| `url-shortener` | `POST` crea un código guardado en Postgres; `GET /<p>/s/:code` (ruta propia) responde 302 a la URL original; código desconocido → 404. |
| `ai-inference` | Llama por `fetch` a un llama-server local (llama.cpp) con SmolLM2-135M-Instruct Q8_0, `temperature: 0`, `seed: 42`, `max_tokens: 16`, y devuelve `{"completion","completion_tokens"}`. |

## 12. CLI e inspector

Un binario `chispa` (clap 4):

| Comando | Qué hace |
| --- | --- |
| `chispa serve --config <archivo> --data <dir> [--inspect <addr> --inspect-function <p>/<f>]` | Levanta el runtime. Público por defecto en `127.0.0.1:9700`, admin en `127.0.0.1:9701`. |
| `chispa deploy --admin <url> --project <p> --function <f> <dir>` | Sube el directorio como nueva versión e imprime `deployed <p>/<f> v<n>`. |
| `chispa secrets set --admin <url> --project <p> NAME=VALUE...` | Guarda secretos e imprime `secrets set <p>: NAME,...` (nunca valores). |
| `chispa logs --data <dir> [--project <p>] [--function <f>] [-n <N>] [--follow]` | Imprime una línea por invocación: `<ts RFC3339> <p>/<f> v<n> <status> <outcome> <duration_ms>ms id=<uuid>` y, para `console`, `<ts> <p>/<f> v<n> console.<level>: <mensaje>`. |
| `chispa services --listen <addr> --data <dir> --service-key <k>` | Storage y Realtime locales (§10). |
| `chispa microvm build-image --out <dir>` | Construye el rootfs del invitado (§13). |
| `chispa guest` | Modo agente dentro de la microVM; también se activa solo si el proceso es PID 1. |

**Inspector:** con `--inspect`, el servidor expone el protocolo de DevTools como `deno --inspect`: `GET /json/version`, `GET /json/list` (con `webSocketDebuggerUrl`) y un WebSocket por sesión, unido al `JsRuntimeInspector` de deno_core del isolate de la función indicada. Mientras haya una sesión de inspector, esa función corre con un solo isolate y sin límites de CPU ni de reloj de pared (un breakpoint los vencería).

## 13. Nivel microVM

- **Firecracker v1.18.0** (binario oficial x86_64) y kernel invitado **vmlinux-6.18.62** de los artefactos de CI de Firecracker, ambos descargados por `scripts/fetch-deps.sh` con sha256 fijado a `.cache/deps/`.
- **Rootfs:** imagen ext4 creada sin privilegios con `mkfs.ext4 -d <dir> -E root_owner=0:0`, con el binario `chispa` como `/sbin/init`, sus bibliotecas dinámicas (de `ldd`) y los directorios vacíos `/dev`, `/proc`, `/sys` y `/tmp` (sin `/dev` el kernel no monta devtmpfs). Unidad raíz de solo lectura; `/tmp` es tmpfs. [hecho] esta forma de rootfs arrancó en esta máquina sin sudo.
- **Agente invitado:** `chispa guest` monta `/proc`, `/dev` y `/tmp`, levanta el nivel isolate con un solo worker y escucha HTTP sobre vsock (puerto 5000). La función, su `env` y sus secretos llegan por vsock después del arranque o del restore.
- **Transporte:** vsock híbrido de Firecracker: el host conecta al socket Unix `uds_path`, envía `CONNECT 5000\n`, lee `OK <puerto>\n` y habla HTTP/1.1. **Sin TAP ni red** en la microVM. [hecho] vsock y arranque probados sin sudo.
- **Snapshot y restore:** tras el primer arranque y antes de cargar ninguna función, el host pausa la VM (`PATCH /vm {"state":"Paused"}`) y crea un snapshot `Full` (`PUT /snapshot/create`). Las VMs siguientes se restauran con `PUT /snapshot/load` (`mem_backend` tipo `File`, `resume_vm: true`, `vsock_override` con un `uds_path` nuevo). [hecho] restore en 10 ms en esta máquina con una VM de 128 MiB.
- **Recursos:** 1 vCPU y 256 MiB por microVM, máximo 3 a la vez; dentro, el heap de la función tiene el límite de su `function.json` acotado a 128 MiB.
- **Enrutamiento:** una función con `tier: "microvm"` se atiende reenviando la petición por vsock a su VM (una VM por versión de función). Mismo contrato, mismos códigos de error y las mismas cabeceras `x-chispa-*`. Además: sin configuración `microvm` o sin `/dev/kvm` → `503` `microvm_unavailable`; si la VM muere durante la invocación → `502` `microvm_crashed`, la VM se descarta y la siguiente petición restaura otra.
- **Eventos:** `<data>/microvm/events.jsonl` con `{"ts","vm","pid","event","ms"}`, `event` ∈ `boot`, `snapshot_created`, `restored`, `stopped`, `crashed`. `POST /_chispa/v1/microvm/recycle` detiene todas las VMs (la siguiente petición restaura desde snapshot) y responde `{"stopped": n}`.
- **Sin jailer:** el jailer necesita root (chroot, mknod, cgroups); Firecracker corre con su filtro seccomp por defecto.
- **Permisos:** si `/dev/kvm` no existe o no es legible y escribible por el usuario, los criterios del nivel microVM salen con 77. Ningún criterio necesita sudo, cgroups delegados ni TAP.

## 14. Configuración y disco

`chispa serve --config chispa.json --data <dir>`. Claves (todas opcionales): `listen`, `admin_listen`, `workers`, `max_isolates_per_function`, `pool.{enabled, blank_per_worker, idle_ttl_ms, max_idle_total, rss_high_water_mb}`, `snapshot.enabled`, `otlp.endpoint` (sin valor: no exporta), `alerts`, `microvm.{firecracker_bin, kernel, rootfs, max_vms, mem_mib, vcpus}`.

```
<data>/projects/<p>/secrets.json                      0600; único archivo con valores de secretos
<data>/projects/<p>/routes.json
<data>/projects/<p>/functions/<f>/versions/<n>/...    inmutable
<data>/projects/<p>/functions/<f>/current             número de versión vigente
<data>/logs/{invocations,console,alerts}.jsonl
<data>/tmp/<isolate-id>/
<data>/microvm/                                       sockets, snapshots, logs de Firecracker
```

## 15. Pruebas

- **Tests junto al código:** `cargo test --workspace` (unitarios y de integración en Rust). No necesitan servicios externos, KVM ni red; son los que corre el CI.
- **Comando único de chequeo:** `make check` = `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test` y comprobación de sintaxis de `acceptance/*.py`. Sale con 0 aunque no haya workspace todavía.
- **Aceptación:** `acceptance/<nombre>.py`, Python 3 solo con la biblioteca estándar, con un ayudante común `acceptance/harness.py` (compila con `cargo build --release` si falta el binario, elige puertos libres, arranca y para procesos, cliente HTTP y WebSocket mínimo, y llama a `scripts/fetch-deps.sh` si falta una dependencia en `.cache/deps/`). Cada script escribe sus artefactos crudos en `target/acceptance/<nombre>/` (con el directorio de datos del runtime en `target/acceptance/<nombre>/data/`) y sale con 0 si pasa, 1 si falla y 77 solo si falta `/dev/kvm` en los del nivel microVM.
- **Secretos canario:** las pruebas usan valores que empiezan con `chispa-canary-` seguidos de 16 hex, para que cualquier verificador pueda buscarlos.
- Los artefactos y umbrales de cada script:

| Script | Criterio | Artefactos y umbral |
| --- | --- | --- |
| `routing.py` | Petición a `/<p>/<f>` devuelve la respuesta exacta | `responses.jsonl`: `{"path","expected_status","status","expected_body","body"}` |
| `cpu_limit.py` | Bucle infinito cortado con 546 `cpu_time_exceeded`; otra función sigue sana durante y después | `requests.jsonl`: `{"fn","t_send","t_recv","status","error","body"}`; `pids.json` `{"before","after"}` (PID del `Popen`). Función abusiva con `cpu_ms: 200`; la sana recibe ≥ 20 peticiones durante el corte y ≥ 5 después, todas 200 |
| `heap_limit.py` | Reserva sin límite cortada con 546 `memory_limit_exceeded`; mismo PID | `requests.jsonl`, `pids.json`; función con `memory_mb: 64` |
| `wall_clock.py` | E/S de 600 ms con `cpu_ms: 200` termina 200; espera de 3000 ms con `wall_ms: 1500` → 504 | `requests.jsonl` |
| `isolation.py` | Ningún intento de leer globals, env, secretos, módulos ni estado de otro proyecto filtra datos, antes y después de reciclar | `attempts.jsonl`: `{"probe","phase":"before\|after_recycle","leaked","observed"}` |
| `secrets_scan.py` | Ningún valor canario en logs, métricas, trazas, alertas ni snapshot | `scanned.json`: `{"files": [...], "hits": [...]}`; recorre `target/acceptance/` y `target/release/build/chispa-*/out/CHISPA_SNAPSHOT.bin`, excepto `*/secrets.json` |
| `cold_start.py` | Mejora de arranque en frío ≥ 2.0× | `samples.json`: `{"cold_ms": [20], "warm_ms": [20]}`. Frío = `pool.enabled=false`, `snapshot.enabled=false`; tibio = ambos activos; cada muestra es la primera invocación de una función recién desplegada; latencia medida en el cliente; mejora = mediana(frío) / mediana(tibio) |
| `hot_deploy.py` | Cero peticiones fallidas o perdidas; cada respuesta es de la versión vigente al empezar | `requests.jsonl`: `{"t_send","t_recv","status","version","error"}`; `deploys.jsonl`: `{"version","t_start","t_ack"}`. 8 clientes concurrentes, 5 despliegues cada 500 ms tras 1 s de carga, 1 s de cola. Regla: la versión `v` de una respuesta cumple `t_ack(v) ≤ t_recv` y no existe `v' > v` con `t_ack(v') < t_send` |
| `streaming.py` | Primer trozo antes del final; contenido exacto; CPU vigente con stream abierto | `chunks.json`: `{"first_chunk_ms","total_ms","body","expected_body","cpu_stream_status","cpu_stream_completed"}`. 5 trozos cada 200 ms: `first_chunk_ms ≤ 400` y `total_ms ≥ 800`; el stream que gira en CPU con `cpu_ms: 200` no se completa y queda `cpu_time_exceeded` en `invocations.jsonl` |
| `websocket.py`, `background.py`, `scheduled.py`, `ephemeral_fs.py`, `custom_routes.py` | Un test por característica, salida exacta | `result.json`: `{"expected","observed"}` |
| `otel.py` | Exactamente un span y un punto de métrica por invocación con todos los atributos | `collector.jsonl` (copia de la salida del colector) e `invocations.json` `{"ids": [...]}` (de `x-chispa-invocation-id`), con al menos 10 invocaciones e incluidas fallas por límite |
| `alerts.py` | Falla inyectada dispara la alerta | `alerts.jsonl` (copia) y `expected.json` `{"rules": ["high_error_rate","high_latency"]}` |
| `auth.py`, `postgres.py`, `storage_realtime.py` | JWT válido, inválido y caducado; filas esperadas; Storage y Realtime | `result.json` |
| `example_mcp.py`, `example_site.py`, `example_shortener.py`, `example_ai.py` | Ejemplos de extremo a extremo | `result.json` |
| `cli.py` | `serve`, `deploy`, `logs` con la línea esperada | `cli.json`: `{"commands": [{"argv","exit","stdout"}]}` |
| `inspector.py` | Un cliente CDP conecta, pone un breakpoint y recibe `Debugger.paused` | `cdp.jsonl` (mensajes crudos recibidos) |
| `microvm_parity.py` | Misma respuesta en isolate y en microVM; restore desde snapshot responde | `result.json`: `{"isolate","microvm","restored"}`; 77 sin KVM |
| `microvm_memory.py` | Exceso de memoria en una VM no afecta host ni otras VMs | `result.json`, `pids.json`; 77 sin KVM |
| `privileges.py` | Ningún criterio exige sudo, cgroups ni TAP | `result.json`: archivos revisados y coincidencias. Busca `sudo`, `TUNSETIFF`, `ip tuntap`, `ip link add` y `/sys/fs/cgroup` en el texto de `acceptance/`, `scripts/` y `crates/`, comentarios incluidos: esas cadenas no se escriben ahí |
| `suite.py` | Todo el conjunto corre sin red externa bajo el tope de RSS | `rss.json`: `{"netns","cap_bytes","peak_bytes","samples": [bytes],"scripts": {nombre: código}}`, cada muestra un entero en bytes. Corre todos los scripts dentro de `unshare -rn` (con `lo` arriba) y, dentro, de un segundo `unshare --user --map-user=<uid> --map-group=<gid>` para no ser root (Postgres no arranca como root); muestrea cada 100 ms la suma del RSS de su árbol de procesos. Tope: 3 GiB |

## 16. Decisiones cerradas

Cada decisión delegada por la idea (D01–D14, en su orden) y las que abrió el diseño (D15 en adelante).

**D01. Lenguaje de implementación.**
Decisión: Rust 2024 (rustc 1.98.1) para runtime, CLI y agente invitado; TypeScript para los tipos de la API de funciones (`types/chispa.d.ts`) y los ejemplos; Python 3 de la biblioteca estándar para los scripts de aceptación.
Razón: la vacante pide Rust y TypeScript; deno_core y Firecracker son Rust; Python sin pip es lo que hay en la máquina para scripts sin dependencias.

**D02. Arquitectura interna.**
Decisión: un solo proceso con W hilos worker (4 por defecto), cada uno con tokio `current_thread`; cada isolate fijo a su worker de por vida, una invocación por isolate a la vez, y un hilo vigilante para CPU (§3).
Razón: `JsRuntime` no es `Send`; un proceso con isolates es el modelo de Workers y del edge-runtime de Supabase; el aislamiento fuerte por proceso lo da el nivel microVM, no procesos por tenant.

**D03. Cómo embeber V8 y cómo se aplican los límites.**
Decisión: deno_core 0.413.0 (V8 150.4.0 vía deno_v8 0.5.0) con deno_webidl 0.260.0 y deno_web 0.291.0; `Request`/`Response`/`Headers`/`fetch` propios en JS sobre los streams de deno_web y un op Rust de salida; heap con `heap_limits` + `add_near_heap_limit_callback`; CPU con vigilante + `terminate_execution`; reloj de pared con temporizador tokio (§4).
Razón: [hecho] compilado y ejecutado en esta máquina: el vigilante cortó `while(true){}` a 199 ms de CPU, el corte por heap a 32 MiB dejó el proceso vivo y `cancel_terminate_execution` reutilizó el isolate; deno_fetch arrastraría deno_fs, deno_io, deno_tls y deno_permissions sin aportar control sobre el streaming ni la contabilidad de CPU.

**D04. Snapshots, tamaño del pool y desalojo.**
Decisión: snapshot solo del runtime base en `build.rs`; 2 isolates en blanco por worker, con el heap por defecto (las funciones con otro `memory_mb` crean el suyo desde el snapshot); isolates ligados libres hasta 60 s; máximo 64 libres; desalojo LRU y por RSS > 2048 MiB (§6).
Razón: snapshotear código de usuario capturaría estado y secretos; el snapshot base ya da la mejora medida (1.3 ms contra 6.4 ms) y 8 isolates en blanco cuestan poco en 16 GB.

**D05. Despliegue en caliente, versionado y drenado.**
Decisión: versiones inmutables numeradas, puntero `ArcSwap` por función, versión capturada al admitir la petición y drenado por cuenta de invocaciones en curso (§7).
Razón: es el mecanismo mínimo que garantiza que una petición en curso termina con su versión y que ninguna se pierde durante el cambio.

**D06. Integración con Firecracker.**
Decisión: Firecracker v1.18.0 sin jailer, kernel vmlinux-6.18.62 de su CI, rootfs ext4 sin privilegios con `chispa guest` como init, vsock híbrido sin TAP, snapshot `Full` tras el arranque y restore con `vsock_override` (§13).
Razón: [hecho] en esta máquina `/dev/kvm` es accesible al usuario y arranque, vsock, snapshot y restore funcionaron sin sudo; TAP y jailer exigirían root, y 6.18 es un kernel invitado soportado por Firecracker hasta 2028.

**D07. Equivalentes locales de Auth, Postgres, Storage y Realtime.**
Decisión: JWT HS256 verificado por el host; PostgreSQL 18.7 del sistema por socket Unix; Storage y Realtime como subconjuntos compatibles en `chispa services` (§10). Sin Supabase CLI ni Docker.
Razón: el Supabase CLI levanta una decena de contenedores y necesita red para bajar imágenes, en contra de "sin red externa"; Postgres solo usa 127 MB medidos.

**D08. Métricas, trazas y alertas.**
Decisión: OTLP/HTTP JSON a un OpenTelemetry Collector Contrib v0.166.0 local con exportador `file`; un span y un punto de gauge por invocación; alertas evaluadas por el host y escritas en `alerts.jsonl` (§9).
Razón: [hecho] el colector aceptó OTLP/HTTP JSON y escribió JSON por líneas en esta máquina; escribir OTLP JSON a mano evita la deriva de versiones de los crates de OpenTelemetry y Prometheus/Alertmanager no está instalado.

**D09. CLI e inspector.**
Decisión: un binario `chispa` con clap 4 y los subcomandos de §12; inspector compatible con DevTools (`/json/version`, `/json/list`, WebSocket) sobre `JsRuntimeInspector` de deno_core.
Razón: es la forma de `deno --inspect`, que es lo que usa el Supabase CLI; deno_core 0.413.0 trae el inspector y las sesiones locales.

**D10. Umbrales numéricos.**
Decisión: por defecto 256 MiB, 2000 ms de CPU y 150 s de reloj de pared; mejora de arranque en frío ≥ 2.0×; despliegue con 8 clientes y 5 versiones; tope de RSS de todo el conjunto 3 GiB; máximo 3 microVMs de 256 MiB; los límites pequeños de cada prueba están en la tabla de §15.
Razón: los defectos son los publicados por Supabase; 2.0× queda bajo la mejora medida de 4.8× solo en la creación del isolate; 3 GiB cubre lo medido (Postgres 127 MB, colector 217 MB, llama-server 196 MB, 3 VMs de 256 MiB y el runtime) dentro de los ~6 GB libres de la máquina.

**D11. Orden de construcción.**
Decisión: K1 núcleo del nivel isolate (contrato, límites, aislamiento, secretos, pool, despliegue); K2 plataforma (streaming, WebSockets, segundo plano, programadas, efímero, rutas, OTel, alertas, integraciones, ejemplos, CLI e inspector); K3 nivel microVM, medición de RSS sin red y documentación final.
Razón: todo lo demás depende del núcleo de isolates, y el nivel microVM reutiliza ese mismo runtime como agente invitado.

**D12. Herramientas de prueba y de carga.**
Decisión: `cargo test` para los tests junto al código; scripts de aceptación en Python estándar con hilos para la carga (8 clientes) y un cliente WebSocket propio; `unshare -rn` para probar sin red.
Razón: oha, wrk, k6 y websocat no están instalados y no hay pip; [hecho] `unshare -rn` más un `unshare --user` anidado funciona sin privilegios, deja `/dev/kvm` accesible y en él arrancaron Postgres y una microVM Firecracker.

**D13. Modelo de inferencia local.**
Decisión: SmolLM2-135M-Instruct Q8_0 (GGUF de bartowski, revisión `09816acd5d99df7be770d85ea30822623dab342c`, sha256 `5a1395716f7913741cc51d98581b9b1228d80987a9f7d3664106742eb06bba83`) servido por el llama-server del sistema.
Razón: [hecho] en esta máquina respondió en local con 196 MB de RSS; es el más pequeño que sigue instrucciones y Supabase también delega los LLM a un servidor local (Ollama o llamafile).

**D14. Huecos que K0 podía cerrar.**
Decisión: se cerraron los códigos y límites de Supabase (546 `WORKER_RESOURCE_LIMIT`, 504, 401; 256 MB, 2 s de CPU sin E/S, 150/400 s) y la versión vigente de MCP; quedan abiertos, y anotados en `vault/RESEARCH.md`, cómo recicla Supabase sus workers, sus cifras de cold start, los detalles de Deno Deploy, workerd, Vercel Edge y Fastly, y el proceso de entrevista.
Razón: lo cerrado cambia el diseño (códigos de error, defectos, ejemplo MCP); lo abierto no cambia ningún criterio y no tiene fuente primaria pública.

**D15. Códigos de error de límites.**
Decisión: 546 para CPU y heap y 504 para reloj de pared, con `x-chispa-error` y cuerpo JSON (§4).
Razón: son los códigos documentados por Supabase, así que el contrato es el mismo que espera un cliente suyo.

**D16. Contrato de función.**
Decisión: `Deno.serve`, `Deno.env.get`, `Deno.upgradeWebSocket` y `EdgeRuntime.waitUntil`, más `Chispa.pg` y `Chispa.tmp` (§2).
Razón: una función de Supabase corre sin cambios en los dos niveles, y lo que Supabase resuelve con npm y TCP se cubre con ops del host.

**D17. MCP sin estado.**
Decisión: el ejemplo implementa la revisión 2026-07-28 (sin `initialize`, con `server/discover`).
Razón: [hecho] la especificación fijada quitó las sesiones y el handshake; un servidor sin estado encaja con una edge function.

**D18. Licencia y visibilidad.**
Decisión: repositorio pensado como público, con licencia MIT.
Razón: el propósito es evidencia abierta y gratuita; MIT es la licencia de deno_core y de edge-runtime.

**D19. Evidencia de cada K.**
Decisión: los checkers escriben el resultado medido de cada criterio; ningún mini sprint afirma resultados.
Razón: los mini sprints no ejecutan pruebas, así que solo el checker puede decir qué se midió.

**D20. Despacho por carga antes que por isolate tibio.**
Decisión: el router elige el worker con menos invocaciones activas y solo desempata por isolate tibio libre (k1-03).
Razón: un worker ejecuta un solo isolate a la vez dentro de un poll; si el router prefiriera siempre el isolate tibio, una función sana cuyo isolate libre vive en el worker de una función que gira en CPU esperaría hasta el corte, y `cpu_limit.py` exige que siga respondiendo durante el corte. El costo es algún arranque en frío más bajo carga.

**D21. El temporizador de reloj de pared corre en el runtime del servidor.**
Decisión: el temporizador tokio de cada invocación vive en el runtime multihilo que atiende HTTP, no en el `current_thread` del worker; al vencer marca `wall_clock_exceeded`, llama a `terminate_execution` sobre el isolate y responde 504 sin esperar al worker, que destruye el isolate en cuanto recupera el control (k1-03).
Razón: mientras un isolate ejecuta JS su worker no atiende sus propios temporizadores, así que un temporizador en el worker no podría cortar JS en ejecución cuando `wall_ms` < `cpu_ms`.

**D22. Heap mínimo de 32 MiB.**
Decisión: un despliegue con `limits.memory_mb` < 32 se rechaza (k1-03).
Razón: si el heap no alcanza para crear el isolate desde el snapshot, V8 se queda sin memoria antes de que exista el callback de heap y aborta el proceso [hipótesis]; 32 MiB es el límite con el que se midió una creación y un corte sin caída (`vault/RESEARCH.md` §1); no se midieron límites menores.

**D23. Secretos por proyecto, cambio por generación y escritura parcial.**
Decisión: un `PUT .../secrets` agrega o reemplaza los nombres dados y conserva los demás; un secreto con el mismo nombre que una entrada de `env` del `function.json` gana. Cada cambio de secretos de un proyecto tiene un número de generación; un isolate recuerda la generación con la que se ligó y, si ya no es la vigente, no vuelve al pool al terminar su invocación (los libres se destruyen en el momento del cambio). El redactor también se aplica a los mensajes de error que el host escribe en su stderr (k1-04).
Razón: `chispa secrets set NAME=VALUE...` nombra solo algunos secretos, así que reemplazar el mapa entero borraría los otros; la generación cubre el isolate que estaba ocupado cuando cambió el secreto, que de otro modo volvería libre con el valor viejo; el stderr del proceso acaba en archivos de las pruebas, que `secrets_scan.py` recorre.

**D24. Tope de libres por proceso, desalojo por worker y reposición del pool en blanco.**
Decisión: `pool.max_idle_total` cuenta los isolates ligados libres de todo el proceso con un contador compartido; el worker cuya devolución pasa el tope desaloja sus propios libres, del menos usado recientemente al más. El desalojo por RSS (`/proc/self/statm`) lo hace cada worker sobre sus ligados libres, tras cada devolución y en un barrido periódico (cada `min(idle_ttl_ms, 1000)` ms) que también aplica la caducidad. Los isolates en blanco no cuentan para el tope ni se desalojan por RSS, y tras `POST /_chispa/v1/pool/recycle` se reponen en segundo plano (k1-05).
Razón: los isolates no salen de su worker (§3), así que ningún worker puede destruir los de otro; un contador compartido mantiene el tope global sin mensajes entre workers. El pool en blanco es de tamaño fijo y pequeño (`blank_per_worker` por worker) y se repondría enseguida, así que desalojarlo solo cambiaría memoria por creaciones.

**D25. Admisión y drenado de una versión reemplazada.**
Decisión: una petición queda admitida cuando su versión, leída del `ArcSwap`, suma una invocación en curso; una versión ya reemplazada no admite más y la petición vuelve a leer el puntero, así que recibe la nueva. La versión vieja queda drenada cuando, reemplazada, su cuenta llega a cero (en el despliegue mismo si no tenía nada en curso): cada worker destruye sus isolates libres de esa versión y uno que se libere después tampoco vuelve al pool. Los despliegues de todo el proceso se serializan con un solo candado, que basta para que los números de una función sean consecutivos (k1-06).
Razón: sin rechazar la admisión tras el reemplazo, una petición que leyó el puntero justo antes del cambio podría sumarse a una versión ya drenada y ligar un isolate que nadie destruiría; la petición sigue capturando una sola versión y la usa hasta terminar.

**D26. Detalles de WebSockets, programadas y rutas propias.**
Decisión: (1) WebSocket: el host hace el handshake (101 con `Sec-WebSocket-Accept`) solo si la función devolvió la respuesta de `Deno.upgradeWebSocket` y la petición traía `Upgrade: websocket`; el evento `open` llega cuando hyper entregó la conexión, cerrar el cliente o perder la conexión llega como `close` (1006 si no hubo frame de cierre), y terminar la invocación (por fin del socket o por un límite) cierra la conexión. La línea de `invocations.jsonl` se escribe al cerrar el socket, con estado 101. (2) Programadas: la primera ejecución llega un intervalo después del despliegue (o del arranque del proceso); el intervalo se relee de la versión vigente antes de cada espera; una ejecución que dura más que el intervalo retrasa la siguiente, que sale en cuanto termina, y los ticks perdidos no se recuperan. (3) Rutas propias: un `PUT` reemplaza la lista entera del proyecto y responde `{"routes": n}`; `:param` captura un segmento no vacío, `*` final captura el resto (cero o más segmentos) bajo la clave `"*"`, y los valores llegan tal como vienen en la ruta, sin decodificar `%xx`; un patrón inválido o un nombre de función inválido es 400; una ruta que apunta a una función no desplegada responde 404 `function_not_found` (k2-02).
Razón: §8 no fija estos casos y cada uno necesita una respuesta concreta para que los criterios sean exactos; las elecciones son las más simples que cumplen §8 (sin solapamiento y versión vigente en las programadas, orden de coincidencia y cabecera solo del host en las rutas).

**D27. Detalles del exportador OTLP y de las alertas.**
Decisión: (1) OTLP: cada span y cada punto se redactan con los secretos de su proyecto al encolarse; cada segundo, y una vez más al recibir SIGTERM o SIGINT, la cola entera sale en un `POST /v1/traces` y un `POST /v1/metrics` (un solo recurso y un solo scope `chispa`), con el cliente HTTP bloqueante propio en `spawn_blocking`; un envío que falla se registra en stderr y su lote se descarta. `traceId` y `spanId` salen de UUID v4 (32 y 16 hex); `chispa.version` y `chispa.memory_bytes` son `intValue`, `chispa.duration_ms` y `chispa.cpu_ms` son `doubleValue`; el span lleva `status.code` 1 si `outcome` es `ok` y 2 si no; el punto lleva el inicio y el fin de la invocación. Tras vaciar el lote el proceso sale sin esperar a las invocaciones en curso. (2) Alertas: la muestra de una invocación se toma al terminar (con su duración del host y su `outcome`); una regla cruza cuando la ventana tiene al menos `min_invocations` y el valor es estrictamente mayor que `threshold`, y cualquier otro caso, también una ventana con menos invocaciones que el mínimo, la resuelve si estaba en `firing`; `p95_latency_ms` es el percentil 95 por rango más cercano; `value` es el valor de la ventana en esa evaluación (0 si está vacía); sin reglas no se crea `alerts.jsonl` (k2-03).
Razón: §9 no fija estos casos; sin crates de OpenTelemetry (D08) el exportador más simple reusa el cliente HTTP de la CLI, y una ventana sin el mínimo no puede sostener una alerta activa.

**D28. Detalles de `fetch`, Auth, `Chispa.pg` y `chispa services`.**
Decisión: (1) `fetch`: el host compara el `host:port` de la URL (puerto 80 si falta, host sin distinguir mayúsculas) con `egress` antes de conectar; un `egress` que no sea `host:port` rechaza el despliegue; la petición corre en el runtime multihilo del servidor, con una conexión HTTP/1.1 por petición, y no sigue redirecciones. (2) Auth: `Authorization: Bearer <jwt>` (esquema sin distinguir mayúsculas), HS256, `exp` obligatorio y sin margen, `aud` sin comprobar; un proyecto sin `CHISPA_JWT_SECRET` responde 401 a toda petición de una función con `verify_jwt`; el 401 se registra como invocación `invalid_jwt` con CPU 0; las ejecuciones programadas no se verifican. (3) `Chispa.pg`: el secreto `DATABASE_URL` se lee al ligar el isolate; la conexión del proyecto vive en el runtime multihilo y se reabre si se cerró o si cambió la URL; cada parámetro se convierte al tipo que Postgres infiere para su `$n`; `timestamptz` sale en RFC 3339 UTC con milisegundos, como `Date.prototype.toISOString`; un error de Postgres llega como `Error` con mensaje `<mensaje> (<SQLSTATE>)`. (4) `chispa services`: `POST` de un objeto lo crea o reemplaza y responde `{"Key":"<bucket>/<ruta>"}`, `DELETE` responde `{"message":"deleted"}`, un objeto inexistente es 404 `{"error":"not_found"}`; `list` devuelve las entradas (archivos y directorios) directamente bajo el directorio `prefix`, ordenadas; `POST .../object/list/{bucket}` es siempre listado; los nombres de bucket siguen la regla de los de proyecto (`[A-Za-z0-9_-]`, 1 a 64); la clave se exige en Storage y en el `POST` de broadcast, no en el WebSocket; el suscriptor queda registrado antes de responder 101, y el broadcast responde 202 sin cuerpo (k2-04).
Razón: §2 y §10 no fijan estos casos y cada uno necesita una respuesta concreta para que los criterios sean exactos; correr la E/S en el runtime multihilo evita que un worker ocupado con otro isolate detenga el `fetch` o la conexión de Postgres que comparten varios isolates; registrar el suscriptor antes del 101 evita que un broadcast enviado justo después del handshake se pierda.

**D29. Importación de texto y detalles de los ejemplos.**
Decisión: (1) El loader carga como cadena cualquier archivo de la función importado `with { type: "text" }` (`ModuleType::Text` de deno_core), sea cual sea su extensión; así `static-site` sirve sus `index.html`, `style.css` y `404.html` sin una API de archivos. (2) `static-site`: `/` y `/index.html` son `index.html`; el `ETag` es fuerte (FNV-1a de los bytes UTF-8 y la longitud); `If-None-Match` se compara con la comparación débil de RFC 9110 y `*` coincide; una ruta desconocida es `404.html` con 404 y nunca 304. (3) `mcp-server`: valida `Origin` (si viene, debe ser el mismo host), exige `MCP-Protocol-Version`, `Mcp-Method` y, en `tools/call`, `Mcp-Name` iguales al cuerpo (400 `-32020`), responde 400 `-32022` con `data.supported` a otra versión, 404 `-32601` a un método desconocido (como pide `streamable-http.mdx`), `-32602` a una herramienta desconocida y 202 sin cuerpo a una notificación; `server/discover` y `tools/list` llevan `ttlMs: 60000` y `cacheScope: "public"`, y todo resultado lleva `serverInfo` en `_meta`. (4) `url-shortener`: `POST` responde 201 `{"code"}` con 8 hex aleatorios (otro código si choca la clave primaria), solo acepta URLs `http:` o `https:` (400 `invalid_url`), guarda la forma normalizada de `URL.href` y responde 302 con `Response.redirect`; un código desconocido es 404 `{"error":"not_found"}`. (5) `ai-inference`: sin `AI_URL` responde 500 `ai_url_not_set`, una respuesta no 2xx de llama-server es 502 `upstream_error`, y su `egress` por defecto es `127.0.0.1:8080`, el puerto por defecto de llama-server (k2-05).
Razón: §2 no da a la función acceso a sus propios archivos y §11 pide un sitio estático; la importación de texto ya existe en deno_core, no amplía lo que el loader puede leer (sigue confinado al directorio de la versión) y evita duplicar el contenido en el código. Los demás detalles son los que la especificación MCP fijada y §11 dejan abiertos y necesitan una respuesta concreta para que los criterios sean exactos.

**D30. Detalles de `chispa logs` y del inspector.**
Decisión: (1) `chispa logs` imprime todas las líneas si no hay `-n`; `duration_ms` sale redondeado a entero; las líneas se ordenan por `ts` como texto (su ancho es fijo) y, en un empate, la de `console` va antes que la de su invocación; `--follow` relee los dos archivos cada 200 ms y solo imprime líneas completas. (2) Inspector: un solo destino, la función de `--inspect-function`, con un id UUID fijo durante la vida del proceso; su isolate vive en el worker 0, se crea al abrir la primera sesión y se liga en la primera invocación. Con una sesión abierta, las invocaciones de esa función van todas a ese isolate, de una en una (un semáforo de un permiso), sin límite de CPU ni de reloj de pared; el isolate sobrevive a una excepción, y uno que se liga a otra versión o a otra generación de secretos, o que termina por un límite o un error de arranque, se reemplaza y cierra las sesiones abiertas. Los módulos se nombran `file:///<p>/<f>/<ruta>` en vez de por su ruta en disco. (k2-06)
Razón: §12 no fija estos casos. Sin `-n` lo menos sorprendente es no recortar; un solo isolate en un solo worker es lo que §12 pide y evita sesiones partidas entre isolates; la URL estable hace que un breakpoint puesto por URL valga para cualquier versión y que las trazas no muestren el directorio de datos.

**D31. Detalles del agente invitado y del gestor de VMs.**
Decisión: (1) Invitado: `chispa guest` corre como PID 1 (o con el subcomando), monta `proc`, `devtmpfs`, `sysfs` y `tmpfs` en `/tmp`, reabre `/dev/console` como stdin, stdout y stderr, recoge huérfanos con `SIGCHLD` + `waitpid(-1, WNOHANG)` y usa `/tmp/data/` como directorio de datos, con `invocations.jsonl` y `console.jsonl` como enlaces a `/dev/console`: sus logs, redactados con los secretos que recibió, salen por la consola serie al `firecracker.log` de la VM. Corre con 1 worker, 1 isolate por función y sin pool en blanco. `PUT /_guest/function` recibe `{"project","function","files","secrets"}` (el `env` viaja en el `function.json` de `files`); el invitado reescribe `function.json` con `tier: "isolate"`, `schedule: null` y `limits.memory_mb` = mín(valor o 256, 128). Toda otra petición va a la única función desplegada en esa VM, sin volver a verificar el JWT y conservando `x-chispa-route-params`, `x-chispa-claims` y el `x-chispa-invocation-id` que pone el host. (2) Host: la VM de una versión arranca en su primera invocación; se llama `vm<n>` (n crece desde 1 en cada proceso, porque `--id` de Firecracker solo admite alfanuméricos y guiones) y usa `<data>/microvm/vm<n>/api.sock`, `v.sock` (`uds_path`) y `firecracker.log`; una ruta de socket de más de 107 bytes es `microvm_unavailable`. Firecracker se lanza con `PR_SET_PDEATHSIG` = `SIGKILL` para que no sobreviva a chispa. Cada invocación abre una conexión vsock nueva, reenvía método, ruta, query, cuerpo y cabeceras salvo las de conexión (`connection`, `content-length`, `host`, `keep-alive`, `proxy-connection`, `te`, `trailer`, `transfer-encoding`, `upgrade`), con `Host` tomado de la URL de la invocación; el resultado sale de la cabecera `x-chispa-error` de la respuesta del invitado; un cuerpo con `content-length` se lee entero y uno sin él se reenvía en stream. `microvm_unavailable` (503): sin configuración `microvm`, `/dev/kvm` no legible y escribible (`access(R_OK|W_OK)`), arranque fallido o las `max_vms` ocupadas; arrancar una VM más detiene antes la libre usada hace más tiempo. `microvm_crashed` (502): falla la conexión o la petición antes de la respuesta (la VM se descarta), o el stream se corta y Firecracker terminó; un stream cortado con Firecracker vivo es `function_error`. El host espera la respuesta `wall_ms` + 5 s; después descarta la VM y responde 504 `wall_clock_exceeded`. Se detienen VMs al drenar su versión, al cambiar los secretos de su proyecto y al apagar el servidor. (3) `events.jsonl`: `boot` con `ms` desde el lanzamiento hasta que el invitado aceptó la función, `stopped` con `ms` lo que tardó en morir tras `SIGKILL`, y `crashed` con `ms` la vida de la VM (k3-01).
Razón: §13 no fija estos casos y cada uno necesita una respuesta concreta para que los criterios sean exactos. Enlazar los logs a la consola reusa el redactor del invitado sin otro canal; una VM por versión con una sola función deja que el host decida el enrutamiento, las rutas propias y el JWT, y el invitado solo ejecuta.

**D32. Detalles de `suite.py` y `privileges.py`.**
Decisión: (1) `suite.py` descarga las dependencias y compila fuera de la red aislada; dentro, si el `connect` a `1.1.1.1:443` no falla, no corre ningún script y sale con 1. Corre los scripts en orden alfabético salvo `secrets_scan.py`, que va al final; cada uno tiene 1800 s y uno que no termina queda con código `null` y cuenta como fallido. Su salida va a `target/acceptance/suite/<script>.log`. El RSS es la suma de `VmRSS` de `suite.py` y todos sus descendientes (hallados por el `ppid` de `/proc/<pid>/stat`), así que las páginas compartidas entre procesos cuentan una vez por proceso; cada elemento de `samples` es solo ese total en bytes, sin tiempo ni script, porque el checker toma `max(samples)`. (2) `privileges.py` busca las cadenas en cada línea de texto de todos los archivos, sin distinguir código de comentario, y no recorre `__pycache__/` (k3-03).
Razón: sin red no se pueden descargar dependencias ni crates; `secrets_scan.py` recorre los artefactos de todos los demás, así que solo al final ve el conjunto entero; un script colgado no debe dejar la corrida sin `rss.json`; sumar `VmRSS` sobreestima la memoria, que es el lado seguro para un tope; el `.pyc` de `privileges.py` contiene las cadenas que busca.

## 17. Contradicciones resueltas

- La idea habla de "límites por proceso con cgroups v2 o red TAP que requieran sudo"; el diseño no usa ninguno (D02, D06), así que ese criterio se cumple con `privileges.py`, que comprueba que ningún criterio los necesita.
- La investigación supuso que el nivel microVM exigía sudo; en esta máquina no (D06). Se mantiene la salida 77 para máquinas sin KVM, como pide la idea.
- La investigación (01-dominio) da por supuesto `initialize` en MCP; la especificación vigente lo quitó (D17).
- Supabase activa `verify_jwt` por defecto; chispa lo deja en `false` por defecto para que cada prueba active solo lo que comprueba. La compatibilidad del contrato no cambia: el campo existe con el mismo significado.
- §1 habla de "variables de entorno y secretos por función" y §5 de secretos del proyecto: manda §5. Los secretos los ven todas las funciones del proyecto; lo propio de cada función es el `env` de su `function.json`. `isolation.py` prueba, entre funciones del mismo proyecto, que una no lee el `env` de la otra (k1-04).
