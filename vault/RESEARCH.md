# Investigación y fuentes de chispa

Fuentes primarias con su revisión fijada. Fecha de consulta: 28 nov 2026. Lo marcado **[hecho, local]** se ejecutó en esta máquina (Arch Linux x86_64, 12 hilos, 16 GB, rustc 1.98.1); lo marcado **[hecho, fuente]** sale de la fuente citada en la revisión indicada.

## 1. Motor JS: deno_core y V8

Los crates de crates.io son inmutables; se fija versión y sha256 del `.crate`.

| Crate | Versión | sha256 |
| --- | --- | --- |
| deno_core | 0.413.0 | `7ad7d5294f640fd99db08c455e2453c9860b1fa728b76fbdacf0eed3e308d48a` |
| deno_v8 (fachada que usa deno_core) | 0.5.0 | `3dfb3151dcae150420c2fe784928b0dbce8897c6d8bc4bac7b54a5565e06b288` |
| v8 (rusty_v8, el que resuelve deno_v8) | 150.4.0 | `42a978ff11f15b24e5c05a7123cf2b68f41e763546699781a924ef4e2cf43a49` |
| deno_webidl | 0.260.0 | `7de03e5cc0901f948592021dc9046b2c5ebe80956014eacd9198d2b05d55ec89` |
| deno_web | 0.291.0 | `8658d7955894408e10b53018f651435ca6418b873be2e0b7d98224f3493c20f2` |
| deno_ast (transpilación de TS, feature `transpiling`) | 0.53.3 | `6f7c1384d87fc0a6439a065312fbef8f6ac6128689dbc2831b28b3a1d4f3a4e6` |

APIs confirmadas leyendo el código fuente de esas versiones **[hecho, fuente]**:

- `deno_core::RuntimeOptions { startup_snapshot, create_params, extensions, inspector, module_loader, .. }` (`runtime/jsruntime.rs`).
- `JsRuntime::add_near_heap_limit_callback(FnMut(usize, usize) -> usize)` y `remove_near_heap_limit_callback`; `JsRuntime::v8_isolate()`; `JsRuntime::inspector()`.
- `v8::CreateParams::heap_limits(initial, max)`; `Isolate::thread_safe_handle()`; `IsolateHandle::terminate_execution`, `cancel_terminate_execution`, `is_execution_terminating`; `Isolate::get_heap_statistics`.
- `deno_core::snapshot::create_snapshot(CreateSnapshotOptions { cargo_manifest_dir, startup_snapshot, skip_op_registration, extensions, extension_transpiler, with_runtime_cb }, warmup_script)` → `CreateSnapshotOutput { output, files_loaded_during_snapshot, .. }`.
- `JsRuntime::load_main_es_module_from_code`, `mod_evaluate`, `run_event_loop`, `poll_event_loop`.
- Inspector: `JsRuntimeInspector::get_session_sender`, `create_local_session`, `InspectorSessionProxy`, `poll_sessions_from_event_loop` (`inspector.rs`).
- deno_web 0.291.0 depende de deno_webidl, recibe `blob_store`, `maybe_location`, `enable_css_parser_features` y `bc` como opciones, y trae URL, URLPattern, console, streams, codificación de texto, timers, eventos, AbortSignal y Blob (antes eran deno_url y deno_console).
- deno_core 0.413.0 no embebe en el binario las fuentes JS de las extensiones: `include_js_files!` las registra por ruta absoluta (`LoadedFromFsDuringSnapshot`). Sin snapshot, `JsRuntime::new` las lee de esas rutas; con snapshot, los `lazy_loaded_*` que el snapshot no consumió deben llegar en `RuntimeOptions::residual_lazy_js_sources` y `residual_lazy_esm_sources`, tablas ordenadas por especificador (`CreateSnapshotOutput::consumed_lazy_specifiers` dice cuáles se consumieron) (`extension_set.rs`, `modules/map/ext_script.rs`).
- Los scripts de deno_web 0.291.0 son `lazy_loaded_js` y se cargan con `core.loadExtScript("ext:deno_web/<archivo>")`, que devuelve el objeto de exportaciones; `deno_webidl` 0.260.0 solo aporta `ext:deno_webidl/00_webidl.js`.
- Al crear un runtime desde snapshot, `store_js_callbacks` lee `globalThis.Deno.core` (`runtime/jsruntime.rs`): el bootstrap snapshoteado no puede borrarlo; se quita después de crear el runtime.
- deno_fetch 0.284.0 (sha256 `752387783c99f75ea6962bb88af3735baba9f4a9e66716eacd39586db0e28d99`) depende de deno_fs, deno_io, deno_tls y deno_permissions; por eso no se usa (CONTRACT D03).

