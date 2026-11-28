// Types of the chispa function API (vault/CONTRACT.md §2), a subset
// compatible with Supabase Edge Functions. The web globals (`Request`,
// `Response`, `Headers`, `fetch`, `URL`, streams, `TextEncoder`, ...) come
// from TypeScript's standard `dom` library.

declare namespace Deno {
  /** Second argument of the serve handler; chispa passes no fields yet. */
  type ServeHandlerInfo = Record<string, never>;

  type ServeHandler = (
    request: Request,
    info: ServeHandlerInfo,
  ) => Response | Promise<Response>;

  /**
   * Registers the handler of the function. It is the only way to serve and
   * may be called once: a second call is a `boot_error`.
   */
  function serve(handler: ServeHandler): void;
  function serve(options: { handler: ServeHandler }): void;
  function serve(options: Record<string, unknown>, handler: ServeHandler): void;

  namespace env {
    /**
     * Environment variable or secret of the function, or `undefined`.
     * Names starting with `CHISPA_` are reserved and never exposed.
     */
    function get(name: string): string | undefined;
  }

  interface WebSocketUpgrade {
    /** Server side of the WebSocket. */
    socket: WebSocket;
    /** Response that completes the upgrade; return it from the handler. */
    response: Response;
  }

  function upgradeWebSocket(request: Request): WebSocketUpgrade;
}

declare namespace EdgeRuntime {
  /**
   * Keeps the invocation alive after the response until the promise settles
   * or the wall clock limit expires.
   */
  function waitUntil(promise: Promise<unknown>): void;
}

declare namespace Chispa {
  type PgValue =
    | number
    | string
    | boolean
    | null
    | PgValue[]
    | { [key: string]: PgValue };

  interface PgResult {
    rows: Record<string, PgValue>[];
    rowCount: number;
  }

  namespace pg {
    /**
     * Queries the project's Postgres (secret `DATABASE_URL`).
     * int2/int4/float4/float8 are numbers, int8 is a string, json/jsonb are
     * values, timestamptz is an ISO string and NULL is `null`.
     */
    function query(sql: string, params?: PgValue[]): Promise<PgResult>;
  }

  /**
   * Ephemeral storage under a virtual `/tmp/`, private to the isolate, with
   * a 64 MiB quota. Paths outside `/tmp/` or containing `..` throw
   * `TypeError`.
   */
  namespace tmp {
    function writeTextFile(path: string, text: string): Promise<void>;
    function readTextFile(path: string): Promise<string>;
    function remove(path: string): Promise<void>;
  }
}
