# chispa

Runtime de edge functions multi-tenant hecho desde cero, con dos niveles y un solo contrato de función:

- **Nivel isolate:** recibe HTTP, enruta `/<proyecto>/<función>` a la versión desplegada y la ejecuta en un isolate de V8 (vía deno_core) con límites de heap, CPU y reloj de pared por invocación, pool tibio, snapshot de arranque, despliegue en caliente, streaming, WebSockets, tareas en segundo plano, funciones programadas, almacenamiento efímero, rutas propias, secretos por función y una métrica y un span OpenTelemetry por invocación.
- **Nivel microVM:** la misma función corre dentro de una microVM Firecracker, con restore desde snapshot.

Las funciones usan la API de Supabase Edge Functions (`Deno.serve`, `Deno.env.get`, `Deno.upgradeWebSocket`, `EdgeRuntime.waitUntil`). Es la evidencia ejecutable de una solicitud a la vacante de Supabase *Software Engineer - Functions (Compute)*: cada responsabilidad que se puede probar en una máquina local tiene un script que la comprueba.

## Estado

| Fase | Contenido | Estado |
| --- | --- | --- |
| K0 | Fundación: contrato, investigación con fuentes fijadas, plan | Hecha |
| K1 | Núcleo del nivel isolate: enrutamiento, límites y terminación, aislamiento, secretos, snapshot y pool, despliegue en caliente | Pendiente |
| K2 | Plataforma: streaming, WebSockets, segundo plano, programadas, efímero, rutas, OpenTelemetry y alertas, Auth/Postgres/Storage/Realtime, ejemplos, CLI e inspector | Pendiente |
| K3 | Nivel microVM Firecracker, conjunto completo sin red bajo tope de memoria | Pendiente |

## Resultados

Todavía no hay resultados medidos del producto. Las verificaciones previas de la plataforma (V8, Firecracker, colector OpenTelemetry) están en [`vault/RESEARCH.md`](vault/RESEARCH.md).

## Documentos

- [`vault/CONTRACT.md`](vault/CONTRACT.md): qué hace el sistema y las decisiones cerradas.
- [`vault/RESEARCH.md`](vault/RESEARCH.md): fuentes primarias con su revisión fijada.
- [`LIMITATIONS.md`](LIMITATIONS.md): lo que el proyecto no demuestra.
- [`CHANGELOG.md`](CHANGELOG.md): cambios por versión.

## Chequeo

```sh
make check
```

Corre formato, clippy y tests de Rust, y comprueba la sintaxis de los scripts de aceptación. Es el mismo comando que corre el CI.

## Lo que no se comprueba con un script

La vacante pide cosas que no son mecánicas. Se documentan aquí y no se comprueban con un script:

- **Contribuciones upstream a Deno o Firecracker:** se listarán aquí los issues o PRs abiertos durante el proyecto.
- **Guardia (on-call):** las alertas reproducibles por un script de fallas son la parte comprobable; la guardia en sí no.
- **Años de experiencia:** no se infieren de un repositorio.
- **Visión del edge:** se expone en el contrato (dos niveles, un solo contrato de función), no se mide.
