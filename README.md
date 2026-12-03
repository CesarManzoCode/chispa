# chispa

Runtime de edge functions multi-tenant hecho desde cero, con dos niveles y un solo contrato de función:

- **Nivel isolate:** recibe HTTP, enruta `/<proyecto>/<función>` a la versión desplegada y la ejecuta en un isolate de V8 (vía deno_core) con límites de heap, CPU y reloj de pared por invocación, pool tibio, snapshot de arranque, despliegue en caliente, streaming, WebSockets, tareas en segundo plano, funciones programadas, almacenamiento efímero, rutas propias, secretos por función y una métrica y un span OpenTelemetry por invocación.
- **Nivel microVM:** la misma función corre dentro de una microVM Firecracker, con restore desde snapshot.

Las funciones usan la API de Supabase Edge Functions (`Deno.serve`, `Deno.env.get`, `Deno.upgradeWebSocket`, `EdgeRuntime.waitUntil`). Es la evidencia ejecutable de una solicitud a la vacante de Supabase *Software Engineer - Functions (Compute)*: cada responsabilidad que se puede probar en una máquina local tiene un script que la comprueba.

<p align="center"><img src=".github/media/chispa-arranque.webp" alt="Arranque en frío en ms: isolate sin pool ni snapshot, isolate con pool y snapshot, y microVM restaurada desde snapshot." width="70%"></p>

<sub>Arranque en frío medido por K1 (<code>cold_start.py</code>) y K3 (<code>microvm_parity.py</code>) · Imagen del <a href="https://cesarmanzo-portafolio.vercel.app/projects/chispa">portafolio</a>.</sub>

<p align="center"><img src=".github/media/chispa-flujo.webp" alt="El camino de una invocación: petición a /proyecto/función, router a worker, isolate de V8 o microVM Firecracker, y un span y una métrica por invocación." width="100%"></p>

<sub>El camino de una invocación, como lo documenta este repositorio · Imagen del <a href="https://cesarmanzo-portafolio.vercel.app/projects/chispa">portafolio</a>.</sub>

## Estado

| Fase | Contenido | Estado |
| --- | --- | --- |
| K0 | Fundación: contrato, investigación con fuentes fijadas, plan | Hecha |
| K1 | Núcleo del nivel isolate: enrutamiento, límites y terminación, aislamiento, secretos, snapshot y pool, despliegue en caliente | Cerrada |
| K2 | Plataforma: streaming, WebSockets, segundo plano, programadas, efímero, rutas, OpenTelemetry y alertas, Auth/Postgres/Storage/Realtime, ejemplos, CLI e inspector | Cerrada |
| K3 | Nivel microVM Firecracker, conjunto completo sin red bajo tope de memoria | Cerrada |

## Resultados

### K1

Medidos por el verificador de K1 el 2026-11-28 sobre el commit `ec524d5`, en esta máquina; las ocho pruebas de aceptación de K1 pasan.

| Prueba | Resultado medido |
| --- | --- |
| Enrutamiento | Cada petición a `/<proyecto>/<función>` devuelve el estado y el cuerpo exactos esperados |
| Límite de CPU (`cpu_ms: 200`) | El bucle infinito recibe 546 `cpu_time_exceeded` a los 0.206 s; la función sana responde 200 a 424 peticiones durante el corte y a 5 después, con el mismo PID |
| Límite de heap (`memory_mb: 64`) | La reserva sin límite recibe 546 `memory_limit_exceeded`; la petición siguiente responde 200, con el mismo PID |
| Reloj de pared (`wall_ms: 1500`) | Una espera de E/S de 0.611 s responde 200; la que se pasa recibe 504 `wall_clock_exceeded` a los 1.503 s |
| Arranque en frío | Mediana de 20 arranques: 18.00 ms sin pool ni snapshot, 3.63 ms con ambos; 4.96 veces más rápido |
| Despliegue en caliente | 8 clientes y 5 despliegues: 616 peticiones, 0 fallidas, respuestas de las versiones 1 a 6 |
| Aislamiento y secretos | Ningún intento filtra datos de otro proyecto, antes ni después de reciclar isolates; ningún valor canario aparece en los artefactos ni en el snapshot |

### K2

