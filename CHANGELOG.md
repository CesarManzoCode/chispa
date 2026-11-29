# Changelog

Formato basado en [Keep a Changelog](https://keepachangelog.com/es-ES/1.1.0/).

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
