# mcp-server

Servidor MCP sin estado (revisión `2026-07-28`, Streamable HTTP): `server/discover`, `tools/list` con la herramienta `add` y `tools/call`, que suma dos números. Cada POST lleva un mensaje JSON-RPC 2.0 y la respuesta es `application/json`.

```sh
chispa deploy --admin http://127.0.0.1:9701 --project demo --function mcp examples/mcp-server

curl -s http://127.0.0.1:9700/demo/mcp \
  -H 'content-type: application/json' \
  -H 'accept: application/json, text/event-stream' \
  -H 'mcp-protocol-version: 2026-07-28' \
  -H 'mcp-method: tools/call' \
  -H 'mcp-name: add' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"add","arguments":{"a":2,"b":3},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}}}'
```

Las cabeceras `MCP-Protocol-Version`, `Mcp-Method` y, en `tools/call`, `Mcp-Name` son obligatorias y deben coincidir con el cuerpo; si no, la respuesta es 400 con el error `-32020`. Un método desconocido responde 404 con `-32601`.
