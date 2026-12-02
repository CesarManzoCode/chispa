// Upgrades to a WebSocket and answers each text message with
// "echo:<message>".
Deno.serve((req) => {
  const { socket, response } = Deno.upgradeWebSocket(req);
  socket.onmessage = (event) => socket.send(`echo:${event.data}`);
  return response;
});
