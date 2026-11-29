# Limitaciones de chispa

Fuente única de lo que el proyecto no demuestra. Ningún otro archivo repite estos límites.

## Alcance

- Todo corre en una sola máquina local (Arch Linux, x86-64, 16 GB). No hay distribución global, enrutamiento a la región más cercana ni operación a escala real.
- Solo x86-64: el kernel invitado, Firecracker y el V8 precompilado son de esa arquitectura.
- No se compara contra Supabase ni contra otro runtime: los criterios comprueban el comportamiento de chispa directamente.

## Nivel isolate

- Todos los isolates comparten un proceso. El isolate es una frontera lógica: un fallo de V8 (un bug del JIT o Spectre) podría cruzarla. La frontera fuerte es el nivel microVM.
- La redacción de secretos solo encuentra apariciones literales del valor; un secreto transformado (en base64, partido o cifrado) por la función no se detecta.
- La redacción reemplaza toda aparición del valor: un secreto corto o común (por ejemplo `1` o `true`) también borra ese texto donde aparezca sin ser secreto.
- Los secretos son por proyecto: todas las funciones de un proyecto ven los mismos.
- La salida de `console` de un temporizador que se dispara después de responder se registra con la invocación siguiente de ese isolate, que es cuando vuelve a correr su event loop.
- Con una sesión de inspector abierta, la función inspeccionada corre sin límites de CPU ni de reloj de pared, y sus invocaciones van de una en una a un solo isolate: mientras una está en pausa en un breakpoint, las demás esperan.
- El inspector solo inspecciona una función por proceso y no tiene autenticación: quien alcance su dirección puede evaluar código en ese isolate. Desplegar una versión nueva, cambiar los secretos del proyecto o cortar una invocación por un límite cierra las sesiones abiertas.
- En una función TypeScript, `Debugger.setBreakpointByUrl` usa las líneas del JS transpilado; no se probó si un cliente las traduce con el source map en línea.
- `chispa logs --follow` relee los archivos cada 200 ms: una línea nueva tarda hasta ese tiempo en salir.
- `fetch`, `Request`, `Response` y `Headers` son una implementación propia de un subconjunto del estándar, no la de Deno.
- No hay `Deno.connect`, Web Workers, `node:` modules ni importación de módulos remotos.
- Con `snapshot.enabled=false` el runtime lee el JS de deno_web, deno_webidl y el bootstrap de chispa desde las rutas donde se compiló (registro de cargo y `crates/chispa/src/js/`): ese modo solo funciona en la máquina que compiló el binario.
- `limits.memory_mb` menor que 32 se rechaza al desplegar: no se midió si un heap menor puede crear el isolate desde el snapshot sin abortar el proceso.
- El corte no llega justo en el límite: con `cpu_ms: 200` la respuesta 546 llegó 0.206 s después de enviar la petición, y con `wall_ms: 1500` la 504 llegó a 1.503 s.
- El router reparte por carga antes que por isolate tibio: bajo carga, una invocación puede arrancar un isolate nuevo aunque haya uno tibio libre en otro worker.
- Elegir worker y desplegar toman cada uno un candado único para todo el proceso; no se midió cuánto cuesta bajo carga.
- El `WebSocket` del lado servidor no negocia subprotocolos ni extensiones (`protocol` y `extensions` son siempre `""`), `binaryType` es siempre `arraybuffer`, `bufferedAmount` es siempre 0 y `send` no acepta `Blob`.
- Una invocación con WebSocket ocupa su isolate mientras el socket esté abierto y queda sujeta al reloj de pared de la función (150 s por defecto): un socket más largo se corta.
- Las funciones programadas no recuperan los ticks perdidos y el intervalo nuevo de un despliegue se aplica tras la espera en curso; la cabecera `x-chispa-trigger` no se borra de las peticiones del cliente, así que una función no puede distinguir por ella una ejecución programada de una petición que la falsifique.
- Los parámetros de las rutas propias llegan sin decodificar `%xx`.
- La importación `with { type: "text" }` solo lee archivos UTF-8 del directorio de la función; no hay `type: "bytes"` y el despliegue solo transporta texto, así que una función no puede servir archivos binarios (imágenes, fuentes) desde su versión.
- La exportación OTLP no reintenta: si el colector no responde, ese lote de spans y métricas se pierde (queda una línea en stderr). El cliente no tiene tiempo de espera, así que un colector colgado detiene los envíos siguientes y el vaciado al apagar.
- Las invocaciones en curso al recibir SIGTERM o SIGINT no se exportan ni se registran: el proceso sale tras vaciar el lote pendiente.
- Las alertas solo se escriben en `alerts.jsonl`; no hay notificación a ningún servicio. Una función con menos invocaciones que `min_invocations` en la ventana nunca dispara.
- La línea de una invocación en `invocations.jsonl` se escribe cuando la invocación termina, después de enviar la respuesta: quien lea el archivo en cuanto recibe la respuesta puede no encontrarla todavía.
- `crypto` solo tiene `randomUUID`: no hay `crypto.getRandomValues` ni `crypto.subtle`.

