# Changelog

Formato basado en [Keep a Changelog](https://keepachangelog.com/es-ES/1.1.0/).

## [0.1.0] - 2026-11-29

Primera versión: los dos niveles con un solo contrato de función. Las cifras medidas de K1, K2 y K3 están en sus secciones y en el README.

### Añadido

- K1, nivel isolate: `chispa serve` enruta `/<proyecto>/<función>` a la versión desplegada y la ejecuta en un isolate de V8 propio con `Deno.serve` y `Deno.env.get`; límites de heap, CPU y reloj de pared por invocación con 546 y 504 sin tumbar el proceso; variables de entorno por función y secretos por proyecto que nunca salen en logs ni en el snapshot; snapshot de arranque y pool tibio; despliegue en caliente sin peticiones perdidas con `chispa deploy`.
- K2, plataforma: respuestas en streaming, WebSockets, tareas en segundo plano con `EdgeRuntime.waitUntil`, funciones programadas, almacenamiento efímero, rutas propias por proyecto, un span y una métrica OpenTelemetry por invocación, alertas de errores y latencia, `fetch` saliente con lista `egress`, verificación de JWT, `Chispa.pg` sobre Postgres, Storage y Realtime locales con `chispa services`, cuatro funciones de ejemplo, `chispa logs` e inspector de DevTools.
- K3, nivel microVM: `chispa microvm build-image` construye sin privilegios el rootfs del invitado; una función con `tier: "microvm"` corre sin cambios dentro de una microVM Firecracker con `chispa guest` como init, hablando con el host por vsock y sin red; las VMs siguientes se restauran desde un snapshot; hasta `max_vms` VMs a la vez, con cola cuando están todas ocupadas, `POST /_chispa/v1/microvm/recycle` y eventos en `<data>/microvm/events.jsonl`.
- K3, pruebas: `privileges.py` comprueba que ningún criterio usa root, cgroups ni TAP, y `suite.py` corre todos los criterios sin red externa midiendo el pico de RSS de todo el conjunto contra un tope de 3 GiB.

### Decisiones

- Agente invitado y gestor de VMs (D31); detalles de `suite.py` y `privileges.py` (D32).

## [K3] - 2026-11-29

Nivel microVM y conjunto completo.

### Añadido

- Nivel microVM: una función con `tier: "microvm"` corre sin cambios dentro de una microVM Firecracker. `chispa guest` hace de init y habla con el host por vsock, sin red. Medido: la misma función responde con el mismo estado y el mismo cuerpo en el nivel isolate y en la microVM.
- `chispa microvm build-image`: construye sin privilegios el rootfs del invitado, con `chispa` como `/sbin/init` y sus bibliotecas. `scripts/fetch-deps.sh` descarga Firecracker y el kernel invitado con su sha256 fijado.
- Snapshot y restore: la primera VM del servidor se guarda como snapshot y las siguientes se restauran desde él. Medido: una VM restaurada responde igual que el nivel isolate, y el restore tardó 24.887 ms.
- Límites de memoria en microVM: una función que se excede dentro de su VM recibe 546 `memory_limit_exceeded`, sin afectar al host ni a otra VM, cuyo PID no cambia y que sigue respondiendo 200.
- Gestión de VMs: un tope `max_vms`, con cola cuando todas están ocupadas; `POST /_chispa/v1/microvm/recycle`, que detiene todas las VMs; y eventos de arranque, snapshot, restore y parada en `<data>/microvm/events.jsonl`. Si la VM no está disponible, la respuesta es 503 `microvm_unavailable`; si se cae, 502 `microvm_crashed`.
- `privileges.py`: comprueba que ningún criterio use sudo, cgroups ni TAP.
- `suite.py`: corre todos los criterios sin red externa, bajo un tope de RSS de 3 GiB. Medido: los 28 scripts pasan, con un pico de 319 MiB.

### Decisiones

- Agente invitado y gestor de VMs (D31); detalles de `suite.py` y `privileges.py`, incluido el formato de las muestras de RSS (D32).

## [K2] - 2026-11-29

Plataforma del nivel isolate.

### Añadido

- Respuestas en streaming: un cuerpo `ReadableStream` sale por trozos a medida que llegan, con los límites de CPU y reloj de pared vigentes mientras el stream sigue abierto. Medido: el primer trozo llega a los 200.62 ms de un total de 1206.21 ms.
- WebSockets con `Deno.upgradeWebSocket`, tareas en segundo plano con `EdgeRuntime.waitUntil`, funciones programadas con `schedule.interval_ms` (sin solaparse), almacenamiento efímero por isolate con `Chispa.tmp`, y rutas propias por proyecto con `:param` y `*`.
- Un span y un punto de métrica OpenTelemetry por invocación, exportados a un colector local, y alertas de tasa de errores y de latencia p95 escritas en `alerts.jsonl`.
- `fetch` saliente limitado a la lista `egress`, verificación de JWT con `verify_jwt`, `Chispa.pg.query` sobre el Postgres del proyecto y `chispa services` con Storage y Realtime locales.
- Funciones de ejemplo: servidor MCP sin estado, sitio estático con `ETag` y 304, acortador de URLs sobre Postgres e inferencia con un modelo local.
- `chispa logs`, para leer las invocaciones y la salida de `console`, e inspector de DevTools con `chispa serve --inspect`.
- `crypto.randomUUID` en las funciones.
- Importación de archivos de la función como texto con `with { type: "text" }`.

### Decisiones

- WebSockets, programadas y rutas propias (D26); exportador OTLP y alertas (D27); `fetch`, Auth, `Chispa.pg` y `chispa services` (D28); importación de texto y detalles de los ejemplos (D29); `chispa logs` e inspector (D30).

## [K1] - 2026-11-28

Núcleo del nivel isolate.

### Añadido

- Nivel isolate: `chispa serve` recibe HTTP, enruta `/<proyecto>/<función>` a la versión desplegada y ejecuta cada función en un isolate de V8 propio (deno_core) con `Deno.serve` y `Deno.env.get`, y una API de administración con `chispa deploy` para desplegar.
- Límites por invocación de heap, CPU y reloj de pared: el exceso termina la invocación con 546 `memory_limit_exceeded` o `cpu_time_exceeded`, o con 504 `wall_clock_exceeded`, sin tumbar el proceso ni las demás funciones.
- Variables de entorno por función y secretos por proyecto, que nunca salen en logs, errores ni snapshot.
- Snapshot de arranque, pool de isolates en blanco y pool tibio con desalojo por antigüedad, caducidad y memoria: el arranque en frío medido pasa de 18.00 ms a 3.63 ms de mediana.
- Despliegue en caliente: cada petición termina en la versión con la que empezó y la versión reemplazada se drena; con 8 clientes y 5 despliegues no falló ninguna petición.

### Decisiones

- Despacho por carga antes que por isolate tibio (D20); temporizador del reloj de pared en el runtime del servidor (D21); heap mínimo de 32 MiB (D22); secretos por proyecto con escritura parcial (D23); tope de isolates libres por proceso (D24); admisión y drenado de versiones reemplazadas (D25).

## [K0] - 2026-11-28

Fundación.

### Añadido

- Fundación del proyecto: contrato del sistema con sus decisiones cerradas, investigación con fuentes y revisiones fijadas, límites, CI y comando único de chequeo (`make check`).

### Decisiones

- Rust con deno_core 0.413.0 (V8 150.4.0) para el nivel isolate; Firecracker v1.18.0 con vsock y sin TAP para el nivel microVM.
- Contrato de función compatible con Supabase Edge Functions; códigos 546 y 504 para los límites, como Supabase.
- OpenTelemetry por OTLP/HTTP JSON a un colector local; Auth, Storage y Realtime como equivalentes locales; PostgreSQL del sistema.