Medidos por el verificador de K2 el 2026-11-29, en esta máquina. La base es el commit `03c4dd4` con los arreglos del cierre. Pasan las 18 pruebas de aceptación de K2, y las de K0 y K1 siguen pasando.

| Prueba | Resultado medido |
| --- | --- |
| Streaming | El primer trozo llega a los 200.62 ms de un total de 1206.21 ms, con el cuerpo exacto. El stream que gira en CPU se corta con `cpu_time_exceeded` |
| WebSockets, segundo plano, programadas, almacenamiento efímero, rutas propias | Cada una produce exactamente la salida esperada |
| OpenTelemetry | 12 invocaciones (`ok`, `function_error` y `cpu_time_exceeded`). Cada una deja exactamente un span `invoke` y un punto `chispa.invocation` con los ocho atributos `chispa.*` en el colector |
| Alertas | La falla inyectada dispara `high_error_rate` y `high_latency` |
| Auth | Un JWT válido llega con su identidad; uno inválido o caducado recibe 401 |
| Postgres, Storage y Realtime | Filas y respuestas exactas |
| Ejemplos | `mcp-server`, `static-site` y `url-shortener` responden exactamente lo esperado; `ai-inference` devuelve una respuesta no vacía del modelo local |
| CLI | `deploy` imprime `deployed <p>/<f> v<n>` y `logs` imprime la línea de invocación del contrato |
| Inspector | Un cliente de DevTools pone un breakpoint y recibe `Debugger.paused` con `hitBreakpoints` |
| Secretos | Ningún valor canario aparece en los artefactos, en la salida del colector, en `alerts.jsonl` ni en el snapshot |

### K3

Construido y pendiente de medir### K3

Medidos por el verificador de K3 el 2026-11-29, en esta máquina con `/dev/kvm`, sobre el commit `3aaeb82`. Pasan las seis pruebas de aceptación de K3, ninguna con 77, y las de K0, K1 y K2 siguen pasando.

| Prueba | Resultado medido |
| --- | --- |
| Paridad isolate y microVM | La misma función responde con el mismo estado y el mismo cuerpo en el nivel isolate y dentro de una microVM Firecracker |
| Restore desde snapshot | Una microVM restaurada desde snapshot responde igual que el nivel isolate; el restore tardó 24.887 ms |
| Memoria en microVM | La función que se excede dentro de su VM recibe 546 `memory_limit_exceeded`, la otra VM responde 200 y no cambia el PID del host ni el de la otra VM |
| Sin privilegios | `privileges.py` no encuentra sudo, TAP ni cgroups en `acceptance/`, `scripts/` ni `crates/` |
| Conjunto completo sin red | Los 28 scripts de aceptación pasan dentro de una red aislada, con un pico de RSS de 319 MiB contra un tope de 3072 MiB |
| Documentación | README con lo que no se comprueba con un script, `LIMITATIONS.md` y CHANGELOG con la versión 0.1.0 |

Las verificaciones previas de la plataforma (V8, Firecracker, colector OpenTelemetry) están en [`vault/RESEARCH.md`](vault/RESEARCH.md).

## Documentos

- [`vault/CONTRACT.md`](vault/CONTRACT.md): qué hace el sistema y las decisiones cerradas.
- [`vault/RESEARCH.md`](vault/RESEARCH.md): fuentes primarias con su revisión fijada.
- [`LIMITATIONS.md`](LIMITATIONS.md): lo que el proyecto no demuestra.
- [`CHANGELOG.md`](CHANGELOG.md): cambios por versión.

## Uso

Se necesita Rust (la versión de `rust-toolchain.toml`) en Linux x86-64. Para compilar y levantar el servidor con la configuración por defecto (público en `127.0.0.1:9700`, admin en `127.0.0.1:9701`):

```sh
cargo build --release --locked --bin chispa
echo '{}' > chispa.json
target/release/chispa serve --config chispa.json --data /tmp/chispa-data
```

En otra terminal se despliega una función y se invoca en `/<proyecto>/<función>`:

```sh
target/release/chispa deploy --admin http://127.0.0.1:9701 --project demo --function site examples/static-site
curl -i http://127.0.0.1:9700/demo/site/
```