## Nivel microVM

- Sin jailer: Firecracker corre como el usuario, con su filtro seccomp pero sin chroot ni cgroups propios.
- Sin red en la microVM (sin TAP): las funciones del nivel microVM no pueden hacer `fetch` saliente; todo entra y sale por vsock.
- Si `/dev/kvm` no está disponible, los criterios de este nivel salen con 77 y no demuestran nada en esa máquina.
- Las funciones del nivel microVM no tienen WebSockets: el host no reenvía el `Upgrade` y la petición termina en `function_error`.
- Las líneas de `invocations.jsonl`, spans y métricas del host para una invocación en microVM llevan `cpu_ms` y `memory_bytes` en 0: el invitado los mide, pero solo quedan en su consola. La salida de `console` de esas funciones queda en `<data>/microvm/<vm>/firecracker.log` (redactada por el invitado), no en `console.jsonl`, así que `chispa logs` no la muestra.
- Un stream de una microVM cortado por un límite dentro de la VM queda en el host como `function_error`, no con el código del límite.
- Las VMs arrancan o se restauran de una en una y, mientras una arranca, las demás invocaciones del nivel microVM esperan aunque su VM ya exista. La primera VM del servidor paga el arranque completo y el snapshot; las siguientes se restauran, pero cada una paga aún la carga de su función.
- Todas las VMs restauradas salen del mismo snapshot, y la primera VM sigue corriendo después de crearlo: comparten el estado del invitado en ese instante (entropía del kernel, semillas de números aleatorios de V8 ya inicializado). Firecracker considera inseguro reanudar el mismo estado más de una vez; no se renueva ninguna semilla tras el restore. El reloj de pared del invitado continúa desde el momento del snapshot y el host no lo corrige, así que `Date.now()` en una VM restaurada va atrasado.
- El snapshot se toma una vez por servidor (se borra al arrancar) y, si su creación falla, la VM no arranca y la invocación responde 503 `microvm_unavailable`.
- Una invocación que espera VM con `max_vms` VMs ocupadas no tiene plazo: espera hasta que una quede libre.
- `microvm_memory.py` prueba el límite de heap de V8 dentro de la VM (`memory_mb: 64`), no el agotamiento de la memoria de la VM (`mem_mib`): no se probó qué pasa con el host ni con las demás VMs si el kernel invitado se queda sin memoria.
- Las rutas de los sockets de cada VM (`<data>/microvm/vm<n>/api.sock`) deben caber en los 107 bytes de un socket Unix: un directorio de datos con una ruta de más de unos 85 bytes deja el nivel sin arrancar.

## Integraciones

