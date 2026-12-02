// Broadcasts one message to the Realtime of `chispa services` and answers
// with the status it got.
Deno.serve(async () => {
  const response = await fetch(
    `${Deno.env.get("STORAGE_URL")}/realtime/v1/api/broadcast`,
    {
      method: "POST",
      headers: {
        authorization: `Bearer ${Deno.env.get("SERVICE_KEY")}`,
        "content-type": "application/json",
      },
      body: JSON.stringify({
        messages: [{ topic: "room-1", event: "greet", payload: { text: "hola" } }],
      }),
    },
  );
  await response.body?.cancel();
  return Response.json({ status: response.status });
});
