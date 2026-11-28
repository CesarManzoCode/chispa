# Changelog

Formato basado en [Keep a Changelog](https://keepachangelog.com/es-ES/1.1.0/).

## [Sin publicar]

### Añadido

- Fundación del proyecto: contrato del sistema con sus decisiones cerradas, investigación con fuentes y revisiones fijadas, límites, CI y comando único de chequeo (`make check`).

### Decisiones

- Rust con deno_core 0.413.0 (V8 150.4.0) para el nivel isolate; Firecracker v1.18.0 con vsock y sin TAP para el nivel microVM.
- Contrato de función compatible con Supabase Edge Functions; códigos 546 y 504 para los límites, como Supabase.
- OpenTelemetry por OTLP/HTTP JSON a un colector local; Auth, Storage y Realtime como equivalentes locales; PostgreSQL del sistema.