Comprobado en un programa de prueba desechable (deno_core 0.413.0, release, compiló en 3 min 41 s) **[hecho, local]**:

- Crear un `JsRuntime` fuera de un runtime tokio aborta el proceso ("V8 posted a delayed task…"): cada worker debe entrar a su runtime tokio antes de crear isolates.
- Un hilo vigilante que llama a `terminate_execution` cortó `while(true){}` con 199 ms de CPU del hilo (`CLOCK_THREAD_CPUTIME_ID`); tras `cancel_terminate_execution` el mismo isolate volvió a ejecutar.
- Con `heap_limits(0, 32 MiB)` y el callback de heap llamando a `terminate_execution`, una reserva sin límite se cortó en 29 ms y el proceso siguió vivo.
- Snapshot base de 637176 bytes; `JsRuntime::new` desde snapshot 1.33 ms contra 6.36 ms sin snapshot (4.8×).
- `libc::pthread_getcpuclockid` existe en libc 0.2.x para Linux.

Leído en el código de v8 150.4.0 **[hecho, fuente]** (`src/isolate.rs`):

- `OwnedIsolate` entra al isolate al crearlo y, al soltarlo, afirma que es el isolate actual del hilo ("must be dropped in the reverse order of creation") y sale de él; deno_core 0.413.0 no entra ni sale del isolate en cada poll. Para tener varios isolates por worker y destruirlos en cualquier orden, `Isolate` sale del suyo al crearlo, entra solo alrededor de cada poll de su trabajo (`Isolate::enter`/`exit` con `UnsafeRawIsolatePtr`) y vuelve a entrar justo antes de soltarse.

## 2. Otros crates fijados

| Crate | Versión | sha256 |
| --- | --- | --- |
| tokio | 1.54.1 | `b52fd3255258d26fac7264ab5a76b53c13367136dc011d3d6ad4f8ed070396a3` |
| hyper | 1.13.0 | `229c6ff5584df4c6becbfe00567128bac768c8cd32ebc8a8366bd81ed072e8f3` |
| hyper-util | 0.1.21 | `ddc03d96684f9226b8a787cdb71488417b53ab5ea8fdb1dac946cb9431cc8bff` |
| tokio-postgres | 0.7.18 | `a528f7d280f6d5b9cd149635c8705b0dd049754bc67d81d31fa25169a93809d3` |
| jsonwebtoken | 12.0.0 | `f347a975eb5fa8f5c4eadce6c1152c11c326cf32cf839fb64ff12d5cb8f4ce8b` |
| tokio-tungstenite | 0.30.0 | `17a073bfed563fa236697a068031408a93cd9522e08abf9933ead3e73411bd71` |
| tokio-vsock | 0.7.3 | `676ade3d183052ca2703288b48f63a2e82633a24836ca279eb6724ab2a97b05d` |
| clap | 4.6.10 | `50066ca966813ca8957ee15361752f19424a8ff620dbe9c8993d9f99d99b04b3` |
| arc-swap | 1.9.5 | `84a22b5d51209f6de83d37a0b33d320acb8da88823e42a94c075140708f032a5` |
| serde_json | 1.0.154 | `e7e9cc8b1b85264074fbcc02a88680c4096b1e47df8f739dceb03bf482f04bd6` |
| libc | 0.2.191 | `65cd87c9a6d60536580b316ad985726104730a5151c99845f2490428ef91240a` |
| serde (derive) | 1.0.229 | `4148590afebada386688f18773da617792bf2ef03ffc1e4cbd2b1d45b023e0ba` |
| deno_error (la que fija deno_web con `=`) | 0.7.1 | `bfafd2219b29886a71aecbb3449e462deed1b2c474dc5b12f855f0e58c478931` |
| http-body-util (cuerpos `Full` y `collect` para hyper) | 0.1.5 | `23169fe34a5fbcdd3f3862e78fb9b6fccd5f02a6dc6f732547005d45631ce71c` |
| uuid (feature `v4`, ids de invocación) | 1.29.3 | `3c14b15dffa2f4bd712103e857140aa04a4f2ff6e955c77d7eb8e53ee02a3b64` |
| futures-util (features `alloc` y `sink`: `StreamExt::split` y `SinkExt` sobre el WebSocket) | 0.3.34 | `0d50a92467f8ba5dd6e3ee5d4bd04d73ab2e4e1c44474a0674821dfce14b79bc` |
| bytes (`BytesMut` de `ToSql` en los parámetros de `Chispa.pg`; la misma que ya resolvían hyper y tokio-postgres) | 1.12.2 | `776dfebd015e2d8732c684a2c71003674ccb49457b539b9e82151ba38e96dd7c` |