Los secretos de un proyecto se guardan con `chispa secrets set --admin http://127.0.0.1:9701 --project demo NOMBRE=valor` y la función los lee con `Deno.env.get`. Las invocaciones y la salida de `console` se leen con:

```sh
target/release/chispa logs --data /tmp/chispa-data --project demo -n 20
target/release/chispa logs --data /tmp/chispa-data --follow
```

Cada ejemplo de [`examples/`](examples/) trae su README con los comandos para desplegarlo. Las claves de `chispa.json` (pool, snapshot, OpenTelemetry, alertas y `microvm`) están en el §14 de [`vault/CONTRACT.md`](vault/CONTRACT.md).

### Nivel microVM

Necesita `/dev/kvm` legible y escribible por el usuario, sin sudo. Firecracker y el kernel invitado se descargan con `scripts/fetch-deps.sh` a `.cache/deps/`, y el rootfs se construye con el mismo binario:

```sh
scripts/fetch-deps.sh
target/release/chispa microvm build-image --out /tmp/chispa-image
```

Con eso, y con el servidor lanzado desde la raíz del repositorio, `chispa.json` lleva la sección `microvm`:

```json
{
  "microvm": {
    "firecracker_bin": ".cache/deps/firecracker",
    "kernel": ".cache/deps/vmlinux",
    "rootfs": "/tmp/chispa-image/rootfs.ext4"
  }
}
```

Una función pasa a este nivel con `"tier": "microvm"` en su `function.json`; el resto del contrato no cambia.

## Pruebas de aceptación

Cada criterio tiene un script en [`acceptance/`](acceptance/), en Python 3 solo con la biblioteca estándar. Los que levantan el servidor compilan el binario si falta; cada uno descarga lo que le falte con `scripts/fetch-deps.sh`, levanta sus propios procesos en puertos libres, deja sus artefactos en `target/acceptance/<nombre>/` y sale con 0 si pasa, 1 si falla y 77 (solo los `microvm_*`) si falta `/dev/kvm`:

```sh
python3 acceptance/routing.py
python3 acceptance/microvm_parity.py
```

Algunos necesitan programas del sistema: `postgres.py` y `example_shortener.py` usan `initdb` y `pg_ctl` de PostgreSQL, y `example_ai.py` usa `llama-server`.

El conjunto completo se corre con:

```sh
python3 acceptance/suite.py
```

Descarga las dependencias y compila con red, y después corre todos los scripts dentro de una red aislada sin privilegios (`unshare -rn`, que necesita user namespaces sin privilegios). Escribe `target/acceptance/suite/rss.json` con el código de salida de cada script y el pico de RSS, y la salida de cada uno en `target/acceptance/suite/<script>.log`. `python3 acceptance/privileges.py` revisa por separado que ningún archivo use root, cgroups ni TAP.

## Chequeo

```sh
make check
```

Corre formato, clippy y tests de Rust, y comprueba la sintaxis de los scripts de aceptación. Es el mismo comando que corre el CI.

## Lo que no se comprueba con un script

La vacante pide cosas que no son mecánicas. Se documentan aquí y no se comprueban con un script:

- **Contribuciones upstream a Deno o Firecracker:** este repositorio no registra ningún issue ni PR upstream abierto durante el proyecto. Si se abre alguno, se enlazará aquí; un enlace demuestra que existe, no que se aceptó.
- **Guardia (on-call):** la parte comprobable es la que deja datos para atender un incidente: el script de fallas de `alerts.py` dispara `high_error_rate` y `high_latency`, cada invocación deja una línea en `invocations.jsonl`, un span y una métrica OTLP, y `chispa logs` las lee. Atender una guardia real (rotación, escalado, postmortems) no se demuestra en un repositorio.
- **Años de experiencia:** no se infieren de un repositorio; el historial de git solo muestra cuándo se escribió este código.
- **Visión del edge:** se expone en el contrato y no se mide: una sola API de función compatible con Supabase en dos niveles, isolates de V8 para lo corto y numeroso y microVMs Firecracker con restore desde snapshot para lo largo, agéntico o que necesita una frontera de aislamiento más fuerte. Lo que el proyecto no cubre de un edge real (distribución global, enrutamiento a la región más cercana, escala) está en [`LIMITATIONS.md`](LIMITATIONS.md).