- Auth, Storage y Realtime son equivalentes locales mínimos, no los servicios de Supabase: JWT HS256 con secreto compartido, un subconjunto de la API de Storage sobre archivos y difusión por WebSocket sin el protocolo Phoenix ni cambios de Postgres.
- Postgres es el PostgreSQL 18 del sistema, sin pooler ni RLS configurado.
- `fetch` saliente solo habla HTTP/1.1 sin TLS (`https:` es `TypeError`), abre una conexión por petición, no sigue redirecciones, envía el cuerpo de la petición entero (no en stream) y no atiende `AbortSignal`. La lista `egress` compara el `host:port` literal de la URL: `localhost` y `127.0.0.1` son destinos distintos y un nombre se resuelve sin comprobar a qué IP apunta.
- `Chispa.pg` usa una sola conexión por proyecto, sin pool ni TLS, y sin transacciones explícitas entre llamadas (otra invocación del proyecto puede intercalar consultas en la misma conexión). Solo convierte los tipos de §2: otra columna o un parámetro de otro tipo (por ejemplo `timestamptz`; se puede pasar como texto con `$1::text::timestamptz`) es un error. `timestamptz` sale con milisegundos: los microsegundos se truncan, y una fecha anterior a 1970 sale como `1970-01-01T00:00:00.000Z`.
- Con `verify_jwt` no se comprueba `aud` ni `iss`, solo la firma HS256 y `exp` (sin margen). Las ejecuciones programadas no pasan por la verificación: las lanza el host, no un cliente.
- Storage no guarda el `content-type` del objeto (las descargas salen como `application/octet-stream`), no tiene `x-upsert` (un `POST` reemplaza), ni metadatos, URLs firmadas o cuotas, y lee y escribe cada objeto entero en memoria. Realtime no exige clave al suscribirse, no guarda mensajes para suscriptores que lleguen después y no decodifica `%xx` en el tópico.
- La inferencia de IA la hace un llama-server local con un modelo de 135M parámetros; la función solo la orquesta.

## Ejemplos

- `mcp-server` solo implementa `server/discover`, `tools/list` y `tools/call` con una herramienta; responde siempre `application/json` (nunca SSE), no tiene `subscriptions/listen`, recursos, prompts ni autenticación, y no comprueba la cabecera `Accept`.
- El `ETag` de `static-site` es un hash FNV-1a de 32 bits: no es criptográfico y dos contenidos distintos con el mismo hash y la misma longitud darían un 304 equivocado.
- `url-shortener` no limita peticiones ni comprueba a dónde apunta la URL guardada (sirve como redirección abierta), y los códigos de 8 hex salen de `crypto.randomUUID`, no se pueden elegir.
- `ai-inference` necesita que el `host:port` de `AI_URL` esté en su `egress`: con llama-server en otro puerto hay que cambiar `function.json`.

## Pruebas

- Los tiempos (arranque en frío, streaming, despliegue) se miden en esta máquina, con su carga del momento; no son cifras de producción.
- El CI solo corre los tests de Rust; los scripts de aceptación necesitan Postgres, el colector, llama-server y KVM, y corren en local.
- `suite.py` necesita user namespaces sin privilegios (`unshare -rn`); en una máquina que los tenga desactivados no corre. Descarga las dependencias y compila con red antes de aislarse: lo que se comprueba sin red es la ejecución de los criterios, no la descarga ni la compilación.
- La comprobación de que no hay red es un solo `connect` a `1.1.1.1:443`; no se prueba cada destino posible.
- El pico de RSS de `suite.py` es la suma de `VmRSS` de su árbol de procesos muestreada cada 100 ms: un pico más corto que el intervalo puede no verse, y las páginas compartidas entre procesos cuentan una vez por proceso. Una VM de Firecracker solo cuenta las páginas de su memoria que el invitado ya tocó. Los scripts corren de uno en uno, así que el tope no dice nada de correrlos en paralelo.
- `privileges.py` es una búsqueda de texto de cinco cadenas en `acceptance/`, `scripts/` y `crates/`: no detecta un privilegio pedido de otra forma (capacidades de archivo, `setuid`, otra ruta o un programa externo que lo pida por dentro), ni revisa las dependencias de crates.io.
- Los criterios de K2 que dependen de concurrencia y tiempos (streaming, WebSockets, segundo plano, programadas, alertas) pasaron en una sola corrida registrada del verificador; no se midió con qué frecuencia fallan de forma intermitente.
- Los criterios de K3 también pasaron en una sola corrida registrada del verificador. El tiempo de restore de una microVM es una sola muestra, y el pico de RSS del conjunto solo se midió en dos corridas: 317 MiB en la del fixer y 319 MiB en la del verificador.
- `suite.py` vuelve a correr cada script y reemplaza sus artefactos en `target/acceptance/<nombre>/`. Después de una corrida del verificador, los artefactos que quedan en disco son los de la corrida dentro de `suite.py`, no los de la corrida directa que juzgó cada criterio.