tokio-vsock 0.7.3 arrastra vsock 0.5.5 (sha256 `9b7d4dba01e366e2ffbdf0700b1876f747c548db72dced534de41c54945c0148`) y nix 0.31.4. APIs leídas en su código **[hecho, fuente]** (k3-01): `VsockListener::bind(VsockAddr) -> io::Result<VsockListener>` (registra el socket en el reactor de tokio, así que se llama dentro de un runtime), `VsockListener::accept(&self) -> io::Result<(VsockStream, VsockAddr)>`, `VsockStream: AsyncRead + AsyncWrite`; `VsockAddr` es el de nix, con `VsockAddr::new(cid: u32, port: u32)`, y `VMADDR_CID_ANY` se reexporta de libc.

tokio-tungstenite 0.30.0 se usa sin features por defecto y con `handshake`, que arrastra tungstenite 0.30.0 (sha256 `e48ac77174b19c110a50ab2128b24215ac9cb40e0e12e093fb602d175c569d22`). APIs leídas en su código **[hecho, fuente]**: `WebSocketStream::from_raw_socket(stream, Role::Server, None)` (async, sin handshake), `tungstenite::handshake::derive_accept_key(&[u8]) -> String`, `Message::{Text(Utf8Bytes), Binary(Bytes), Ping, Pong, Close(Option<CloseFrame>), Frame}`, `CloseFrame { code: CloseCode, reason: Utf8Bytes }` con `From<u16> for CloseCode` y `From<CloseCode> for u16`. En hyper 1.13.0, `hyper::upgrade::on(&mut Request)` devuelve el `OnUpgrade` de la conexión, que solo se resuelve si la conexión se sirve con `http1::Connection::with_upgrades()`.

APIs de k2-04 leídas en el código de esas versiones **[hecho, fuente]**:

- jsonwebtoken 12.0.0 exige elegir proveedor criptográfico con la feature `rust_crypto` o `aws_lc_rs` (sin ninguna, `CryptoProvider::get_default` entra en pánico); se usa `default-features = false, features = ["rust_crypto"]`. `DecodingKey::from_secret(&[u8]) -> Result<DecodingKey>` (falla con secreto vacío), `EncodingKey::from_secret` igual, `decode::<T>(token, &key, &Validation) -> Result<TokenData<T>>`, `Validation::new(Algorithm::HS256)` con `required_spec_claims = {"exp"}`, `leeway = 60`, `validate_exp = true` y `validate_aud = true` por defecto (`src/validation.rs`).
- tokio-postgres 0.7.18: `Config: FromStr` (URL o `key=value`; un `host` que empieza con `/` es el directorio del socket Unix, `src/config.rs`), `Config::connect(NoTls) -> (Client, Connection)`, `Client::prepare`, `Statement::params() -> &[Type]`, `Client::query_raw(&Statement, I) -> RowStream`, `RowStream::rows_affected()` (solo tras agotar el stream), `Client::is_closed`, `DbError::{message, code}`. `tokio_postgres::types` reexporta postgres-types 0.2.14: `FromSql` (con `from_sql_null`), `ToSql`, `to_sql_checked!` y `SystemTime: FromSql` para `TIMESTAMP` y `TIMESTAMPTZ`.
- hyper 1.13.0 con la feature `client`: `hyper::client::conn::http1::handshake(io) -> (SendRequest, Connection)`, `SendRequest::send_request(Request)`; la `Connection` debe correr en su propia tarea.
- Banderas de PostgreSQL 18.7 confirmadas con `--help` **[hecho, local]**: `initdb -U <nombre> --auth=<método> -D <dir>`; `pg_ctl -D <dir> -l <log> -w -o <opciones> start` y `-m fast stop`; `postgres -c NAME=VALUE -k <dir socket> -p <puerto>`; `psql -X -q -h <dir socket> -p <puerto> -U <nombre> -d <base> -v ON_ERROR_STOP=1 -c <sql>`.

Un mini sprint puede añadir un crate pequeño que no esté aquí (por ejemplo `uuid` o `base64`) si lo anota en esta tabla con versión y sha256 de crates.io.

## 3. Firecracker

- **Firecracker v1.18.0**, commit `eaf83bb718a559d324613d566eaf776b31a62340`. Binario `firecracker-v1.18.0-x86_64.tgz`, sha256 `1ac8eec866dd5eea14efecf6323e22b23eea24054545338a5b34bc5bca6623cd` (coincide con el `.sha256.txt` del release). https://github.com/firecracker-microvm/firecracker/releases/tag/v1.18.0
- API (de `firecracker_spec-v1.18.0.yaml` del release) **[hecho, fuente]**: `PUT /boot-source` (`kernel_image_path`, `boot_args`, `initrd_path`), `PUT /drives/{id}` (`path_on_host`, `is_root_device`, `is_read_only`), `PUT /machine-config` (`vcpu_count`, `mem_size_mib`), `PUT /vsock` (`guest_cid`, `uds_path`), `PATCH /vm` (`state: Paused|Resumed`), `PUT /snapshot/create` (`snapshot_type`, `snapshot_path`, `mem_file_path`), `PUT /snapshot/load` (`snapshot_path`, `mem_backend {backend_type, backend_path}`, `resume_vm`, `vsock_override {uds_path}`), `PUT /actions` (`InstanceStart`). CLI: `--api-sock`, `--config-file`, `--no-api`, `--id`, `--log-path`.
- vsock híbrido (`docs/vsock.md` en v1.18.0): el host conecta al socket Unix `uds_path`, envía `CONNECT <puerto>\n` y recibe `OK <puerto>\n`; las conexiones del invitado al host van a `<uds_path>_<puerto>`.
- Kernel invitado: `firecracker-ci/20261125-454a9e84e707-0/x86_64/vmlinux-6.18.62` en `https://s3.amazonaws.com/spec.ccfc.min`, sha256 `a05918a04e7e6a62b09d7ba6a5cc5c192c6b6cf3bbc8a7278906dc93bf066ddc`; su `.config` trae `CONFIG_VIRTIO_VSOCKETS=y`, `CONFIG_BLK_DEV_INITRD=y`, `CONFIG_DEVTMPFS=y`. `docs/kernel-policy.md` en v1.18.0 da soporte a 6.18 como invitado hasta 2028-06-01 (6.1 terminó en 2026-09-02).
- API comprobada en `src/firecracker/swagger/firecracker.yaml` del tag v1.18.0 **[hecho, fuente]** (k3-01): `Drive` exige `drive_id` e `is_root_device`; `Vsock` exige `guest_cid` (mínimo 3) y `uds_path` (`vsock_id` es opcional); `BootSource` exige `kernel_image_path`; `MachineConfiguration` exige `mem_size_mib` y `vcpu_count`; `InstanceActionInfo` exige `action_type`.
- Descarga (`scripts/fetch-deps.sh`): `https://github.com/firecracker-microvm/firecracker/releases/download/v1.18.0/firecracker-v1.18.0-x86_64.tgz`, del que se toma el archivo `firecracker-v1.18.0-x86_64` (se busca dentro del tarball), y el kernel de `https://s3.amazonaws.com/spec.ccfc.min/` con la ruta de CI de arriba. **[hipótesis]** forma de URL de los releases de GitHub, no descargada en k3-01.
- `ldd target/release/chispa` en esta máquina **[hecho, local]**: `linux-vdso.so.1`, `libgcc_s.so.1`, `libm.so.6` y `libc.so.6` en `/usr/lib/`, y el cargador `/lib64/ld-linux-x86-64.so.2 => /usr/lib64/ld-linux-x86-64.so.2`. `mke2fs` de e2fsprogs 1.47.4 documenta `-d root-directory`, `-E root_owner[=uid:gid]`, `-F` y `-q`.
- El jailer (`--uid`, `--gid`, `--chroot-base-dir`, `--cgroup`, `--netns`) necesita root; no se usa.
- **[hecho, local]** Sin sudo: arrancó una microVM con initramfs y otra con rootfs ext4 creado con `mkfs.ext4 -d <dir> -E root_owner=0:0` (e2fsprogs 1.47.4); el invitado abrió un socket `AF_VSOCK`; pausa, snapshot `Full` (VM de 128 MiB: 134217728 bytes de memoria y 14136 de estado) y restore en 10 ms con la VM continuando su ejecución.
- `docs/snapshotting/snapshot-support.md` del tag v1.18.0 **[hecho, fuente]** (k3-02): con `mem_backend` `File`, Firecracker mapea el archivo de memoria con `MAP_PRIVATE` y las escrituras del invitado van a páginas anónimas copy-on-write; el archivo debe quedar inmutable mientras viva la VM, y el diseño permite compartir páginas de memoria y discos de solo lectura entre varias microVMs. `PUT /snapshot/load` solo se acepta antes de configurar la VM; si falla, el proceso de Firecracker termina. El dispositivo vsock se reinicia: al reanudar se cierran todas las conexiones y los sockets en escucha del invitado siguen activos. El reloj de pared del invitado continúa desde la creación del snapshot. Reanudar el mismo estado más de una vez se considera inseguro (identificadores, semillas y entropía repetidos). En el swagger del tag, `SnapshotLoadParams` tiene `vsock_override {uds_path}` (requerido `uds_path`) y `SnapshotCreateParams` exige `snapshot_path` y `mem_file_path`, con `snapshot_type` `Full` o `Diff`.

## 4. Observabilidad

- **OpenTelemetry Collector Contrib v0.166.0**, commit `d104c3ca0d4086782b1fc6a23c34df1fe6cc2497`, `otelcol-contrib_0.166.0_linux_amd64.tar.gz`, sha256 `928cb39c115d428c53211818b7e33cd8b26810b8896dc74e0bd13b8d1457c391` (coincide con el `.sha256` del release). Componentes confirmados con `otelcol-contrib components`: receptor `otlp`, exportadores `file` y `debug`.
- **[hecho, local]** Con receptor `otlp.protocols.http.endpoint` y exportador `file.path`, un `POST /v1/traces` y un `POST /v1/metrics` en OTLP JSON respondieron 200 `{"partialSuccess":{}}` y produjeron dos líneas JSON (`resourceSpans`, `resourceMetrics`). RSS 217 MB.
- Descarga (`scripts/fetch-deps.sh`): `https://github.com/open-telemetry/opentelemetry-collector-releases/releases/download/v0.166.0/otelcol-contrib_0.166.0_linux_amd64.tar.gz` y arranque con `otelcol-contrib --config <archivo>` **[hipótesis]**: es la forma de URL y la bandera de los releases del colector, no comprobadas en esta máquina en k2-03; el script busca el binario dentro del tarball en vez de suponer su ruta.
- Codificación OTLP/HTTP JSON: especificación OTLP (https://opentelemetry.io/docs/specs/otlp/), con `traceId` y `spanId` en hex y enteros de 64 bits como string.

## 5. Supabase (referencia de comportamiento)

Las páginas de documentación no publican revisión; se citan con fecha de consulta.

- https://supabase.com/docs/guides/functions/limits (28 nov 2026): memoria máxima 256 MB; reloj de pared 150 s (Free) y 400 s (pagos), durante el cual un worker atiende varias peticiones o tareas en segundo plano; CPU 2 s por worker sin contar E/S asíncrona; idle timeout de petición 150 s con 504.
- https://supabase.com/docs/guides/functions/status-codes (28 nov 2026): 401 JWT inválido o ausente; 500 `WORKER_ERROR`; 503 `BOOT_ERROR`; 504 sin respuesta a tiempo; **546** `WORKER_RESOURCE_LIMIT` (antes `WORKER_LIMIT`) por memoria, CPU o concurrencia; cabecera `sb-error-code`.
- supabase/edge-runtime, commit `279f91658eef8f7fbe96065a8b2bdec9959ff6cc`: main runtime y user runtimes, licencia MIT.
- Vacante "Software Engineer - Functions (Compute)": https://api.ashbyhq.com/posting-api/job-board/supabase (`publishedAt` 2026-05-13, consultada el 28 nov 2026), resumida en la investigación de la idea.

## 6. MCP

- Especificación Model Context Protocol, revisión `2026-07-28` (`LATEST_PROTOCOL_VERSION` en `schema/2026-07-28/schema.ts`), commit `2bbace557bbf2cb5d03d6f9b48905415cd7607b0` de https://github.com/modelcontextprotocol/modelcontextprotocol.
- Cambios que afectan al ejemplo (`docs/specification/2026-07-28/changelog.mdx`): sin `initialize` ni sesiones; `server/discover` obligatorio; versión y capacidades del cliente en `_meta` de cada petición; todo resultado lleva `resultType`; `tools/list` con `ttlMs` y `cacheScope`; cabeceras `MCP-Protocol-Version` y `Mcp-Method` en cada POST (`basic/transports/streamable-http.mdx`).

## 7. Inferencia local

- llama.cpp del sistema: `llama-server` versión `1.0.0-dev (build 12359, commit b1b770d90d)`. Banderas confirmadas con `--help`: `-m/--model`, `--host`, `--port`, `-c/--ctx-size`, `-t/--threads`, `-n/--n-predict`, `-s/--seed`, `--temp`. Expone `/health` y `/v1/chat/completions`.
- Modelo: https://huggingface.co/bartowski/SmolLM2-135M-Instruct-GGUF revisión `09816acd5d99df7be770d85ea30822623dab342c`, archivo `SmolLM2-135M-Instruct-Q8_0.gguf`, 144811360 bytes, sha256 `5a1395716f7913741cc51d98581b9b1228d80987a9f7d3664106742eb06bba83`.
- **[hecho, local]** Con `-c 512 -t 2`, `temperature 0`, `seed 42` y `max_tokens 8` respondió "Hello! How can I help you today" (8 tokens); RSS 196 MB.

## 8. Herramientas de la máquina

**[hecho, local]** `--version` el 28 nov 2026: rustc 1.98.1 (`48a229ceaefd4985c50990b14116b6d856af0985`), cargo 1.98.1, Python 3.14.10 (sin pip), PostgreSQL 18.7 (`initdb`, `pg_ctl`, `psql`), GNU Make 4.4.1, gcc 16.2.1, git 2.56.1, curl 8.23.0, e2fsprogs 1.47.4, cpio, iproute2 (`ip`), util-linux `unshare`. Ausentes: deno, firecracker (se descarga), otelcol (se descarga), oha, wrk, k6, websocat, supabase CLI, pip.

- `/dev/kvm` es `crw-rw-rw- root kvm`; `/dev/net/tun` existe pero crear un TAP exige `CAP_NET_ADMIN`.
- `kernel.unprivileged_userns_clone = 1`: `unshare -rn` crea una red aislada con solo `lo` (curl a crates.io falla con código 6) y `/dev/kvm` sigue accesible dentro. Dentro, el usuario es root y `initdb` se niega a correr; con un segundo `unshare --user --map-user=1000 --map-group=1000` anidado el usuario vuelve a ser 1000, y ahí arrancaron Postgres 18.7 por socket Unix y una microVM Firecracker (ext4 sin `/dev` dio `devtmpfs: error mounting -2`).
- cgroup v2 con `cpu memory pids` delegados al slice del usuario; el diseño no los usa.
- Memoria: 14 GiB visibles, ~6 GiB disponibles con la carga habitual de la máquina.

## 9. CI

- `actions/checkout` v7.0.1, commit `3d3c42e5aac5ba805825da76410c181273ba90b1`.

## 10. Huecos que siguen abiertos

- Cómo aplica Supabase el límite de CPU, cómo recicla sus workers y sus cifras de cold start: sin fuente primaria pública.
- Aislamiento y límites de Deno Deploy, workerd, Vercel Edge y Fastly Compute: no se investigaron; no cambian ningún criterio.
- Proceso de entrevista y compensación de la vacante: no publicados.
